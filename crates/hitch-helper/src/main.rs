//! hitch-helper: the only part of Hitch that touches disks.
//!
//! Usage (prints one JSON event per line):
//!   hitch-helper list
//!   hitch-helper write --image os.img --target /dev/sdb [--target /dev/sdc] [--verify]
//!                [--firstboot /dev/sdb=lab-1.conf ...]
//!   hitch-helper personalize --image-file os.img [--firstboot lab-1.conf]
//!
//! Every written drive gets its own GPT GUIDs, and its firstboot.conf if one is given.
//!
//! Linux: run elevated for now (e.g. via pkexec). Windows support is planned.

#[cfg(target_os = "linux")]
mod linux;
mod personalize;
mod write;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use hitch_core::firstboot::FirstbootConf;
use hitch_core::protocol::HelperEvent;
use hitch_core::{Drive, MIN_TARGET_BYTES};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "hitch-helper",
    version,
    about = "Hitch's privileged drive helper"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List whole disks as JSON.
    List,
    /// Write an image to one or more drives.
    Write {
        #[arg(long)]
        image: PathBuf,
        /// Whole-disk path, e.g. /dev/sdb. Repeat for several drives.
        #[arg(long = "target", required = true)]
        targets: Vec<String>,
        /// Read every drive back and compare it with the image.
        #[arg(long)]
        verify: bool,
        /// DRIVE=FILE: put FILE on that drive as hitch/firstboot.conf. Repeat per drive.
        #[arg(long = "firstboot")]
        firstboot: Vec<String>,
    },
    /// Do the after-write steps (new GUIDs, firstboot.conf) on an image file, as if it were
    /// a freshly written drive. For testing; refuses anything but a regular file.
    Personalize {
        #[arg(long)]
        image_file: PathBuf,
        #[arg(long)]
        firstboot: Option<PathBuf>,
    },
}

fn emit(e: HelperEvent) {
    println!("{}", e.to_line());
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            emit(HelperEvent::Error {
                target: None,
                message: format!("{err:#}"),
            });
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::List => {
            emit(HelperEvent::Drives {
                drives: list_drives()?,
            });
            Ok(())
        }
        Cmd::Write {
            image,
            targets,
            verify,
            firstboot,
        } => {
            let drives = list_drives()?;
            let image_len = std::fs::metadata(&image)?.len();
            // Check every target and every config before touching any drive.
            let chosen: Vec<&Drive> = targets
                .iter()
                .map(|t| check_target(&drives, t, image_len))
                .collect::<Result<_>>()?;
            for d in &chosen {
                check_sector_size(d)?;
            }
            let confs = parse_firstboot_args(&firstboot, &targets)?;

            // Drives are written one after another for now; parallel writes come with the batch scheduler.
            for d in chosen {
                prepare(d)?;
                let path = Path::new(&d.id.0);
                let mut dev = write::write_image(&image, path, verify, &mut emit)?;
                let p = personalize::personalize(&mut dev, confs.get(&d.id.0))
                    .with_context(|| format!("personalizing {}", d.id.0))?;
                dev.sync_all()?;
                drop(dev);
                reread_partitions(d);
                emit_personalized(&d.id.0, p);
            }
            Ok(())
        }
        Cmd::Personalize {
            image_file,
            firstboot,
        } => {
            let meta = std::fs::metadata(&image_file)?;
            if !meta.file_type().is_file() {
                bail!(
                    "{} is not a regular file; drives are personalized by `write`",
                    image_file.display()
                );
            }
            let conf = firstboot.as_deref().map(read_conf).transpose()?;
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&image_file)?;
            let p = personalize::personalize(&mut f, conf.as_ref())?;
            f.sync_all()?;
            emit_personalized(&image_file.display().to_string(), p);
            Ok(())
        }
    }
}

fn emit_personalized(target: &str, p: personalize::Personalized) {
    emit(HelperEvent::Personalized {
        target: target.to_string(),
        disk_guid: p.disk_guid,
        firstboot_conf: p.firstboot_conf,
    });
}

/// Read and strictly check a firstboot.conf (the GUI's rendering is not trusted).
fn read_conf(path: &Path) -> Result<FirstbootConf> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if meta.len() > 4096 {
        bail!("{} is larger than 4 KiB", path.display());
    }
    let text = std::fs::read_to_string(path)?;
    FirstbootConf::parse(&text).map_err(|e| anyhow!("{}: {e}", path.display()))
}

