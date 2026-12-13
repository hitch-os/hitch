//! hitch-build: builds a portable `os.img` on this PC. Prints one JSON event per line.
//!
//!   hitch-build ubuntu --iso ubuntu-24.04.1-desktop-amd64.iso --out os.img
//!
//! Linux only for now, run as root. On Windows the same build will run in the builder VM.

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use hitch_builder::ubuntu::{self, UbuntuBuild};
use hitch_core::protocol::BuildEvent;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "hitch-build", version, about = "Build a portable system image")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ubuntu, its flavours and other casper live ISOs.
    Ubuntu {
        /// The live ISO, from the distro's own site.
        #[arg(long)]
        iso: PathBuf,
        /// The image to create.
        #[arg(long)]
        out: PathBuf,
        /// Replace `--out` if it exists.
        #[arg(long)]
        force: bool,
        /// Install source from the ISO's install-sources.yaml, e.g. ubuntu-desktop.
        #[arg(long)]
        source: Option<String>,
        /// The system's language: a locale such as de_DE, or a bare code (en, de). Picks the
        /// language layers and packs kept, and the system locale.
        #[arg(long, default_value = "en")]
        lang: String,
        /// Keyboard layouts (XKB), e.g. de or us,ru. Default: the ISO's own setting.
        #[arg(long)]
        keyboard: Option<String>,
        /// Folder for mount points (default: a new one in the temp folder).
        #[arg(long)]
        work: Option<PathBuf>,
        /// Extra kernel argument, e.g. console=ttyS0,115200. Repeat for several.
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
    },
    /// Build in the builder VM (QEMU + Alpine Linux): for Windows, or Linux without root.
    Vm {
        /// Alpine's virt ISO (alpine-virt-<version>-x86_64.iso), from alpinelinux.org.
        #[arg(long)]
        alpine_iso: PathBuf,
        /// The static (musl) Linux hitch-build to run inside (default: hitch-build-linux next
        /// to this program).
        #[arg(long)]
        guest: Option<PathBuf>,
        /// QEMU (default: qemu/ next to this program, then the usual places).
        #[arg(long)]
        qemu: Option<PathBuf>,
        #[arg(long)]
        iso: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        source: Option<String>,
        #[arg(long, default_value = "en")]
        lang: String,
        #[arg(long)]
        keyboard: Option<String>,
        /// Folder for the VM's config disk and logs (default: next to --out).
        #[arg(long)]
        work: Option<PathBuf>,
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
        /// Memory for the VM, in MiB.
        #[arg(long, default_value_t = 4096)]
        memory: u32,
    },
}

fn emit(e: BuildEvent) {
    println!("{}", e.to_line());
}

#[cfg(unix)]
fn is_block_device(p: &std::path::Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(p).is_ok_and(|m| m.file_type().is_block_device())
}

#[cfg(not(unix))]
fn is_block_device(_: &std::path::Path) -> bool {
    false
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            emit(BuildEvent::Error {
                message: format!("{e:#}"),
            });
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Vm {
            alpine_iso,
            guest,
            qemu,
            iso,
            out,
            force,
            source,
            lang,
            keyboard,
            work,
            kernel_args,
            memory,
        } => {
            use hitch_builder::vm;
            if !iso.is_file() {
                bail!("{} is not a file", iso.display());
            }
            if out.exists() && !force {
                bail!("{} exists; pass --force to replace it", out.display());
            }
            let name = alpine_iso
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let alpine_branch = vm::alpine_branch(name).ok_or_else(|| {
                anyhow::anyhow!(
                    "{name} is not Alpine's virt ISO (alpine-virt-<version>-x86_64.iso)"
                )
            })?;
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|p| p.to_path_buf()));
            let guest = match guest {
                Some(g) => g,
                None => {
                    let beside = exe_dir.as_ref().map(|d| d.join("hitch-build-linux"));
                    match beside {
                        Some(b) if b.is_file() => b,
                        // Alpine is musl-based: the guest must be a static (musl) build.
                        _ => bail!("no static Linux hitch-build for the VM: pass --guest"),
                    }
                }
            };
            let out = absolute(&out)?;
            let work = match work {
                Some(w) => absolute(&w)?,
                None => out.with_extension("vm"),
            };
            let mut args = vec!["--lang".to_string(), lang];
            if let Some(k) = keyboard {
                args.extend(["--keyboard".to_string(), k]);
            }
            if let Some(s) = source {
                args.extend(["--source".to_string(), s]);
            }
            for k in kernel_args {
                args.extend(["--kernel-arg".to_string(), k]);
            }
            let cpus = std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(2)
                .clamp(1, 4);
            let qemu = qemu.unwrap_or_else(|| vm::find_qemu(exe_dir.as_deref()));
            // A bundled QEMU keeps its BIOS files beside it.
            let firmware = qemu
                .parent()
                .filter(|d| d.join("bios-256k.bin").is_file())
                .map(|d| d.to_path_buf());
            let b = vm::VmBuild {
                qemu,
                firmware,
                alpine_iso: plain(std::fs::canonicalize(&alpine_iso)?),
                alpine_branch,
                guest,
                iso: plain(std::fs::canonicalize(&iso)?),
                out,
                work: work.clone(),
                args,
                memory_mib: memory,
                cpus,
            };
            vm::run(&b, &mut emit)?;
            let _ = std::fs::remove_dir_all(&work);
            Ok(())
        }
        Cmd::Ubuntu {
            iso,
            out,
            force,
            source,
            lang,
            keyboard,
            work,
            kernel_args,
        } => {
            preflight()?;
            // Block devices are allowed for the builder VM, whose ISO and output are disks.
            if !iso.is_file() && !is_block_device(&iso) {
                bail!("{} is not a file", iso.display());
            }
            let out_device = is_block_device(&out);
            if out.exists() && !force {
                bail!("{} exists; pass --force to replace it", out.display());
            }
            let iso = std::fs::canonicalize(&iso)?;
            let out = absolute(&out)?;
            let work = match work {
                Some(w) => absolute(&w)?,
                None => std::env::temp_dir().join(format!("hitch-build-{}", std::process::id())),
            };
            std::fs::create_dir_all(&work)?;
            // Real path, so processes left in the chroot can be matched by /proc/<pid>/root.
            let work = std::fs::canonicalize(&work)?;
            let req = UbuntuBuild {
                iso,
                out,
                work: work.clone(),
                source,
                lang,
                keyboard,
                kernel_args,
                out_device,
            };
            let mut host = hitch_builder::host::System;
            let result = ubuntu::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(())
        }
    }
}

/// Windows' canonical paths start with `\\?\`, which QEMU does not take.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p,
    }
}

fn absolute(p: &std::path::Path) -> Result<PathBuf> {
    Ok(if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    })
}

fn preflight() -> Result<()> {
    if !cfg!(target_os = "linux") {
        bail!("the native builder needs a Linux host; Windows builds will use the builder VM");
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let euid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|v| v.split_whitespace().nth(1))
        .unwrap_or("");
    if euid != "0" {
        bail!("hitch-build needs root for now (loop devices and mounts); run it with sudo");
    }
    Ok(())
}

/// Remove the work folder's mount points, but only if they are empty: never recurse into a
/// folder that might still have something mounted on it.
fn remove_empty_dirs(work: &std::path::Path) {
    let mut dirs = Vec::new();
    if let Ok(rd) = std::fs::read_dir(work.join("layers")) {
        dirs.extend(rd.flatten().map(|e| e.path()));
    }
    for d in ["layers", "merged", "iso", "root"] {
        dirs.push(work.join(d));
    }
    dirs.push(work.to_path_buf());
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
}
