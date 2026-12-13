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
        /// Language whose layers to include.
        #[arg(long, default_value = "en")]
        lang: String,
        /// Folder for mount points (default: a new one in the temp folder).
        #[arg(long)]
        work: Option<PathBuf>,
        /// Extra kernel argument, e.g. console=ttyS0,115200. Repeat for several.
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
    },
}

fn emit(e: BuildEvent) {
    println!("{}", e.to_line());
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
        Cmd::Ubuntu {
            iso,
            out,
            force,
            source,
            lang,
            work,
            kernel_args,
        } => {
            preflight()?;
            if !iso.is_file() {
                bail!("{} is not a file", iso.display());
            }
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
                kernel_args,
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