/// `DRIVE=FILE` pairs: each drive must be a target, at most once.
fn parse_firstboot_args(
    args: &[String],
    targets: &[String],
) -> Result<HashMap<String, FirstbootConf>> {
    let mut out = HashMap::new();
    for a in args {
        let Some((drive, file)) = a.split_once('=') else {
            bail!("--firstboot takes DRIVE=FILE, got {a:?}");
        };
        if !targets.iter().any(|t| t == drive) {
            bail!("--firstboot names {drive}, which is not a --target");
        }
        if out
            .insert(drive.to_string(), read_conf(Path::new(file))?)
            .is_some()
        {
            bail!("--firstboot names {drive} twice");
        }
    }
    Ok(out)
}

/// Tell the OS the partition table changed (new GUIDs). Best effort.
fn reread_partitions(_d: &Drive) {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("blockdev")
            .args(["--rereadpt", &_d.id.0])
            .status();
    }
}

/// The helper re-checks safety itself: the GUI's checks are not trusted.
fn check_target<'a>(drives: &'a [Drive], target: &str, image_len: u64) -> Result<&'a Drive> {
    let Some(d) = drives.iter().find(|d| d.id.0 == target) else {
        bail!("{target} is not a whole disk Hitch can see (was it unplugged?)");
    };
    if d.is_system_disk {
        bail!("{target} holds the running system and can never be written");
    }
    if d.size_bytes < MIN_TARGET_BYTES {
        bail!(
            "{target} is too small ({} bytes); Hitch needs at least {MIN_TARGET_BYTES}",
            d.size_bytes
        );
    }
    if d.size_bytes < image_len {
        bail!(
            "{target} is smaller than the image ({} < {image_len} bytes)",
            d.size_bytes
        );
    }
    Ok(d)
}

#[cfg(target_os = "linux")]
fn list_drives() -> Result<Vec<Drive>> {
    linux::list_drives()
}

#[cfg(target_os = "linux")]
fn check_sector_size(d: &Drive) -> Result<()> {
    linux::check_sector_size(d)
}

#[cfg(not(target_os = "linux"))]
fn check_sector_size(_d: &Drive) -> Result<()> {
    bail!("writing is not implemented on this platform yet")
}

#[cfg(target_os = "linux")]
fn prepare(d: &Drive) -> Result<()> {
    linux::unmount_all(d)
}

#[cfg(not(target_os = "linux"))]
fn list_drives() -> Result<Vec<Drive>> {
    bail!("drive listing is not implemented on this platform yet")
}

#[cfg(not(target_os = "linux"))]
fn prepare(_d: &Drive) -> Result<()> {
    bail!("writing is not implemented on this platform yet")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hitch_core::{Bus, DriveId};

    fn drive(path: &str, system: bool, size: u64) -> Drive {
        Drive {
            id: DriveId(path.into()),
            model: "Test".into(),
            size_bytes: size,
            bus: Bus::Usb,
            removable: true,
            is_system_disk: system,
            mountpoints: vec![],
            warnings: vec![],
        }
    }

    #[test]
    fn firstboot_args_must_match_targets() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.conf");
        std::fs::write(&good, "hostname=lab-1\n").unwrap();
        let bad = dir.path().join("bad.conf");
        std::fs::write(&bad, "evil=$(reboot)\n").unwrap();
        let targets = vec!["/dev/sdb".to_string()];
        let arg = |drive: &str, f: &Path| format!("{drive}={}", f.display());

        let m = parse_firstboot_args(&[arg("/dev/sdb", &good)], &targets).unwrap();
        assert_eq!(m["/dev/sdb"].hostname.as_deref(), Some("lab-1"));
        assert!(parse_firstboot_args(&[arg("/dev/sdc", &good)], &targets).is_err());
        assert!(parse_firstboot_args(&[arg("/dev/sdb", &bad)], &targets).is_err());
        assert!(
            parse_firstboot_args(&[arg("/dev/sdb", &good), arg("/dev/sdb", &good)], &targets)
                .is_err()
        );
        assert!(parse_firstboot_args(&["/dev/sdb".into()], &targets).is_err());
    }

    #[test]
    fn helper_refuses_unsafe_targets() {
        let drives = [
            drive("/dev/nvme0n1", true, 512_000_000_000),
            drive("/dev/sdb", false, 8_000_000_000),
            drive("/dev/sdc", false, 64_000_000_000),
        ];
        assert!(check_target(&drives, "/dev/nvme0n1", 1).is_err());
        assert!(check_target(&drives, "/dev/sdb", 1).is_err());
        assert!(check_target(&drives, "/dev/sdz", 1).is_err());
        assert!(check_target(&drives, "/dev/sdc", 70_000_000_000).is_err());
        assert!(check_target(&drives, "/dev/sdc", 12_000_000_000).is_ok());
    }
}
