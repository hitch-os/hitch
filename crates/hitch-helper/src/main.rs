//! hitch-helper: the only part of Hitch that touches disks.
//!
//! Usage (prints one JSON event per line):
//!   hitch-helper list
//!   hitch-helper write --image os.img --target /dev/sdb [--target /dev/sdc] [--verify]
//!
//! Linux: run elevated for now (e.g. via pkexec). Windows support is planned.

#[cfg(target_os = "linux")]
mod linux;
mod write;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use hitch_core::protocol::HelperEvent;
use hitch_core::{Drive, MIN_TARGET_BYTES};
use std::path::PathBuf;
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
        } => {
            let drives = list_drives()?;
            let image_len = std::fs::metadata(&image)?.len();
            // Check every target before touching any of them.
            let chosen: Vec<&Drive> = targets
                .iter()
                .map(|t| check_target(&drives, t, image_len))
                .collect::<Result<_>>()?;

            // Drives are written one after another for now; parallel writes come with the batch scheduler.
            for d in chosen {
                prepare(d)?;
                write::write_image(&image, std::path::Path::new(&d.id.0), verify, &mut emit)?;
            }
            Ok(())
        }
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
