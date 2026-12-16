//! hitch-build: builds a portable `os.img` on this PC. Prints one JSON event per line.
//!
//!   hitch-build ubuntu --iso ubuntu-24.04.1-desktop-amd64.iso --out os.img
//!
//! Linux only for now, run as root. On Windows the same build will run in the builder VM.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use hitch_builder::arch::{self, ArchBuild};
use hitch_builder::atomic::{self, AtomicBuild};
use hitch_builder::debian::{self, DebianBuild};
use hitch_builder::fedora::{self, FedoraBuild};
use hitch_builder::nixos::{self, NixBuild};
use hitch_builder::opensuse::{self, OpenSuseBuild};
use hitch_builder::rootless;
use hitch_builder::ubuntu::{self, UbuntuBuild};
use hitch_builder::windows::{self, PresetAccount, WindowsBuild};
use hitch_core::protocol::BuildEvent;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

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
        /// Internal: already running inside the user namespace created by `unshare`.
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Debian Live, Kali Linux, LMDE and other `live/filesystem.squashfs` ISOs.
    Debian {
        /// The live ISO, from the distro's own site.
        #[arg(long)]
        iso: PathBuf,
        /// The image to create.
        #[arg(long)]
        out: PathBuf,
        /// Replace `--out` if it exists.
        #[arg(long)]
        force: bool,
        /// The system's language: a locale such as de_DE, or a bare code (en, de).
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
        /// Internal: already running inside the user namespace created by `unshare`.
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Fedora Workstation and Spins (`LiveOS/squashfs.img` EROFS/squashfs live ISOs).
    Fedora {
        /// The live ISO, from the distro's own site.
        #[arg(long)]
        iso: PathBuf,
        /// The image to create.
        #[arg(long)]
        out: PathBuf,
        /// Replace `--out` if it exists.
        #[arg(long)]
        force: bool,
        /// The system's language: a locale such as de_DE, or a bare code (en, de).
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
        /// Internal: already running inside the user namespace created by `unshare`.
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Build in the builder VM (QEMU + Alpine Linux): for Windows, or Linux without root.
    Vm {
        /// Which builder to run inside the VM (`ubuntu`, `debian`, `fedora`, `opensuse`,
        /// `arch`), or `prepare`: only fetch the VM's tools into --apk-cache.
        #[arg(long, default_value = "ubuntu")]
        builder: String,
        /// Folder keeping Alpine's packages between builds: filled when online, used when not.
        #[arg(long)]
        apk_cache: Option<PathBuf>,
        /// Give the VM no network (tests building offline).
        #[arg(long)]
        no_network: bool,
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
        /// The distro ISO (not needed for `prepare`).
        #[arg(long)]
        iso: Option<PathBuf>,
        /// The image to build (not needed for `prepare`).
        #[arg(long)]
        out: Option<PathBuf>,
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
    /// Build a portable openSUSE Tumbleweed disk image from an official Live ISO.
    Opensuse {
        #[arg(long)]
        iso: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        #[arg(long, default_value = "en")]
        lang: String,
        #[arg(long)]
        keyboard: Option<String>,
        #[arg(long)]
        work: Option<PathBuf>,
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Build a portable Arch Linux or CachyOS disk image from Arch's official bootstrap archive.
    Arch {
        #[arg(long)]
        iso: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        /// Edition profile (arch-linux, arch-gnome, arch-xfce, arch-minimal, cachyos, cachyos-gnome, cachyos-xfce).
        #[arg(long)]
        source: Option<String>,
        #[arg(long, default_value = "en")]
        lang: String,
        #[arg(long)]
        keyboard: Option<String>,
        #[arg(long)]
        work: Option<PathBuf>,
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Build a portable Fedora Atomic (Silverblue, Kinoite, Sway/Budgie/COSMIC Atomic) or Bazzite
    /// disk image from its official OCI `bootc` container image.
    Atomic {
        /// Explicit OCI image reference (e.g. `quay.io/fedora/fedora-silverblue:44`).
        #[arg(long)]
        image: Option<String>,
        /// Catalog entry id (e.g. `fedora-silverblue@44`, `bazzite`, `bazzite-gnome`).
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        #[arg(long, default_value = "en")]
        lang: String,
        #[arg(long)]
        keyboard: Option<String>,
        #[arg(long)]
        work: Option<PathBuf>,
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Build a portable Windows To Go UEFI disk image from an official Windows 10/11 ISO.
    Windows {
        #[arg(long)]
        iso: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        /// WIM/ESD edition index (1-based). Default: Windows Pro if present, otherwise 1.
        #[arg(long)]
        edition_index: Option<u32>,
        #[arg(long, default_value = "en_US")]
        lang: String,
        /// Optional computer name (up to 15 NetBIOS characters).
        #[arg(long)]
        hostname: Option<String>,
        /// Optional Windows timezone name (e.g. `Pacific Standard Time`).
        #[arg(long)]
        timezone: Option<String>,
        /// Preset local account username (when set, skips Windows OOBE).
        #[arg(long)]
        username: Option<String>,
        /// Preset local account display name.
        #[arg(long)]
        full_name: Option<String>,
        /// Preset local account password.
        #[arg(long)]
        password: Option<String>,
        /// Add preset local account to Administrators (default: true).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        admin: bool,
        /// Require a new password at first login.
        #[arg(long)]
        force_password_change: bool,
        /// "This PC only" mode: omit PortableOperatingSystem=1 so major Windows upgrades work.
        #[arg(long)]
        this_pc: bool,
        /// Image size in MiB (default: 24576 = 24 GiB).
        #[arg(long, default_value_t = windows::DEFAULT_IMAGE_SIZE_MIB)]
        size_mib: u64,
        #[arg(long)]
        work: Option<PathBuf>,
        #[arg(long, hide = true)]
        in_userns: bool,
    },
    /// Build a portable, declarative NixOS UEFI disk image using official binary caches.
    Nixos {
        /// Catalog entry id (e.g. `nixos@26.05`, `nixos-kde@26.05`, `nixos-xfce@26.05`, `nixos-minimal@26.05`).
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        #[arg(long, default_value = "en_US")]
        lang: String,
        #[arg(long)]
        keyboard: Option<String>,
        #[arg(long)]
        work: Option<PathBuf>,
        #[arg(long = "kernel-arg")]
        kernel_args: Vec<String>,
        #[arg(long, hide = true)]
        in_userns: bool,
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
        Ok(code) => code,
        Err(e) => {
            emit(BuildEvent::Error {
                message: format!("{e:#}"),
            });
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::Vm {
            builder,
            apk_cache,
            no_network,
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
            if !matches!(
                builder.as_str(),
                "ubuntu" | "debian" | "fedora" | "opensuse" | "arch" | vm::PREPARE
            ) {
                bail!(
                    "unknown VM builder {builder:?}; expected \"ubuntu\", \"debian\", \"fedora\", \"opensuse\", \"arch\" or \"prepare\""
                );
            }
            let prepare = builder == vm::PREPARE;
            if prepare && apk_cache.is_none() {
                bail!("prepare fills --apk-cache: pass it");
            }
            // Preparing builds nothing: the Alpine ISO stands in for the distro's, and the
            // output is a scratch file in the work folder.
            let iso = match iso {
                Some(i) => i,
                None if prepare => alpine_iso.clone(),
                None => bail!("pass --iso"),
            };
            let out = match out {
                Some(o) => o,
                None if prepare => work
                    .clone()
                    .unwrap_or_else(|| std::env::temp_dir().join("hitch-prepare"))
                    .join("prepare.img"),
                None => bail!("pass --out"),
            };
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
                builder,
                args,
                memory_mib: memory,
                cpus,
                apk_cache: apk_cache.map(|c| absolute(&c)).transpose()?,
                no_network,
            };
            vm::run(&b, &mut emit)?;
            let _ = std::fs::remove_dir_all(&work);
            Ok(ExitCode::SUCCESS)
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
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!(
                    "the native builder needs a Linux host; Windows builds will use the builder VM"
                );
            }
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

            let euid = effective_uid();
            if in_userns {
                if euid != "0" {
                    bail!("--in-userns requires UID 0 inside the user namespace");
                }
            } else if euid != "0" {
                if let Err(reason) = check_rootless_host(&work, &euid) {
                    remove_empty_dirs(&work);
                    emit(BuildEvent::Error {
                        message: format!("rootless build unavailable: {reason}"),
                    });
                    return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
                }
                let code = reexec_in_userns(
                    "ubuntu",
                    &iso,
                    &out,
                    force,
                    source.as_deref(),
                    &lang,
                    keyboard.as_deref(),
                    &work,
                    &kernel_args,
                )?;
                remove_empty_dirs(&work);
                return Ok(code);
            }

            let req = UbuntuBuild {
                iso,
                out,
                work: work.clone(),
                source,
                lang,
                keyboard,
                kernel_args,
                out_device,
                rootless: in_userns,
            };
            let mut host = hitch_builder::host::System;
            let result = ubuntu::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Debian {
            iso,
            out,
            force,
            lang,
            keyboard,
            work,
            kernel_args,
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!(
                    "the native builder needs a Linux host; Windows builds will use the builder VM"
                );
            }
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
            let work = std::fs::canonicalize(&work)?;

            let euid = effective_uid();
            if in_userns {
                if euid != "0" {
                    bail!("--in-userns requires UID 0 inside the user namespace");
                }
            } else if euid != "0" {
                if let Err(reason) = check_rootless_host(&work, &euid) {
                    remove_empty_dirs(&work);
                    emit(BuildEvent::Error {
                        message: format!("rootless build unavailable: {reason}"),
                    });
                    return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
                }
                let code = reexec_in_userns(
                    "debian",
                    &iso,
                    &out,
                    force,
                    None,
                    &lang,
                    keyboard.as_deref(),
                    &work,
                    &kernel_args,
                )?;
                remove_empty_dirs(&work);
                return Ok(code);
            }

            let req = DebianBuild {
                iso,
                out,
                work: work.clone(),
                lang,
                keyboard,
                kernel_args,
                out_device,
                rootless: in_userns,
            };
            let mut host = hitch_builder::host::System;
            let result = debian::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Fedora {
            iso,
            out,
            force,
            lang,
            keyboard,
            work,
            kernel_args,
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!(
                    "the native builder needs a Linux host; Windows builds will use the builder VM"
                );
            }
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
            let work = std::fs::canonicalize(&work)?;

            let euid = effective_uid();
            if in_userns {
                if euid != "0" {
                    bail!("--in-userns requires UID 0 inside the user namespace");
                }
            } else if euid != "0" {
                // Fedora 44/45 Live images use EROFS with features where user-space
                // `fsck.erofs --extract` hangs inside a user namespace, and SELinux
                // labeling (`setfiles -F`) needs real xattr support. Signal the GUI
                // to fall back to `pkexec` (kernel EROFS mount + build-time labeling).
                remove_empty_dirs(&work);
                emit(BuildEvent::Error {
                    message: "rootless build unavailable: Fedora EROFS images require root (pkexec) for kernel mount and SELinux labeling".to_string(),
                });
                return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
            }

            let req = FedoraBuild {
                iso,
                out,
                work: work.clone(),
                lang,
                keyboard,
                kernel_args,
                out_device,
                rootless: in_userns,
            };
            let mut host = hitch_builder::host::System;
            let result = fedora::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Opensuse {
            iso,
            out,
            force,
            lang,
            keyboard,
            work,
            kernel_args,
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!(
                    "the native builder needs a Linux host; Windows builds will use the builder VM"
                );
            }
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
            let work = std::fs::canonicalize(&work)?;

            let euid = effective_uid();
            if in_userns {
                if euid != "0" {
                    bail!("--in-userns requires UID 0 inside the user namespace");
                }
            } else if euid != "0" {
                if let Err(reason) = check_rootless_host(&work, &euid) {
                    remove_empty_dirs(&work);
                    emit(BuildEvent::Error {
                        message: format!("rootless build unavailable: {reason}"),
                    });
                    return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
                }
                let code = reexec_in_userns(
                    "opensuse",
                    &iso,
                    &out,
                    force,
                    None,
                    &lang,
                    keyboard.as_deref(),
                    &work,
                    &kernel_args,
                )?;
                remove_empty_dirs(&work);
                return Ok(code);
            }

            let req = OpenSuseBuild {
                iso,
                out,
                work: work.clone(),
                lang,
                keyboard,
                kernel_args,
                out_device,
                rootless: in_userns,
            };
            let mut host = hitch_builder::host::System;
            let result = opensuse::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Arch {
            iso,
            out,
            force,
            source,
            lang,
            keyboard,
            work,
            kernel_args,
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!(
                    "the native builder needs a Linux host; Windows builds will use the builder VM"
                );
            }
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
            let work = std::fs::canonicalize(&work)?;

            let euid = effective_uid();
            if in_userns || euid != "0" {
                remove_empty_dirs(&work);
                emit(BuildEvent::Error {
                    message:
                        "rootless build unavailable: Arch/CachyOS pacstrap requires root (pkexec)"
                            .to_string(),
                });
                return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
            }

            let req = ArchBuild {
                bootstrap: iso,
                out,
                work: work.clone(),
                source,
                lang,
                keyboard,
                kernel_args,
                out_device,
            };
            let mut host = hitch_builder::host::System;
            let result = arch::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Atomic {
            image,
            source,
            out,
            force,
            lang,
            keyboard,
            work,
            kernel_args,
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!("native atomic builds run on Linux");
            }
            let out_device = is_block_device(&out);
            if out.exists() && !force {
                bail!("{} exists; pass --force to replace it", out.display());
            }
            let out = absolute(&out)?;
            let work = match work {
                Some(w) => absolute(&w)?,
                None => std::env::temp_dir().join(format!("hitch-build-{}", std::process::id())),
            };
            std::fs::create_dir_all(&work)?;
            let work = std::fs::canonicalize(&work)?;

            let euid = effective_uid();
            if in_userns || euid != "0" {
                remove_empty_dirs(&work);
                emit(BuildEvent::Error {
                    message:
                        "rootless build unavailable: Fedora Atomic / Bazzite bootc install requires root (pkexec)"
                            .to_string(),
                });
                return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
            }

            let req = AtomicBuild {
                image,
                source,
                out,
                work: work.clone(),
                lang,
                keyboard,
                kernel_args,
                out_device,
            };
            let mut host = hitch_builder::host::System;
            let result = atomic::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Windows {
            iso,
            out,
            force,
            edition_index,
            lang,
            hostname,
            timezone,
            username,
            full_name,
            password,
            admin,
            force_password_change,
            this_pc,
            size_mib,
            work,
            in_userns,
        } => {
            let direct_drive = windows::parse_physical_drive_number(&out).is_some();
            if !direct_drive && out.exists() && !force {
                bail!("{} exists; pass --force to replace it", out.display());
            }
            let iso = plain(std::fs::canonicalize(&iso)?);
            let out = if direct_drive {
                out
            } else {
                plain(absolute(&out)?)
            };
            let work = match work {
                Some(w) => plain(absolute(&w)?),
                None => {
                    plain(std::env::temp_dir().join(format!("hitch-build-{}", std::process::id())))
                }
            };
            std::fs::create_dir_all(&work)?;
            let work = plain(std::fs::canonicalize(&work)?);

            #[cfg(target_os = "linux")]
            {
                let euid = effective_uid();
                if in_userns || euid != "0" {
                    remove_empty_dirs(&work);
                    emit(BuildEvent::Error {
                        message: "rootless build unavailable: Windows To Go requires root (pkexec)"
                            .to_string(),
                    });
                    return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
                }
            }
            let _ = in_userns;

            let preset_account = username.map(|u| PresetAccount {
                username: u,
                full_name,
                password: password.unwrap_or_default(),
                admin,
                force_password_change,
            });
            let req = WindowsBuild {
                iso,
                out,
                work: work.clone(),
                edition_index,
                lang,
                hostname,
                timezone,
                preset_account,
                this_pc,
                size_mib,
            };
            let mut host = hitch_builder::host::System;
            let result = windows::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Nixos {
            source,
            out,
            force,
            lang,
            keyboard,
            work,
            kernel_args,
            in_userns,
        } => {
            if !cfg!(target_os = "linux") {
                bail!("native NixOS builds run on Linux");
            }
            let out_device = is_block_device(&out);
            if out.exists() && !force {
                bail!("{} exists; pass --force to replace it", out.display());
            }
            let out = absolute(&out)?;
            let work = match work {
                Some(w) => absolute(&w)?,
                None => std::env::temp_dir().join(format!("hitch-build-{}", std::process::id())),
            };
            std::fs::create_dir_all(&work)?;
            let work = std::fs::canonicalize(&work)?;

            let euid = effective_uid();
            if in_userns || euid != "0" {
                remove_empty_dirs(&work);
                emit(BuildEvent::Error {
                    message: "rootless build unavailable: NixOS install requires root (pkexec)"
                        .to_string(),
                });
                return Ok(ExitCode::from(rootless::UNAVAILABLE_EXIT));
            }

            let req = NixBuild {
                source,
                out,
                work: work.clone(),
                lang,
                keyboard,
                kernel_args,
                out_device,
            };
            let mut host = hitch_builder::host::System;
            let result = nixos::build(&req, &mut host, &mut emit);
            remove_empty_dirs(&work);
            let built = result?;
            emit(BuildEvent::Done {
                image: built.image.display().to_string(),
                size_bytes: built.size_bytes,
            });
            Ok(ExitCode::SUCCESS)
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

fn effective_uid() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|v| v.split_whitespace().nth(1))
        .unwrap_or("")
        .to_string()
}

fn check_tool_version(program: &str, flag: &str, min: (u32, u32)) -> Result<()> {
    let out = Command::new(program)
        .arg(flag)
        .output()
        .with_context(|| format!("{program} is not installed"))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // `unsquashfs -version` prints its version and exits 1 (no image argument).
    let Some(v) = rootless::tool_version(&text) else {
        if !out.status.success() {
            bail!("{program} {flag} failed ({})", out.status);
        }
        bail!("could not read {program}'s version");
    };
    if v < min {
        bail!(
            "{program} {}.{} is too old (need {}.{} or newer)",
            v.0,
            v.1,
            min.0,
            min.1
        );
    }
    Ok(())
}

fn check_rootless_host(work: &std::path::Path, uid: &str) -> Result<()> {
    check_tool_version("unshare", "--version", rootless::MIN_UTIL_LINUX)?;
    check_tool_version("unsquashfs", "-version", rootless::MIN_SQUASHFS_TOOLS)?;
    let user = std::env::var("USER").ok();
    for file in ["/etc/subuid", "/etc/subgid"] {
        let text =
            std::fs::read_to_string(file).with_context(|| format!("could not read {file}"))?;
        if !rootless::has_subid_range(&text, user.as_deref(), uid) {
            bail!("{file} has no range of 65,535+ IDs for this user");
        }
    }
    let probe = work.join("userns-probe");
    std::fs::create_dir_all(&probe)?;
    let out = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--map-auto",
            "--mount",
            "--pid",
            "--fork",
            "--propagation",
            "private",
            "--",
            "sh",
            "-c",
            "mount -t tmpfs tmpfs \"$1\" && umount \"$1\"",
            "_",
        ])
        .arg(&probe)
        .output()
        .context("starting unshare")?;
    let _ = std::fs::remove_dir(&probe);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!(
            "unprivileged user namespaces cannot mount here ({}){}",
            out.status,
            if err.is_empty() {
                String::new()
            } else {
                format!(": {err}")
            }
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reexec_in_userns(
    subcmd: &str,
    iso: &std::path::Path,
    out: &std::path::Path,
    force: bool,
    source: Option<&str>,
    lang: &str,
    keyboard: Option<&str>,
    work: &std::path::Path,
    kernel_args: &[String],
) -> Result<ExitCode> {
    let exe = std::env::current_exe().context("locating hitch-build")?;
    let mut c = Command::new("unshare");
    c.args([
        "--user",
        "--map-root-user",
        "--map-auto",
        "--mount",
        "--pid",
        "--fork",
        "--kill-child",
        "--propagation",
        "private",
        "--",
    ])
    .arg(exe)
    .args([subcmd, "--in-userns"])
    .arg("--iso")
    .arg(iso)
    .arg("--out")
    .arg(out);
    if force {
        c.arg("--force");
    }
    if let Some(s) = source {
        c.args(["--source", s]);
    }
    c.args(["--lang", lang]);
    if let Some(k) = keyboard {
        c.args(["--keyboard", k]);
    }
    c.arg("--work").arg(work);
    for a in kernel_args {
        c.args(["--kernel-arg", a]);
    }
    let status = c
        .status()
        .context("starting hitch-build in a user namespace")?;
    Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
}

/// Remove the work folder's mount points, but only if they are empty: never recurse into a
/// folder that might still have something mounted on it.
fn remove_empty_dirs(work: &std::path::Path) {
    let mut dirs = Vec::new();
    if let Ok(rd) = std::fs::read_dir(work.join("layers")) {
        dirs.extend(rd.flatten().map(|e| e.path()));
    }
    for d in ["layers", "merged", "iso", "root", "esp", "userns-probe"] {
        dirs.push(work.join(d));
    }
    dirs.push(work.to_path_buf());
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
}
