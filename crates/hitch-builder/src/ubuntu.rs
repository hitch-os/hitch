//! Build a portable `os.img` from a casper live ISO (Ubuntu and its derivatives), natively
//! on a Linux host.
//!
//! Needs root for now (loop devices, squashfs and overlay mounts, chroot); on Windows the
//! same steps will run inside the builder VM. Tools used: mount, umount, losetup, sgdisk,
//! mkfs.vfat, mkfs.ext4, tune2fs, e2fsck, du, cp, truncate, chroot.
//!
//! Nothing here touches a real drive: everything happens in `work` and the image file.

use crate::casper::{self, IsoInfo};
use crate::host::{Cmd, Host};
use crate::rootless;
use crate::togo;
use anyhow::{Context, Result, anyhow, bail};
use hitch_core::protocol::BuildEvent;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const FIRSTBOOT_SH: &str = include_str!("../../../assets/firstboot/hitch-firstboot.sh");
const FIRSTBOOT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-firstboot.service");
const ACCOUNT_SH: &str = include_str!("../../../assets/firstboot/hitch-account.sh");
const ACCOUNT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-account.service");

/// Where the ISO's package pool appears inside the chroot.
const ISO_IN_CHROOT: &str = "/media/hitch-iso";
const ISO_APT_LIST: &str = "etc/apt/hitch-iso.list";
/// The ISO pool's own key, when the system's `cdrom.sources` carries one (26.04 and later).
const ISO_APT_KEY: &str = "etc/apt/hitch-iso.asc";
/// Points at the install medium; the finished drive has none, so it is removed.
const CDROM_SOURCES: &str = "etc/apt/sources.list.d/cdrom.sources";
const BOOT_PACKAGES: &[&str] = &["grub-efi-amd64-signed", "shim-signed"];
/// Used when the ISO has no signed shim (Pop!_OS): plain GRUB, Secure Boot must be off.
const UNSIGNED_GRUB: &str = "grub-efi-amd64-bin";

/// Whether a PE file (an EFI kernel) carries an Authenticode signature table; `None` when the
/// bytes are not a PE file.
fn pe_signed(b: &[u8]) -> Option<bool> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?));
    let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    if b.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(0x3c)? as usize;
    if b.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let opt = pe + 24;
    // Where NumberOfRvaAndSizes and the data directories sit: PE32+ or PE32.
    let (count, dirs) = match u16_at(opt)? {
        0x20b => (opt + 108, opt + 112),
        0x10b => (opt + 92, opt + 96),
        _ => return None,
    };
    // Directory 4 is the certificate table.
    if u32_at(count)? < 5 {
        return Some(false);
    }
    Some(u32_at(dirs + 4 * 8 + 4)? != 0)
}

/// Which bootloader the image gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bootloader {
    /// Microsoft-signed shim + Canonical-signed GRUB: boots with Secure Boot on.
    Signed,
    /// Unsigned GRUB: the PC needs Secure Boot off.
    Unsigned,
}

const STEPS: &[&str] = &[
    "Reading the ISO",
    "Opening the system layers",
    "Creating the disk image",
    "Copying the system",
    "Removing the live session",
    "Setting up for any PC",
    "Installing packages from the ISO",
    "Building the initramfs",
    "Installing the bootloader",
    "Adding the first-boot service",
    "Finishing the image",
];

#[derive(Debug, Clone)]
pub struct UbuntuBuild {
    pub iso: PathBuf,
    /// The image to create (replaced if it exists).
    pub out: PathBuf,
    /// Scratch folder for mount points; nothing large is stored here.
    pub work: PathBuf,
    /// Install source id from the ISO's `install-sources.yaml` (default: the ISO's default).
    pub source: Option<String>,
    /// The system's language: a locale (`de_DE`) or a bare code (`en`); see `hitch_core::lang`.
    pub lang: String,
    /// XKB keyboard layouts (`de`, `us,ru`); `None` keeps the ISO's.
    pub keyboard: Option<String>,
    /// Extra kernel command-line arguments, e.g. `console=ttyS0` for a test VM.
    pub kernel_args: Vec<String>,
    /// `out` is a block device at least as big as the image (the builder VM's output disk):
    /// the image is written into its first `size_bytes`, through a size-limited loop device.
    pub out_device: bool,
    /// Build inside a user namespace without root: no loop devices, no squashfs/ext4 mounts.
    pub rootless: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub image: PathBuf,
    pub size_bytes: u64,
    /// e.g. "Ubuntu 24.04.1 LTS".
    pub system: String,
}

/// `a/b` with forward slashes on every OS (paths here are always Linux paths).
fn join(base: &Path, rest: &str) -> PathBuf {
    let b = base.to_string_lossy();
    PathBuf::from(format!(
        "{}/{}",
        b.trim_end_matches('/'),
        rest.trim_start_matches('/')
    ))
}

fn s(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Commands that undo what the build set up, run newest first.
#[derive(Debug, Default)]
struct Undo {
    actions: Vec<Action>,
}

#[derive(Debug)]
struct Action {
    cmd: Cmd,
    /// Run if `cmd` still fails after retries: a lazy unmount, only for API filesystems
    /// (proc, sys, dev, run, the ISO bind) that are not part of the image.
    fallback: Option<Cmd>,
}

const UNDO_TRIES: usize = 3;

impl Undo {
    fn push(&mut self, cmd: Cmd) {
        self.actions.push(Action {
            cmd,
            fallback: None,
        });
    }

    fn push_with_fallback(&mut self, cmd: Cmd, fallback: Cmd) {
        self.actions.push(Action {
            cmd,
            fallback: Some(fallback),
        });
    }

    fn mark(&self) -> usize {
        self.actions.len()
    }

    /// Undo down to `mark`. Every action is tried; with `strict`, the first failure is returned.
    fn unwind_to(
        &mut self,
        mark: usize,
        host: &mut dyn Host,
        emit: &mut dyn FnMut(BuildEvent),
        strict: bool,
    ) -> Result<()> {
        let mut first_err = None;
        while self.actions.len() > mark {
            let a = self.actions.pop().expect("len > mark");
            let mut result = host.run(&a.cmd);
            for _ in 1..UNDO_TRIES {
                if result.is_ok() {
                    break;
                }
                let _ = host.run(&Cmd::new("sleep").arg("1"));
                result = host.run(&a.cmd);
            }
            if let (Err(e), Some(f)) = (&result, &a.fallback) {
                emit(BuildEvent::Log {
                    line: format!("cleanup: {e:#}; detaching it lazily"),
                });
                result = host.run(f);
            }
            if let Err(e) = result {
                emit(BuildEvent::Log {
                    line: format!("cleanup: {e:#}"),
                }); // keep going: later actions still need to run
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        match first_err {
            Some(e) if strict => Err(e),
            _ => Ok(()),
        }
    }
}

struct Ctx<'a> {
    host: &'a mut dyn Host,
    emit: &'a mut dyn FnMut(BuildEvent),
    undo: Undo,
    step: u32,
    steps: &'static [&'static str],
}

impl Ctx<'_> {
    fn step(&mut self) {
        self.step += 1;
        (self.emit)(BuildEvent::Step {
            index: self.step,
            total: self.steps.len() as u32,
            label: self.steps[self.step as usize - 1].to_string(),
        });
    }

    fn log(&mut self, line: impl Into<String>) {
        (self.emit)(BuildEvent::Log { line: line.into() });
    }

    fn run(&mut self, c: Cmd) -> Result<String> {
        self.log(format!("$ {}", c.line()));
        self.host.run(&c)
    }

    /// Mount, and remember to unmount.
    fn mount(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo.push(Cmd::new("umount").arg(s(target)));
        Ok(())
    }

    /// Mount an API filesystem into the chroot; if it stays busy, it is detached lazily.
    fn mount_api(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo.push_with_fallback(
            Cmd::new("umount").arg(s(target)),
            Cmd::new("umount").arg("--lazy").arg(s(target)),
        );
        Ok(())
    }

    /// Recursively bind-mount an API filesystem (for user namespaces, where `/dev` and `/sys`
    /// carry locked submounts). Submounts inherited by `--rbind` are `MNT_LOCKED` inside a
    /// user namespace and cannot be unmounted one by one (`umount -R` fails); `umount --lazy`
    /// detaches the whole subtree in one call.
    fn mount_api_recursive(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo
            .push(Cmd::new("umount").args(["--lazy", &s(target)]));
        Ok(())
    }
}

/// Purge the live-session packages without taking anything else along. apt removes every
/// installed package that depends on a purged one, so each group is first simulated; a group
/// that would remove a package not on the list, or that apt refuses (an essential package
/// would go), is split until each part is clean. An entry that is not clean on its own is
/// kept. Every part is checked against the system as it is just before its purge.
fn purge(cx: &mut Ctx, root: &Path, pkgs: &[String]) -> Result<()> {
    let purge = |simulate: bool, pkgs: &[String]| {
        let mut args = vec!["apt-get"];
        args.push(if simulate { "--simulate" } else { "-y" });
        args.push("purge");
        args.extend(pkgs.iter().map(String::as_str));
        chroot(root, &args)
    };
    let listed: BTreeSet<&str> = pkgs.iter().map(String::as_str).collect();
    let mut kept: Vec<String> = Vec::new();
    let mut first_error = None;
    let mut queue: Vec<Vec<String>> = vec![pkgs.to_vec()];
    let mut first = true;
    while let Some(mut part) = queue.pop() {
        if !first {
            // Packages an earlier part already took along are skipped.
            let installed = installed_packages(cx, root)?;
            part.retain(|p| installed.contains(p));
            if part.is_empty() {
                continue;
            }
        }
        first = false;
        let problem = match cx.run(purge(true, &part)) {
            Ok(plan) => {
                let extra = casper::removed_by_plan(&plan)
                    .into_iter()
                    .filter(|p| !listed.contains(p.as_str()))
                    .collect::<Vec<_>>();
                if extra.is_empty() {
                    match cx.run(purge(false, &part)) {
                        Ok(_) => None,
                        Err(e) => Some(format!("{e:#}")),
                    }
                } else {
                    Some(format!("it would also remove {}", extra.join(" ")))
                }
            }
            Err(e) => Some(format!("{e:#}")),
        };
        let Some(problem) = problem else { continue };
        if first_error.is_none() {
            cx.log(format!(
                "removing them together is not clean ({problem}); trying in smaller groups"
            ));
            first_error = Some(problem.clone());
        }
        if part.len() == 1 {
            cx.log(format!("keeping {}: {problem}", part[0]));
            kept.push(part[0].clone());
        } else {
            let (a, b) = part.split_at(part.len() / 2);
            queue.push(b.to_vec());
            queue.push(a.to_vec());
        }
    }
    if !kept.is_empty() {
        cx.log(format!(
            "kept (removing them would take more than the live session): {}",
            kept.join(" ")
        ));
    }
    if kept.len() == pkgs.len() {
        bail!(
            "none of the live-session packages could be removed: {}",
            first_error.unwrap_or_default()
        );
    }
    Ok(())
}

/// After a failure, say how full the image and the work disk were (best effort).
fn log_space(host: &mut dyn Host, emit: &mut dyn FnMut(BuildEvent), req: &UbuntuBuild) {
    let root = join(&req.work, "root");
    let mut paths = vec![s(&req.work)];
    for p in [root.clone(), join(&root, "boot/efi")] {
        if host.exists(&p) {
            paths.push(s(&p));
        }
    }
    for flag in ["-h", "-i"] {
        if let Ok(out) = host.run(&Cmd::new("df").arg(flag).args(&paths)) {
            for line in out.lines() {
                emit(BuildEvent::Log {
                    line: format!("df {flag}: {line}"),
                });
            }
        }
    }
}

/// Stop anything package scripts left running inside the chroot (it keeps mounts busy).
fn stop_chroot_processes(host: &mut dyn Host, emit: &mut dyn FnMut(BuildEvent), root: &Path) {
    let root = s(root);
    let Ok(pids) = host.read_dir(Path::new("/proc")) else {
        return;
    };
    for pid in pids
        .iter()
        .filter(|p| p.chars().all(|c| c.is_ascii_digit()))
    {
        let Ok(Some(r)) = host.read_link(&PathBuf::from(format!("/proc/{pid}/root"))) else {
            continue;
        };
        if r == root || r.starts_with(&format!("{root}/")) {
            let name = host
                .read_to_string(&PathBuf::from(format!("/proc/{pid}/comm")))
                .ok()
                .flatten()
                .unwrap_or_default();
            emit(BuildEvent::Log {
                line: format!(
                    "stopping {} (pid {pid}) left running in the chroot",
                    name.trim()
                ),
            });
            let _ = host.run(&Cmd::new("kill").args(["-KILL", pid]));
        }
    }
}

fn chroot(root: &Path, args: &[&str]) -> Cmd {
    Cmd::new("chroot")
        .arg(s(root))
        .args(args)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("LC_ALL", "C")
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
}

/// Which kind of apt/dpkg live ISO is being built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKind {
    /// Ubuntu, its flavours, Linux Mint, Zorin OS, Pop!_OS (`casper/`).
    Casper,
    /// Debian Live, Kali Linux, LMDE (`live/filesystem.squashfs`).
    DebianLive,
}

impl LiveKind {
    fn bootloader_id(self) -> &'static str {
        match self {
            LiveKind::Casper => "ubuntu",
            LiveKind::DebianLive => "debian",
        }
    }
}

/// Build the image. On failure everything is unmounted and the partial image is removed.
pub fn build(
    req: &UbuntuBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    build_with_kind(req, LiveKind::Casper, host, emit)
}

/// Build a casper or Debian Live image. On failure everything is unmounted and the partial
/// image is removed.
pub(crate) fn build_with_kind(
    req: &UbuntuBuild,
    kind: LiveKind,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    let mut cx = Ctx {
        host,
        emit,
        undo: Undo::default(),
        step: 0,
        steps: if req.rootless { rootless::STEPS } else { STEPS },
    };
    match build_inner(req, kind, &mut cx) {
        Ok(b) => Ok(b),
        Err(e) => {
            let Ctx {
                host,
                emit,
                undo,
                step,
                ..
            } = &mut cx;
            stop_chroot_processes(*host, *emit, &join(&req.work, "root"));
            if *step >= 3 {
                log_space(*host, *emit, req); // the image exists: say how full it was
            }
            undo.unwind_to(0, *host, *emit, false)?;
            host.remove_file(&req.out)?;
            Err(e)
        }
    }
}

fn measure_system(cx: &mut Ctx, dir: &Path) -> Result<(u64, String)> {
    measure_system_layout(cx, dir, togo::ESP_SIZE_MIB, 0)
}

fn measure_system_layout(
    cx: &mut Ctx,
    dir: &Path,
    esp_mib: u64,
    recovery_mib: u64,
) -> Result<(u64, String)> {
    // No `-x`: nothing is mounted below the merged view, and on kernels without overlayfs
    // `xino` (Alpine's, in the builder VM) its files report their layer's device, so `-x`
    // would skip nearly all of them.
    let du = cx.run(Cmd::new("du").args(["-s", "--block-size=1"]).arg(s(dir)))?;
    let used: u64 = du
        .split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| anyhow!("could not read the system size from du: {du:?}"))?;
    let files = cx.run(Cmd::new("du").args(["-s", "--inodes"]).arg(s(dir)))?;
    let files: u64 = files
        .split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| anyhow!("could not read the file count from du: {files:?}"))?;
    let size = togo::image_size_bytes_with_extra(used, esp_mib, recovery_mib);
    let root_bytes = size - (esp_mib + recovery_mib + 2) * (1 << 20);
    let inodes = togo::root_inodes(files, root_bytes).to_string();
    cx.log(format!(
        "system uses {} MiB in {files} files; image will be {} MiB with {inodes} inodes",
        used >> 20,
        size >> 20
    ));
    Ok((size, inodes))
}

fn sgdisk_cmd_layout(target: &str, esp_mib: u64, recovery_mib: u64) -> Cmd {
    let mut cmd = Cmd::new("sgdisk")
        .arg("--clear")
        .arg(format!("--new=1:1MiB:+{esp_mib}MiB"))
        .arg("--typecode=1:ef00")
        .arg(format!("--change-name=1:{}", togo::ESP_LABEL));
    if recovery_mib > 0 {
        cmd = cmd
            .arg(format!("--new=2:0:+{recovery_mib}MiB"))
            .arg("--typecode=2:0700")
            .arg(format!("--change-name=2:{}", togo::RECOVERY_LABEL))
            .arg("--new=3:0:0")
            .arg("--typecode=3:8304")
            .arg(format!("--change-name=3:{}", togo::ROOT_LABEL));
    } else {
        cmd = cmd
            .arg("--new=2:0:0")
            .arg("--typecode=2:8304")
            .arg(format!("--change-name=2:{}", togo::ROOT_LABEL));
    }
    cmd.arg(target)
}

fn build_inner(req: &UbuntuBuild, kind: LiveKind, cx: &mut Ctx) -> Result<Built> {
    if req.rootless && req.out_device {
        bail!("rootless builds write to an image file, not a block device");
    }
    for a in &req.kernel_args {
        if !togo::valid_kernel_arg(a) {
            bail!("kernel argument {a:?} has characters Hitch does not pass to GRUB");
        }
    }
    let locale = hitch_core::lang::full_locale(&req.lang)
        .or_else(|| {
            (req.lang.contains('_') && hitch_core::lang::is_plain(&req.lang))
                .then_some(req.lang.as_str())
        })
        .ok_or_else(|| anyhow!("unknown language {:?}", req.lang))?;
    let lang = hitch_core::lang::pack_code(locale);
    if let Some(k) = &req.keyboard
        && !hitch_core::lang::is_plain(k)
    {
        bail!("keyboard layout {k:?} has characters Hitch does not write");
    }
    let work = &req.work;
    let iso = join(work, "iso");
    let root = join(work, "root");
    let esp = join(work, "esp");

    // 1. Read the ISO.
    cx.step();
    let (cleanup_mark, iso_layers) = if req.rootless {
        // Runs last on unwind (still inside the user namespace, where subuid files can be removed).
        cx.undo.push(Cmd::new("rm").args([
            "-rf",
            "--one-file-system",
            &s(&root),
            &s(&esp),
            &s(&iso),
        ]));
        let mark = cx.undo.mark();
        let layers = cx.host.extract_iso(&req.iso, &iso)?;
        (mark, layers)
    } else {
        cx.mount(&["-o", "loop,ro", &s(&req.iso)], &iso)?;
        (0, Vec::new())
    };
    let info = cx
        .host
        .read_to_string(&join(&iso, ".disk/info"))?
        .and_then(|t| IsoInfo::parse(&t));
    let system = info.as_ref().map(|i| i.name.clone()).unwrap_or_else(|| {
        match kind {
            LiveKind::Casper => "unknown casper system",
            LiveKind::DebianLive => "unknown Debian Live system",
        }
        .into()
    });
    if let Some(arch) = info.as_ref().and_then(|i| i.arch.as_deref())
        && arch != "amd64"
    {
        bail!("{system} is built for {arch}; Hitch builds amd64 systems only for now");
    }
    let live_dir = match kind {
        LiveKind::Casper => find_casper_dir(cx.host, &iso)?,
        LiveKind::DebianLive => find_live_dir(cx.host, &iso)?,
    };
    let files = cx.host.read_dir(&live_dir)?;
    let sources = match kind {
        LiveKind::Casper => cx
            .host
            .read_to_string(&join(&live_dir, "install-sources.yaml"))?,
        LiveKind::DebianLive => None,
    };
    let layout = casper::select_layout(&files, sources.as_deref(), req.source.as_deref(), lang)
        .map_err(|e| match (kind, &e) {
            (LiveKind::DebianLive, casper::LayoutError::NoSquashfs) => {
                anyhow!("no installable squashfs found in the ISO's live folder")
            }
            _ => anyhow!("{e}"),
        })?;
    cx.log(format!("{system}: layers {}", layout.layers.join(" + ")));

    let is_pop = kind == LiveKind::Casper && system.to_ascii_lowercase().contains("pop");
    let esp_mib = if is_pop {
        togo::POP_ESP_SIZE_MIB
    } else {
        togo::ESP_SIZE_MIB
    };
    let recovery_mib = if is_pop {
        let iso_mib = std::fs::metadata(&req.iso)
            .map(|m| m.len() >> 20)
            .unwrap_or(0);
        ((iso_mib + 512).max(4096)).div_ceil(256) * 256
    } else {
        0
    };
    let iso_prefix = format!("{}/", s(&iso).trim_end_matches('/'));
    let default_rel = match kind {
        LiveKind::Casper => "casper",
        LiveKind::DebianLive => "live",
    };
    let live_rel = s(&live_dir)
        .strip_prefix(&iso_prefix)
        .unwrap_or(default_rel)
        .to_string();

    enum Target {
        Loop {
            size: u64,
            loop_mark: usize,
            root_dev: String,
            fs_uuid: Option<String>,
        },
        Rootless {
            cleanup_mark: usize,
            esp: PathBuf,
            fs_uuid: String,
            recovery: Option<PathBuf>,
        },
    }

    let target = if req.rootless {
        // 2. Unpack the layers bottom-up into the build folder.
        cx.step();
        cx.host.create_dir_all(&root)?;
        for (i, layer) in layout.layers.iter().enumerate() {
            let want = format!("{live_rel}/{layer}");
            let iso_layer = iso_layers
                .iter()
                .find(|l| l.path == want)
                .ok_or_else(|| anyhow!("layer {want} was not found in the ISO"))?;
            let offset = iso_layer.offset.ok_or_else(|| {
                anyhow!("layer {layer} is stored in several extents; rootless build needs one")
            })?;
            let off_s = offset.to_string();
            let listing = cx.run(
                Cmd::new("unsquashfs")
                    .args(["-lln", "-o", &off_s])
                    .arg(s(&req.iso)),
            )?;
            let special = rootless::special_files(&listing);
            let whiteouts: Vec<String> = special
                .iter()
                .filter(|sp| sp.whiteout && rootless::safe_relative(&sp.path))
                .map(|sp| s(&join(&root, &sp.path)))
                .collect();
            for chunk in whiteouts.chunks(200) {
                cx.run(
                    Cmd::new("rm")
                        .args(["-rf", "--one-file-system"])
                        .args(chunk),
                )?;
            }
            let excl_file = join(work, &format!("excludes-{i}"));
            let mut cmd = Cmd::new("unsquashfs").args([
                "-no-progress",
                "-f",
                "-d",
                &s(&root),
                "-o",
                &off_s,
                "-xattrs-exclude",
                r"^trusted\.",
            ]);
            if !special.is_empty() {
                let mut text = String::new();
                for sp in &special {
                    text.push_str(&rootless::exclude_pattern(&sp.path));
                    text.push('\n');
                }
                cx.host.write_file(&excl_file, &text, 0o644)?;
                cmd = cmd.args(["-exclude-file", &s(&excl_file)]);
            }
            let r = cx.run(cmd.arg(s(&req.iso)));
            if !special.is_empty() {
                let _ = cx.host.remove_file(&excl_file);
            }
            r?;
        }

        // 3. Prepare the build folder and pick a UUID for the root filesystem.
        cx.step();
        cx.host.create_dir_all(&esp)?;
        let raw_uuid = cx
            .host
            .read_to_string(Path::new("/proc/sys/kernel/random/uuid"))?
            .ok_or_else(|| anyhow!("could not read /proc/sys/kernel/random/uuid"))?;
        let fs_uuid = rootless::check_uuid(&raw_uuid)?;

        // 4. Prepare the chroot and divert tools that probe block devices.
        cx.step();
        cx.mount_api(&["--bind", &s(&esp)], &join(&root, "boot/efi"))?;
        cx.mount_api_recursive(&["--rbind", "/dev"], &join(&root, "dev"))?;
        cx.mount_api(&["-t", "proc", "proc"], &join(&root, "proc"))?;
        cx.mount_api_recursive(&["--rbind", "/sys"], &join(&root, "sys"))?;
        cx.mount_api(&["-t", "tmpfs", "tmpfs"], &join(&root, "run"))?;
        cx.host.write_file(
            &join(&root, "usr/sbin/policy-rc.d"),
            togo::policy_rc_d(),
            0o755,
        )?;
        for tool in rootless::DIVERTED {
            cx.run(chroot(
                &root,
                &["dpkg-divert", "--local", "--rename", "--add", tool],
            ))?;
        }
        cx.host.write_file(
            &join(&root, "usr/sbin/grub-install"),
            rootless::grub_install_stand_in(),
            0o755,
        )?;
        cx.host.write_file(
            &join(&root, "usr/sbin/grub-probe"),
            &rootless::grub_probe_stand_in(&fs_uuid),
            0o755,
        )?;
        let recovery = if is_pop {
            let rec_dir = join(work, "recovery");
            cx.host.create_dir_all(&rec_dir)?;
            cx.run(Cmd::new("sh").args([
                "-c",
                "cd \"$1\" && find . -mindepth 1 -type d -exec mkdir -p \"$2/{}\" \\; && find . -mindepth 1 -type f -exec cp \"{}\" \"$2/{}\" \\;",
                "sh",
                &s(&iso),
                &s(&rec_dir),
            ]))?;
            for l in &iso_layers {
                if let Some(off) = l.offset {
                    let dst = join(&rec_dir, &l.path);
                    if let Some(parent) = dst.parent() {
                        cx.host.create_dir_all(parent)?;
                    }
                    cx.run(Cmd::new("dd").args([
                        &format!("if={}", s(&req.iso)),
                        &format!("of={}", s(&dst)),
                        "bs=1M",
                        &format!("skip={off}"),
                        &format!("count={}", l.size),
                        "iflag=skip_bytes,count_bytes",
                        "status=none",
                    ]))?;
                }
            }
            cx.host.write_file(
                &join(&rec_dir, "recovery.conf"),
                &togo::pop_recovery_conf(locale, req.keyboard.as_deref()),
                0o644,
            )?;
            Some(rec_dir)
        } else {
            None
        };
        Target::Rootless {
            cleanup_mark,
            esp,
            fs_uuid,
            recovery,
        }
    } else {
        // 2. Mount the layers, stacked.
        cx.step();
        let mut layer_dirs = Vec::new();
        for (i, layer) in layout.layers.iter().enumerate() {
            let dir = join(work, &format!("layers/{i}"));
            cx.mount(
                &[
                    "-t",
                    "squashfs",
                    "-o",
                    "loop,ro",
                    &s(&join(&live_dir, layer)),
                ],
                &dir,
            )?;
            layer_dirs.push(dir);
        }
        let system_dir = if layer_dirs.len() == 1 {
            layer_dirs[0].clone()
        } else {
            // overlayfs lists the top layer first.
            let lower: Vec<String> = layer_dirs.iter().rev().map(|d| s(d)).collect();
            let merged = join(work, "merged");
            let opt = format!("ro,lowerdir={}", lower.join(":"));
            cx.mount(&["-t", "overlay", "overlay", "-o", &opt], &merged)?;
            merged
        };
        let (size, inodes) = if is_pop {
            measure_system_layout(cx, &system_dir, esp_mib, recovery_mib)?
        } else {
            measure_system(cx, &system_dir)?
        };

        // 3. Create the image: GPT with an EFI partition (+ Recovery for Pop!_OS) and root.
        cx.step();
        let out = s(&req.out);
        let size_s = size.to_string();
        // A device is used through a loop device cut to the image's size, so the GPT's backup
        // header lands at the image's end, not the device's.
        let limit: &[&str] = if req.out_device {
            &["--sizelimit", &size_s]
        } else {
            &[]
        };
        let table_target = if req.out_device {
            let l = cx
                .run(
                    Cmd::new("losetup")
                        .args(["--find", "--show"])
                        .args(limit)
                        .arg(&out),
                )?
                .trim()
                .to_string();
            if !l.starts_with("/dev/loop") {
                bail!("losetup returned {l:?}, not a loop device");
            }
            l
        } else {
            cx.host.remove_file(&req.out)?;
            cx.run(Cmd::new("truncate").args(["-s", &size_s, &out]))?;
            out.clone()
        };
        let table = cx.run(sgdisk_cmd_layout(&table_target, esp_mib, recovery_mib));
        if req.out_device {
            cx.run(Cmd::new("losetup").args(["-d", &table_target]))?;
        }
        table?;
        let loopdev = cx
            .run(
                Cmd::new("losetup")
                    .args(["--find", "--show", "--partscan"])
                    .args(limit)
                    .arg(&out),
            )?
            .trim()
            .to_string();
        if !loopdev.starts_with("/dev/loop") {
            bail!("losetup returned {loopdev:?}, not a loop device");
        }
        cx.undo.push(Cmd::new("losetup").args(["-d", &loopdev]));
        let loop_mark = cx.undo.mark();
        let esp_dev = format!("{loopdev}p1");
        let (rec_dev, root_dev) = if is_pop {
            (Some(format!("{loopdev}p2")), format!("{loopdev}p3"))
        } else {
            (None, format!("{loopdev}p2"))
        };
        let _ = cx.run(Cmd::new("udevadm").arg("settle")); // best effort; partscan is usually enough
        cx.run(Cmd::new("mkfs.vfat").args(["-F", "32", "-n", togo::ESP_FAT_LABEL, &esp_dev]))?;
        if let Some(rec_dev) = &rec_dev {
            cx.run(Cmd::new("mkfs.vfat").args([
                "-F",
                "32",
                "-n",
                togo::RECOVERY_FAT_LABEL,
                rec_dev,
            ]))?;
            let rec_mnt = join(work, "recovery");
            let rec_mark = cx.undo.mark();
            cx.mount(&[rec_dev.as_str()], &rec_mnt)?;
            cx.log("copying Pop!_OS recovery partition from ISO");
            cx.run(Cmd::new("sh").args([
                "-c",
                "cd \"$1\" && find . -mindepth 1 -type d -exec mkdir -p \"$2/{}\" \\; && find . -mindepth 1 -type f -exec cp \"{}\" \"$2/{}\" \\;",
                "sh",
                &s(&iso),
                &s(&rec_mnt),
            ]))?;
            cx.host.write_file(
                &join(&rec_mnt, "recovery.conf"),
                &togo::pop_recovery_conf(locale, req.keyboard.as_deref()),
                0o644,
            )?;
            let Ctx {
                host, emit, undo, ..
            } = cx;
            undo.unwind_to(rec_mark, *host, *emit, true)
                .context("unmounting the Pop!_OS recovery partition")?;
        }
        let fs_uuid = if is_pop {
            let raw_uuid = cx
                .host
                .read_to_string(Path::new("/proc/sys/kernel/random/uuid"))?
                .unwrap_or_default();
            let u = rootless::check_uuid(&raw_uuid)?;
            cx.run(Cmd::new("mkfs.ext4").args([
                "-q",
                "-F",
                "-L",
                togo::ROOT_LABEL,
                "-N",
                &inodes,
                "-U",
                &u,
                &root_dev,
            ]))?;
            Some(u)
        } else {
            cx.run(Cmd::new("mkfs.ext4").args([
                "-q",
                "-F",
                "-L",
                togo::ROOT_LABEL,
                "-N",
                &inodes,
                &root_dev,
            ]))?;
            None
        };

        // 4. Copy the system in and prepare the chroot.
        cx.step();
        cx.mount(&[&root_dev], &root)?;
        cx.run(Cmd::new("cp").args(["-a", &format!("{}/.", s(&system_dir)), &s(&root)]))?;
        cx.mount(&[&esp_dev], &join(&root, "boot/efi"))?;
        cx.mount_api(&["--bind", "/dev"], &join(&root, "dev"))?;
        cx.mount_api(&["--bind", "/dev/pts"], &join(&root, "dev/pts"))?;
        cx.mount_api(&["-t", "proc", "proc"], &join(&root, "proc"))?;
        cx.mount_api(&["-t", "sysfs", "sysfs"], &join(&root, "sys"))?;
        cx.mount_api(&["-t", "tmpfs", "tmpfs"], &join(&root, "run"))?;
        cx.host.write_file(
            &join(&root, "usr/sbin/policy-rc.d"),
            togo::policy_rc_d(),
            0o755,
        )?;
        Target::Loop {
            size,
            loop_mark,
            root_dev,
            fs_uuid,
        }
    };

    // 5. Remove the live session.
    cx.step();
    let (installed, protected) = dpkg_status(cx, &root)?;
    let live_packages = match kind {
        LiveKind::Casper => casper::LIVE_ONLY_PACKAGES,
        LiveKind::DebianLive => crate::debian::LIVE_ONLY_PACKAGES,
    };
    let mut remove: BTreeSet<String> = live_packages.iter().map(|p| p.to_string()).collect();
    if let Some(m) = &layout.manifest_remove
        && let Some(text) = cx.host.read_to_string(&join(&live_dir, m))?
    {
        remove.extend(casper::parse_manifest_remove(&text));
    }
    let remove: Vec<String> = remove
        .intersection(&installed)
        .filter(|p| casper::may_remove(p, lang) && !protected.contains(*p))
        .cloned()
        .collect();
    if remove.is_empty() {
        cx.log("no live-session packages installed");
    } else {
        purge(cx, &root, &remove)?;
    }
    match kind {
        LiveKind::Casper => cx.host.remove_file(&join(&root, "etc/casper.conf"))?,
        LiveKind::DebianLive => cx.host.remove_file(&join(&root, "etc/live/config.conf"))?,
    }

    // 6. Portable setup.
    cx.step();
    let h = &mut *cx.host;
    if is_pop {
        h.create_dir_all(&join(&root, "recovery"))?;
        h.write_file(
            &join(&root, "etc/fstab"),
            &togo::fstab_with_recovery(),
            0o644,
        )?;
    } else {
        h.write_file(&join(&root, "etc/fstab"), &togo::fstab(), 0o644)?;
    }
    h.write_file(&join(&root, "etc/hostname"), "hitch\n", 0o644)?;
    // Ubuntu's flavours keep Ubuntu's os-release; Hitch's first-start screen names the
    // flavour from this.
    if let Some(product) = info
        .as_ref()
        .map(IsoInfo::product)
        .filter(|p| !p.is_empty())
    {
        h.write_file(
            &join(&root, "etc/hitch/system-name"),
            &format!("{product}\n"),
            0o644,
        )?;
    }
    // Empty machine-id: the first boot makes a new one (hitch-firstboot does too).
    h.write_file(&join(&root, "etc/machine-id"), "", 0o444)?;
    h.remove_file(&join(&root, "var/lib/dbus/machine-id"))?;
    let ssh = join(&root, "etc/ssh");
    if h.exists(&ssh) {
        for f in h.read_dir(&ssh)? {
            if f.starts_with("ssh_host_") {
                h.remove_file(&join(&ssh, &f))?;
            }
        }
    }
    h.write_file(
        &join(&root, "etc/initramfs-tools/conf.d/hitch.conf"),
        togo::initramfs_conf(),
        0o644,
    )?;
    h.write_file(
        &join(&root, "etc/dracut.conf.d/hitch.conf"),
        togo::dracut_conf(),
        0o644,
    )?;
    h.write_file(
        &join(&root, "etc/default/grub.d/hitch.cfg"),
        &togo::grub_default(&req.kernel_args),
        0o644,
    )?;
    h.write_file(
        &join(&root, "etc/grub.d/01_hitch"),
        togo::grub_d_script(),
        0o755,
    )?;
    cx.run(chroot(&root, &["debconf-set-selections"]).stdin(togo::debconf_selections()))?;
    if cx
        .host
        .exists(&join(&root, "usr/libexec/gnome-initial-setup"))
    {
        let vendor_conf = match kind {
            LiveKind::Casper => togo::gnome_initial_setup_vendor_conf(),
            LiveKind::DebianLive => crate::debian::gnome_initial_setup_vendor_conf(),
        };
        cx.host.write_file(
            &join(&root, "etc/gnome-initial-setup/vendor.conf"),
            vendor_conf,
            0o644,
        )?;
    }
    if kind == LiveKind::DebianLive {
        strip_live_apt_sources(cx, &root)?;
    }
    if let Some(k) = &req.keyboard {
        cx.log(format!("keyboard: {k}"));
        cx.host.write_file(
            &join(&root, "etc/default/keyboard"),
            &hitch_core::lang::keyboard_file(k),
            0o644,
        )?;
        cx.host.write_file(
            &join(&root, "etc/X11/xorg.conf.d/00-keyboard.conf"),
            &hitch_core::lang::x11_keyboard_file(k),
            0o644,
        )?;
    }

    // 7. Kernel and boot packages the squashfs lacks, offline from the ISO's own pool
    //    (Ubuntu's installer adds them the same way).
    cx.step();
    let boot = join(&root, "boot");
    let no_kernel = kernels_in(cx.host, &boot)?.is_empty();
    let installed = installed_packages(cx, &root)?;
    let missing: Vec<&str> = if is_pop {
        // Pop!_OS boots with systemd-boot + kernelstub, not GRUB.
        let mut need = Vec::new();
        if !cx
            .host
            .exists(&join(&root, "usr/lib/systemd/boot/efi/systemd-bootx64.efi"))
            && !installed.contains("systemd-boot-efi")
        {
            need.push("systemd-boot-efi");
        }
        if !installed.contains("kernelstub") {
            need.push("kernelstub");
        }
        need
    } else {
        BOOT_PACKAGES
            .iter()
            .copied()
            .filter(|p| !installed.contains(*p))
            .collect()
    };
    let mut packs = match kind {
        LiveKind::Casper => casper::language_packs_wanted(locale, &installed),
        LiveKind::DebianLive => crate::debian::language_packs_wanted(locale, &installed),
    };
    // What the system itself would fetch for this language on first start (GNOME Initial
    // Setup runs check-language-support): taken from the ISO's pool now where it has it.
    if kind == LiveKind::Casper
        && cx
            .host
            .exists(&join(&root, "usr/bin/check-language-support"))
    {
        match cx.run(chroot(&root, &["check-language-support", "-l", lang])) {
            Ok(out) => {
                for p in out.split_whitespace() {
                    if !installed.contains(p) && !packs.iter().any(|q| q == p) {
                        packs.push(p.to_string());
                    }
                }
            }
            Err(e) => cx.log(format!("check-language-support failed: {e:#}")),
        }
    }
    let bootloader = if no_kernel || !missing.is_empty() || !packs.is_empty() {
        if missing.is_empty() && !no_kernel {
            cx.log("kernel and boot packages are already installed");
        }
        let (bootloader, lacking) = install_from_iso(cx, &iso, &root, &missing, no_kernel, &packs)?;
        if !lacking.is_empty() {
            fetch_language_support(cx, &root, &lacking);
        }
        bootloader
    } else {
        cx.log("kernel and boot packages are already installed");
        Bootloader::Signed
    };
    set_locale(cx, &root, locale, kind)?;

    // 8. Initramfs with generic drivers, for every installed kernel.
    cx.step();
    let mut kernels = kernels_in(cx.host, &boot)?;
    if kernels.is_empty() {
        // 22.04 and 24.04's single-squashfs ISOs (and some Debian Live images) keep the
        // kernel package installed with its file stripped (it sits on the ISO under
        // casper/vmlinuz or live/vmlinuz*). With the modules of exactly one kernel present,
        // that is the same kernel.
        let modules = cx.host.read_dir(&join(&root, "lib/modules"))?;
        if let [k] = modules.as_slice() {
            let iso_kernel = [
                join(&live_dir, &format!("vmlinuz-{k}")),
                join(&live_dir, "vmlinuz"),
            ]
            .into_iter()
            .find(|p| cx.host.exists(p));
            if let Some(iso_kernel) = iso_kernel {
                cx.log(format!(
                    "the kernel {k} is installed without its file; taking it from the ISO"
                ));
                cx.run(
                    Cmd::new("cp").args([s(&iso_kernel), s(&join(&boot, &format!("vmlinuz-{k}")))]),
                )?;
                kernels = vec![k.clone()];
            }
        }
    }
    if kernels.is_empty() {
        bail!("the system in this ISO has no kernel in /boot, and none could be installed");
    }
    for k in &kernels {
        cx.host
            .remove_file(&join(&boot, &format!("initrd.img-{k}")))?;
        cx.run(chroot(&root, &["update-initramfs", "-c", "-k", k]))?;
    }

    // A signed GRUB refuses an unsigned kernel when Secure Boot is on (Pop!_OS 26.04 ships
    // Ubuntu's signed shim and GRUB, but its own kernels are not signed): then the PC needs
    // Secure Boot off, and plain GRUB is used.
    let mut bootloader = bootloader;
    if bootloader == Bootloader::Signed {
        for k in &kernels {
            let head = cx
                .host
                .read_head(&join(&boot, &format!("vmlinuz-{k}")), 4096)?;
            if head.as_deref().and_then(pe_signed) == Some(false) {
                cx.log(format!("the kernel {k} is not signed for Secure Boot"));
                bootloader = Bootloader::Unsigned;
            }
        }
    }

    // 9. Bootloader: systemd-boot + kernelstub for Pop!_OS; (signed shim +) GRUB elsewhere.
    cx.step();
    let (grub_version, own_fs_uuid) = if is_pop {
        cx.log("this system has no signed bootloader: PCs need Secure Boot off to start it");
        let root_uuid = match &target {
            Target::Loop { fs_uuid, .. } => fs_uuid
                .as_deref()
                .ok_or_else(|| anyhow!("missing root UUID for Pop!_OS"))?,
            Target::Rootless { fs_uuid, .. } => fs_uuid.as_str(),
        };
        install_pop_systemd_boot(
            cx,
            &root,
            &live_dir,
            &live_rel,
            &kernels,
            root_uuid,
            &req.kernel_args,
        )?;
        ("systemd-boot".to_string(), true)
    } else {
        if bootloader == Bootloader::Unsigned {
            cx.log("this system has no signed bootloader: PCs need Secure Boot off to start it");
        }
        let bootloader_id = kind.bootloader_id();
        let bootloader_id_flag = format!("--bootloader-id={bootloader_id}");
        match &target {
            Target::Rootless { fs_uuid, .. } => {
                let script = rootless::esp_install_script_for(
                    bootloader_id,
                    bootloader == Bootloader::Signed,
                    fs_uuid,
                );
                cx.run(chroot(&root, &["sh", "-c", &script]))?;
            }
            Target::Loop { .. } => {
                let secure_boot = match bootloader {
                    Bootloader::Signed => "--uefi-secure-boot",
                    Bootloader::Unsigned => "--no-uefi-secure-boot",
                };
                for extra in [&[bootloader_id_flag.as_str()][..], &["--removable"][..]] {
                    let mut args = vec![
                        "grub-install",
                        "--target=x86_64-efi",
                        "--efi-directory=/boot/efi",
                        secure_boot,
                        "--no-nvram",
                    ];
                    args.extend_from_slice(extra);
                    cx.run(chroot(&root, &args))?;
                }
            }
        }
        if !cx
            .host
            .exists(&join(&root, "boot/efi/EFI/BOOT/BOOTX64.EFI"))
        {
            bail!("grub-install did not create EFI/BOOT/BOOTX64.EFI");
        }
        cx.run(chroot(&root, &["update-grub"]))?;
        let cfg = cx
            .host
            .read_to_string(&join(&root, "boot/grub/grub.cfg"))?
            .unwrap_or_default();
        if !cfg.contains("hitch_root") {
            bail!("update-grub did not pick up Hitch's GRUB settings; the drive would not boot");
        }
        // Each drive gets its own filesystem UUID (when GRUB can read the checksum seed that
        // allows it), so grub.cfg must not look for the image's.
        let (cfg, _) = togo::drop_root_searches(&cfg);
        cx.host
            .write_file(&join(&root, "boot/grub/grub.cfg"), &cfg, 0o644)?;
        let grub_version = cx.run(chroot(
            &root,
            &[
                "dpkg-query",
                "--showformat=${Version}",
                "--show",
                "grub-common",
            ],
        ))?;
        let own_fs_uuid = togo::grub_reads_csum_seed(&grub_version);
        (grub_version, own_fs_uuid)
    };

    // 10. First-boot service.
    cx.step();
    let h = &mut *cx.host;
    h.write_file(
        &join(&root, "usr/lib/hitch/hitch-firstboot"),
        FIRSTBOOT_SH,
        0o755,
    )?;
    h.write_file(
        &join(&root, "usr/lib/hitch/hitch-account"),
        ACCOUNT_SH,
        0o755,
    )?;
    if let Some(setup_bin) = togo::find_setup_binary() {
        let dst = join(&root, "usr/lib/hitch/hitch-setup");
        let _ = cx.run(
            Cmd::new("install")
                .args(["-m", "755"])
                .arg(&setup_bin)
                .arg(&dst),
        );
    }
    let h = &mut *cx.host;
    // hitch-account asks for the first account on screen when firstboot.conf says so.
    for (name, text) in [
        ("hitch-firstboot.service", FIRSTBOOT_UNIT),
        ("hitch-account.service", ACCOUNT_UNIT),
    ] {
        let unit = format!("etc/systemd/system/{name}");
        h.write_file(&join(&root, &unit), text, 0o644)?;
        h.symlink(
            &format!("/{unit}"),
            &join(
                &root,
                &format!("etc/systemd/system/multi-user.target.wants/{name}"),
            ),
        )?;
    }

    // 11. Clean up, unmount, finish or pack the image.
    cx.step();
    cx.host.remove_file(&join(&root, "usr/sbin/policy-rc.d"))?;
    cx.run(chroot(&root, &["apt-get", "clean"]))?;
    if cx.host.exists(&join(&root, CDROM_SOURCES)) {
        cx.log("removing the install medium's apt source");
        cx.host.remove_file(&join(&root, CDROM_SOURCES))?;
    }
    let size = match target {
        Target::Loop {
            size,
            loop_mark,
            root_dev,
            ..
        } => {
            let Ctx {
                host, emit, undo, ..
            } = cx;
            stop_chroot_processes(*host, *emit, &root);
            undo.unwind_to(loop_mark, *host, *emit, true)
                .context("unmounting the image")?;
            if own_fs_uuid {
                // Metadata checksums no longer depend on the UUID: the writer can give each drive
                // its own (GRUB finds the root by it; drives sharing one could start each other).
                let c = Cmd::new("tune2fs").args(["-O", "metadata_csum_seed", &root_dev]);
                emit(BuildEvent::Log {
                    line: format!("$ {}", c.line()),
                });
                host.run(&c)
                    .context("letting each drive get its own filesystem UUID")?;
            } else {
                emit(BuildEvent::Log {
                    line: format!(
                        "GRUB {} cannot read a filesystem whose UUID can change: drives written \
                         from this image share one filesystem UUID",
                        grub_version.trim()
                    ),
                });
            }
            let c = Cmd::new("e2fsck").args(["-fn", &root_dev]);
            emit(BuildEvent::Log {
                line: format!("$ {}", c.line()),
            });
            host.run(&c).context("checking the new filesystem")?;
            undo.unwind_to(0, *host, *emit, true)?;
            size
        }
        Target::Rootless {
            cleanup_mark,
            esp,
            fs_uuid,
            recovery,
        } => {
            for tool in rootless::DIVERTED {
                cx.host.remove_file(&join(&root, tool))?;
                cx.run(chroot(
                    &root,
                    &["dpkg-divert", "--local", "--rename", "--remove", tool],
                ))?;
            }
            {
                let Ctx {
                    host, emit, undo, ..
                } = cx;
                stop_chroot_processes(*host, *emit, &root);
                undo.unwind_to(cleanup_mark, *host, *emit, true)
                    .context("unmounting the build folder")?;
            }
            let (size, inodes) = if is_pop {
                measure_system_layout(cx, &root, esp_mib, recovery_mib)?
            } else {
                measure_system(cx, &root)?
            };
            let out = s(&req.out);
            let size_s = size.to_string();
            cx.host.remove_file(&req.out)?;
            cx.run(Cmd::new("truncate").args(["-s", &size_s, &out]))?;
            cx.run(sgdisk_cmd_layout(&out, esp_mib, recovery_mib))?;
            let esp_info = cx.run(Cmd::new("sgdisk").args(["-i", "1", &out]))?;
            let (esp_first, esp_last) =
                rootless::partition_sectors(&esp_info).ok_or_else(|| {
                    anyhow!("could not read the EFI partition from sgdisk: {esp_info:?}")
                })?;
            let root_part_num = if recovery.is_some() { "3" } else { "2" };
            let root_info = cx.run(Cmd::new("sgdisk").args(["-i", root_part_num, &out]))?;
            let (root_first, root_last) =
                rootless::partition_sectors(&root_info).ok_or_else(|| {
                    anyhow!("could not read the root partition from sgdisk: {root_info:?}")
                })?;
            cx.host.write_fat(
                &req.out,
                esp_first * 512,
                (esp_last - esp_first + 1) * 512,
                togo::ESP_FAT_LABEL,
                &esp,
            )?;
            if let Some(rec_dir) = &recovery {
                let rec_info = cx.run(Cmd::new("sgdisk").args(["-i", "2", &out]))?;
                let (rec_first, rec_last) =
                    rootless::partition_sectors(&rec_info).ok_or_else(|| {
                        anyhow!("could not read the recovery partition from sgdisk: {rec_info:?}")
                    })?;
                cx.host.write_fat(
                    &req.out,
                    rec_first * 512,
                    (rec_last - rec_first + 1) * 512,
                    togo::RECOVERY_FAT_LABEL,
                    rec_dir,
                )?;
                let _ = cx.run(Cmd::new("rm").args(["-rf", "--one-file-system", &s(rec_dir)]));
            }
            let root_off = root_first * 512;
            let root_kib = rootless::ext4_size_kib(root_first, root_last);
            let mut mkfs = Cmd::new("mkfs.ext4").args([
                "-q",
                "-F",
                "-L",
                togo::ROOT_LABEL,
                "-N",
                &inodes,
                "-U",
                &fs_uuid,
            ]);
            if own_fs_uuid {
                mkfs = mkfs.args(["-O", "metadata_csum_seed"]);
            } else {
                cx.log(format!(
                    "GRUB {} cannot read a filesystem whose UUID can change: drives written \
                     from this image share one filesystem UUID",
                    grub_version.trim()
                ));
            }
            mkfs = mkfs
                .args(["-E", &format!("offset={root_off}")])
                .args(["-d", &s(&root)])
                .arg(&out)
                .arg(format!("{root_kib}K"));
            cx.run(mkfs).context("creating the root filesystem")?;
            let Ctx {
                host, emit, undo, ..
            } = cx;
            undo.unwind_to(0, *host, *emit, true)?;
            size
        }
    };

    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system,
    })
}

/// The casper folder: usually `casper`, sometimes `casper_<something>` (Pop!_OS).
fn find_casper_dir(host: &mut dyn Host, iso: &Path) -> Result<PathBuf> {
    for name in host.read_dir(iso)? {
        if !name.starts_with("casper") {
            continue;
        }
        let dir = join(iso, &name);
        if let Ok(files) = host.read_dir(&dir)
            && files.iter().any(|f| f.ends_with(".squashfs"))
        {
            return Ok(dir);
        }
    }
    bail!("this ISO has no casper folder; it is not an Ubuntu-style live ISO")
}

/// The Debian Live folder: `live/` containing `*.squashfs` (Debian, Kali Linux, LMDE).
fn find_live_dir(host: &mut dyn Host, iso: &Path) -> Result<PathBuf> {
    for name in host.read_dir(iso)? {
        if name != "live" {
            continue;
        }
        let dir = join(iso, &name);
        if let Ok(files) = host.read_dir(&dir)
            && files.iter().any(|f| f.ends_with(".squashfs"))
        {
            return Ok(dir);
        }
    }
    bail!("this ISO has no live folder; it is not a Debian Live ISO")
}

/// Strip `file:/run/live/medium` / `cdrom:` entries from Debian Live's apt sources.
fn strip_live_apt_sources(cx: &mut Ctx, root: &Path) -> Result<()> {
    let sources_list = join(root, "etc/apt/sources.list");
    if let Some(text) = cx.host.read_to_string(&sources_list)? {
        let (clean, removed) = crate::debian::strip_live_apt_sources(&text);
        if removed > 0 {
            cx.log(format!(
                "removed {removed} install-medium source line(s) from /etc/apt/sources.list"
            ));
            cx.host.write_file(&sources_list, &clean, 0o644)?;
        }
    }
    Ok(())
}

/// Kernel versions with a `vmlinuz-<version>` in /boot.
fn kernels_in(host: &mut dyn Host, boot: &Path) -> Result<Vec<String>> {
    Ok(host
        .read_dir(boot)?
        .into_iter()
        .filter_map(|f| f.strip_prefix("vmlinuz-").map(str::to_string))
        .collect())
}

fn installed_packages(cx: &mut Ctx, root: &Path) -> Result<BTreeSet<String>> {
    Ok(dpkg_status(cx, root)?.0)
}

/// Installed packages, and those dpkg must keep: essential, or priority required/important.
fn dpkg_status(cx: &mut Ctx, root: &Path) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let out = cx.run(chroot(
        root,
        &[
            "dpkg-query",
            "-W",
            "--showformat=${db:Status-Abbrev} ${Package} ${Essential} ${Priority}\\n",
        ],
    ))?;
    let mut installed = BTreeSet::new();
    let mut protected = BTreeSet::new();
    for l in out.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 2 || !f[0].starts_with("ii") {
            continue;
        }
        installed.insert(f[1].to_string());
        if f.get(2) == Some(&"yes") || matches!(f.get(3), Some(&"required" | &"important")) {
            protected.insert(f[1].to_string());
        }
    }
    Ok((installed, protected))
}

/// Install packages offline from the ISO's signed package pool, plus a kernel when
/// `kernel` is set (the ISO's own choice: an HWE kernel if it has one).
/// The system locale: generated, and set as the default.
fn set_locale(cx: &mut Ctx, root: &Path, locale: &str, kind: LiveKind) -> Result<()> {
    if !cx.host.exists(&join(root, "usr/sbin/locale-gen")) {
        cx.log("this system has no locale-gen: its language setting is kept");
        return Ok(());
    }
    let utf8 = format!("{locale}.UTF-8");
    cx.log(format!("language: {utf8}"));
    match kind {
        LiveKind::Casper => {
            cx.run(chroot(root, &["locale-gen", &utf8]))?;
        }
        LiveKind::DebianLive => {
            // Debian's locale-gen reads /etc/locale.gen and does not take locale arguments.
            let gen_path = join(root, "etc/locale.gen");
            let current = cx.host.read_to_string(&gen_path)?.unwrap_or_default();
            let updated = crate::debian::enable_locale_in_gen(&current, &utf8);
            cx.host.write_file(&gen_path, &updated, 0o644)?;
            cx.run(chroot(root, &["locale-gen"]))?;
        }
    }
    cx.run(chroot(root, &["update-locale", &format!("LANG={utf8}")]))?;
    Ok(())
}

/// Boot packages and a kernel the system lacks (required), and language packs (optional:
/// those the pool has), from the ISO's own package pool.
fn install_from_iso(
    cx: &mut Ctx,
    iso: &Path,
    root: &Path,
    pkgs: &[&str],
    kernel: bool,
    packs: &[String],
) -> Result<(Bootloader, Vec<String>)> {
    let dists = join(iso, "dists");
    if !cx.host.exists(&dists) || !cx.host.exists(&join(iso, "pool")) {
        if pkgs.is_empty() && !kernel {
            cx.log(format!(
                "the ISO has no package pool for {}",
                packs.join(", ")
            ));
            return Ok((Bootloader::Signed, packs.to_vec()));
        }
        let mut lacks: Vec<&str> = pkgs.to_vec();
        if kernel {
            lacks.push("a kernel");
        }
        bail!(
            "the system lacks {} and the ISO has no package pool to install them from",
            lacks.join(", ")
        );
    }
    let suites = cx.host.read_dir(&dists)?;
    let suite = togo::pick_suite(&suites).ok_or_else(|| anyhow!("the ISO's dists/ is empty"))?;
    let components: Vec<String> = cx
        .host
        .read_dir(&join(&dists, &suite))?
        .into_iter()
        .filter(|c| !c.contains('.') && c != "Release" && c != "InRelease")
        .collect();
    cx.mount_api(&["--bind", &s(iso)], &join(root, ISO_IN_CHROOT))?;
    let key = cx
        .host
        .read_to_string(&join(root, CDROM_SOURCES))?
        .as_deref()
        .and_then(togo::inline_signed_by);
    let signed_by = match key {
        Some(k) => {
            cx.log("the ISO's packages are signed with its own key; using it");
            cx.host.write_file(&join(root, ISO_APT_KEY), &k, 0o644)?;
            Some(format!("/{ISO_APT_KEY}"))
        }
        None => None,
    };
    let release = join(&dists, &suite);
    let trust = match &signed_by {
        Some(k) => togo::PoolTrust::Key(k),
        None if !cx.host.exists(&join(&release, "Release.gpg"))
            && !cx.host.exists(&join(&release, "InRelease")) =>
        {
            cx.log("the ISO's package pool is not signed; it is part of the same ISO as the system, so it is used as is");
            togo::PoolTrust::Unsigned
        }
        None => togo::PoolTrust::Keyring,
    };
    cx.host.write_file(
        &join(root, ISO_APT_LIST),
        &togo::iso_apt_source(ISO_IN_CHROOT, &suite, &components, trust),
        0o644,
    )?;
    let list = format!("Dir::Etc::SourceList=/{ISO_APT_LIST}");
    let apt = |tool: &'static str, verb: &[&str]| {
        let mut a = vec![
            tool,
            "-o",
            list.as_str(),
            "-o",
            "Dir::Etc::SourceParts=-",
            "-o",
            "APT::Get::List-Cleanup=0",
        ];
        a.extend_from_slice(verb);
        chroot(root, &a)
    };
    cx.run(apt("apt-get", &["update"]))?;
    let mut kernel_pkg = Vec::new();
    if kernel {
        let names = cx.run(apt("apt-cache", &["pkgnames", "linux-"]))?;
        let names: Vec<String> = names.lines().map(|l| l.trim().to_string()).collect();
        match togo::pick_kernel_package(&names) {
            Some(k) => {
                cx.log(format!("installing kernel {k}"));
                kernel_pkg.push(k);
            }
            // Ubuntu Studio 24.04: no kernel in the pool, but its modules are installed and
            // the kernel itself is casper/vmlinuz, which step 8 takes.
            None => cx.log("the ISO's package pool has no generic or low-latency kernel"),
        }
    }
    let install = |pkgs: &[String]| {
        let mut args = vec!["install", "-y", "--no-install-recommends"];
        args.extend(pkgs.iter().map(String::as_str));
        apt("apt-get", &args)
    };
    let mut wanted: Vec<String> = pkgs.iter().map(|p| p.to_string()).collect();
    wanted.extend(kernel_pkg.iter().cloned());
    let mut bootloader = Bootloader::Signed;
    let result = if wanted.is_empty() {
        Ok(String::new())
    } else {
        cx.run(install(&wanted))
    };
    if let Err(e) = result {
        // No signed bootloader in the pool (Pop!_OS, Kali Live): fall back to plain GRUB
        // from the pool or the system itself, if there is one.
        let err_text = e.to_string();
        let missing_signed = err_text.contains("has no installation candidate")
            || err_text.contains("Unable to locate package");
        let pool = cx.run(apt("apt-cache", &["pkgnames", "shim"]))?;
        if pkgs.is_empty() || (!missing_signed && pool.lines().any(|l| l.trim() == "shim-signed")) {
            return Err(e);
        }
        let grubs = cx.run(apt("apt-cache", &["pkgnames", "grub-efi-amd64"]))?;
        let have_grub = installed_packages(cx, root)?.contains(UNSIGNED_GRUB);
        if !have_grub && !grubs.lines().any(|l| l.trim() == UNSIGNED_GRUB) {
            bail!(
                "the ISO has no signed shim and no GRUB for UEFI to install (its pool offers: {})",
                grubs.split_whitespace().collect::<Vec<_>>().join(", ")
            );
        }
        cx.log("the ISO has no signed shim; installing GRUB without Secure Boot support");
        let mut wanted = kernel_pkg.clone();
        if !have_grub {
            wanted.push(UNSIGNED_GRUB.to_string());
        }
        if !wanted.is_empty() {
            cx.run(install(&wanted))?;
        }
        bootloader = Bootloader::Unsigned;
    }

    let mut lacking = Vec::new();
    if !packs.is_empty() {
        let pool = cx.run(apt("apt-cache", &["pkgnames"]))?;
        let pool: BTreeSet<&str> = pool.lines().map(str::trim).collect();
        let (have, lack): (Vec<String>, Vec<String>) = packs
            .iter()
            .cloned()
            .partition(|p| pool.contains(p.as_str()));
        if !lack.is_empty() {
            cx.log(format!("not on this ISO: {}", lack.join(", ")));
        }
        lacking = lack;
        if !have.is_empty() {
            cx.log(format!("installing language support: {}", have.join(", ")));
            if let Err(e) = cx.run(install(&have)) {
                cx.log(format!("language support could not be installed: {e:#}"));
            }
        }
    }

    cx.host.remove_file(&join(root, ISO_APT_LIST))?;
    if signed_by.is_some() {
        cx.host.remove_file(&join(root, ISO_APT_KEY))?;
    }
    let lists = join(root, "var/lib/apt/lists");
    if cx.host.exists(&lists) {
        for f in cx.host.read_dir(&lists)? {
            if f.starts_with("_media_hitch-iso") {
                cx.host.remove_file(&join(&lists, &f))?;
            }
        }
    }
    Ok((bootloader, lacking))
}

/// Remove the package lists the ISO's system came with. First-start setup offers language
/// support that apt lists as available, and tries to download it even offline (it only asks
/// whether a network exists); without lists nothing is listed. The first `apt update` (the
/// updater runs one by itself) fetches fresh lists; these were out of date anyway.
fn forget_package_lists(cx: &mut Ctx, root: &Path) {
    let lists = join(root, "var/lib/apt/lists");
    let Ok(names) = cx.host.read_dir(&lists) else {
        return;
    };
    let mut gone = 0;
    for f in names {
        if f != "lock"
            && f != "partial"
            && f != "auxfiles"
            && cx.host.remove_file(&join(&lists, &f)).is_ok()
        {
            gone += 1;
        }
    }
    if gone > 0 {
        cx.log(format!(
            "removed {gone} out-of-date package lists, so first start does not try to download \
             language support"
        ));
    }
}

/// Language support the ISO lacks, from the distro's own servers. Without it the system is
/// only partly in its language, and its first-start setup tries to fetch it, even offline.
/// Best effort: an offline build leaves that to the system.
fn fetch_language_support(cx: &mut Ctx, root: &Path, packs: &[String]) {
    cx.log(format!(
        "fetching language support from the distro's servers: {}",
        packs.join(", ")
    ));
    // Name lookups in the chroot: its resolv.conf usually points into /run, empty here.
    let mut made = None;
    if let Ok(Some(target)) = cx.host.read_link(&join(root, "etc/resolv.conf")) {
        let path = if target.starts_with('/') {
            join(root, &target)
        } else {
            join(&join(root, "etc"), &target)
        };
        if !cx.host.exists(&path)
            && let Ok(Some(host)) = cx.host.read_to_string(Path::new("/etc/resolv.conf"))
            && let Some(dir) = path.parent()
            && cx.host.create_dir_all(dir).is_ok()
            && cx.host.write_file(&path, &host, 0o644).is_ok()
        {
            made = Some(path);
        }
    }
    // The install medium's source would fail the update; it goes in step 11 anyway.
    let cdrom = join(root, CDROM_SOURCES);
    let stash = cx.host.read_to_string(&cdrom).ok().flatten();
    if stash.is_some() {
        let _ = cx.host.remove_file(&cdrom);
    }
    // Only what the archive has: one unknown name makes apt refuse the whole install.
    let result = cx
        .run(chroot(root, &["apt-get", "update"]))
        .and_then(|_| cx.run(chroot(root, &["apt-cache", "pkgnames"])))
        .and_then(|names| {
            let known: BTreeSet<&str> = names.lines().map(str::trim).collect();
            let (have, lack): (Vec<&String>, Vec<&String>) =
                packs.iter().partition(|p| known.contains(p.as_str()));
            if !lack.is_empty() {
                let lack: Vec<&str> = lack.iter().map(|p| p.as_str()).collect();
                cx.log(format!("not in the distro's archive: {}", lack.join(", ")));
            }
            if have.is_empty() {
                return Ok(String::new());
            }
            let mut install = vec!["apt-get", "install", "-y", "--no-install-recommends"];
            install.extend(have.iter().map(|p| p.as_str()));
            cx.run(chroot(root, &install))
        });
    match result {
        Ok(_) => cx.log("language support installed"),
        Err(e) => {
            cx.log(format!(
                "language support could not be fetched (offline?): {e:#}; the system can add \
                 it later from Settings"
            ));
            forget_package_lists(cx, root);
        }
    }
    if let Some(text) = stash {
        let _ = cx.host.write_file(&cdrom, &text, 0o644);
    }
    if let Some(p) = made {
        let _ = cx.host.remove_file(&p);
    }
}

/// Install native `systemd-boot` + `kernelstub` + Recovery boot entry for Pop!_OS.
fn install_pop_systemd_boot(
    cx: &mut Ctx,
    root: &Path,
    live_dir: &Path,
    live_rel: &str,
    kernels: &[String],
    fs_uuid: &str,
    kernel_args: &[String],
) -> Result<()> {
    let sd_efi = join(root, "usr/lib/systemd/boot/efi/systemd-bootx64.efi");
    if !cx.host.exists(&sd_efi) {
        bail!("Pop!_OS image is missing /usr/lib/systemd/boot/efi/systemd-bootx64.efi");
    }

    let esp = join(root, "boot/efi");
    let boot_dir = join(&esp, "EFI/BOOT");
    let sd_dir = join(&esp, "EFI/systemd");
    let pop_dir_rel = format!("EFI/Pop_OS-{fs_uuid}");
    let pop_dir = join(&esp, &pop_dir_rel);
    let rec_efi_dir = join(&esp, "EFI/Recovery");
    let loader_dir = join(&esp, "loader");
    let entries_dir = join(&loader_dir, "entries");

    for d in [
        &boot_dir,
        &sd_dir,
        &pop_dir,
        &rec_efi_dir,
        &loader_dir,
        &entries_dir,
    ] {
        cx.host.create_dir_all(d)?;
    }

    // Install systemd-boot on both the removable path (no NVRAM needed) and standard path.
    cx.run(Cmd::new("cp").args([&s(&sd_efi), &s(&join(&boot_dir, "BOOTX64.EFI"))]))?;
    cx.run(Cmd::new("cp").args([&s(&sd_efi), &s(&join(&sd_dir, "systemd-bootx64.efi"))]))?;

    // Copy the newest installed kernel + initrd into EFI/Pop_OS-<uuid>/.
    let kernel = kernels
        .last()
        .ok_or_else(|| anyhow!("no kernel found for Pop!_OS systemd-boot"))?;
    let vmlinuz = join(root, &format!("boot/vmlinuz-{kernel}"));
    let initrd = join(root, &format!("boot/initrd.img-{kernel}"));
    cx.run(Cmd::new("cp").args([&s(&vmlinuz), &s(&join(&pop_dir, "vmlinuz.efi"))]))?;
    cx.run(Cmd::new("cp").args([&s(&initrd), &s(&join(&pop_dir, "initrd.img"))]))?;

    let mut extra = String::new();
    for a in kernel_args {
        extra.push(' ');
        extra.push_str(a);
    }

    cx.host.write_file(
        &join(&loader_dir, "loader.conf"),
        "default Pop_OS-current\ntimeout 3\nconsole-mode max\n",
        0o644,
    )?;
    cx.host.write_file(
        &join(&entries_dir, "Pop_OS-current.conf"),
        &format!(
            "title Pop!_OS\n\
             linux /{pop_dir_rel}/vmlinuz.efi\n\
             initrd /{pop_dir_rel}/initrd.img\n\
             options root=UUID={fs_uuid} ro quiet loglevel=0 systemd.show_status=false splash{extra}\n"
        ),
        0o644,
    )?;

    // Copy live kernel + initrd for the Pop!_OS Recovery boot entry.
    // On Pop!_OS ISOs `casper` is a symlink to `casper_pop-os_...`; FAT32 does not store
    // symlinks, so point `live-media-path` at the real target directory name.
    let rec_casper = cx
        .host
        .read_link(live_dir)?
        .map(|t| t.trim_start_matches('/').trim_end_matches('/').to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| live_rel.to_string());
    let rec_vmlinuz = ["vmlinuz.efi", "vmlinuz"]
        .iter()
        .map(|n| join(live_dir, n))
        .find(|p| cx.host.exists(p));
    let rec_initrd = ["initrd.gz", "initrd"]
        .iter()
        .map(|n| join(live_dir, n))
        .find(|p| cx.host.exists(p));
    if let (Some(rv), Some(ri)) = (rec_vmlinuz, rec_initrd) {
        cx.run(Cmd::new("cp").args([&s(&rv), &s(&join(&rec_efi_dir, "vmlinuz.efi"))]))?;
        cx.run(Cmd::new("cp").args([&s(&ri), &s(&join(&rec_efi_dir, "initrd.gz"))]))?;
        cx.host.write_file(
            &join(&entries_dir, "Recovery.conf"),
            &format!(
                "title Pop!_OS recovery\n\
                 options boot=casper hostname=recovery userfullname=Recovery username=recovery live-media-path=/{rec_casper} noprompt\n\
                 linux /EFI/Recovery/vmlinuz.efi\n\
                 initrd /EFI/Recovery/initrd.gz\n"
            ),
            0o644,
        )?;
    }

    // Configure kernelstub so future `apt upgrade` kernel updates update systemd-boot natively.
    cx.host.create_dir_all(&join(root, "etc/kernelstub"))?;
    cx.host.write_file(
        &join(root, "etc/kernelstub/configuration"),
        togo::pop_kernelstub_config(),
        0o644,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;

    const SOURCES: &str = "- default: true\n  id: ubuntu-desktop-minimal\n  path: minimal.squashfs\n  type: fsimage-layered\n  variant: desktop\n";

    fn req() -> UbuntuBuild {
        UbuntuBuild {
            iso: "/isos/ubuntu.iso".into(),
            out: "/out/os.img".into(),
            work: "/w".into(),
            source: None,
            lang: "en".into(),
            keyboard: None,
            kernel_args: vec![],
            out_device: false,
            rootless: false,
        }
    }

    fn host() -> FakeHost {
        let mut h = FakeHost::default();
        // Before the general dpkg-query answer below (the first that matches is used).
        h.answer(
            "chroot /w/root dpkg-query --showformat=${Version} --show grub-common",
            "2.12-1ubuntu7",
        );
        h.dir(
            "/w/iso",
            &[".disk", "EFI", "boot", "casper", "dists", "pool"],
        );
        h.dir(
            "/w/iso/casper",
            &[
                "install-sources.yaml",
                "minimal.en.squashfs",
                "minimal.squashfs",
                "minimal.standard.live.squashfs",
                "vmlinuz",
            ],
        );
        h.dir("/w/iso/dists", &["noble", "stable", "unstable"]);
        h.dir(
            "/w/iso/dists/noble",
            &["Release", "Release.gpg", "main", "restricted"],
        );
        h.dir("/w/iso/pool", &["main"]);
        h.file("/w/iso/dists/noble/Release.gpg", "");
        h.dir(
            "/w/root/boot",
            &[
                "grub",
                "initrd.img-6.8.0-41-generic",
                "vmlinuz-6.8.0-41-generic",
            ],
        );
        h.dir("/w/root/etc/ssh", &["ssh_config", "ssh_host_ed25519_key"]);
        h.dir(
            "/w/root/var/lib/apt/lists",
            &["_media_hitch-iso_dists_noble_Release", "lock"],
        );
        h.file(
            "/w/iso/.disk/info",
            "Ubuntu 24.04.1 LTS \"Noble Numbat\" - Release amd64 (20240827)",
        );
        h.file("/w/iso/casper/install-sources.yaml", SOURCES);
        h.file("/w/root/etc/ssh/ssh_host_ed25519_key", "secret");
        h.file(
            "/w/root/var/lib/apt/lists/_media_hitch-iso_dists_noble_Release",
            "x",
        );
        h.file("/w/root/boot/efi/EFI/BOOT/BOOTX64.EFI", "shim");
        h.file(
            "/w/root/boot/grub/grub.cfg",
            "linux /boot/vmlinuz root=UUID=x ro ${hitch_root}",
        );
        h.answer("du -s --inodes", "412345\t/w/merged\n");
        h.answer("du ", "9663676416\t/w/merged\n");
        h.answer("losetup --find", "/dev/loop7\n");
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash\nii  casper\nrc  ubiquity\nii  libc6\n",
        );
        h
    }

    fn run(h: &mut FakeHost) -> (Result<Built>, Vec<BuildEvent>) {
        let mut events = Vec::new();
        let r = build(&req(), h, &mut |e| events.push(e));
        (r, events)
    }

    fn mounts_balanced(h: &FakeHost) {
        let mounts = h.ran.iter().filter(|l| l.starts_with("mount ")).count();
        let umounts = h.ran.iter().filter(|l| l.starts_with("umount ")).count();
        assert_eq!(
            mounts,
            umounts,
            "every mount is undone:\n{}",
            h.ran.join("\n")
        );
    }

    #[test]
    fn builds_a_layered_ubuntu_iso() {
        let mut h = host();
        let (r, events) = run(&mut h);
        let built = r.unwrap();
        assert_eq!(built.system, "Ubuntu 24.04.1 LTS");
        assert_eq!(built.size_bytes, togo::image_size_bytes(9663676416));

        let steps = events
            .iter()
            .filter(|e| matches!(e, BuildEvent::Step { .. }))
            .count();
        assert_eq!(steps, STEPS.len());

        // Layers stacked bottom-up, the live layer left out.
        assert!(h.ran.contains(
            &"mount -t squashfs -o loop,ro /w/iso/casper/minimal.squashfs /w/layers/0".into()
        ));
        assert!(h.ran.contains(
            &"mount -t squashfs -o loop,ro /w/iso/casper/minimal.en.squashfs /w/layers/1".into()
        ));
        assert!(h.ran.contains(
            &"mount -t overlay overlay -o ro,lowerdir=/w/layers/1:/w/layers/0 /w/merged".into()
        ));
        assert!(!h.ran.iter().any(|l| l.contains("live.squashfs")));

        // Only installed live packages are purged.
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge casper".into())
        );

        // Ordering that matters.
        let pos = |p: &str| {
            h.position(p)
                .unwrap_or_else(|| panic!("missing `{p}`:\n{}", h.ran.join("\n")))
        };
        assert!(pos("sgdisk --clear") < pos("losetup --find"));
        assert!(pos("cp -a /w/merged/. /w/root") < pos("chroot /w/root apt-get -y purge"));
        assert!(pos("chroot /w/root debconf-set-selections") < pos("chroot /w/root apt-get -o"));
        assert!(
            pos("chroot /w/root update-initramfs -c -k 6.8.0-41-generic")
                < pos("chroot /w/root update-grub")
        );
        assert!(pos("chroot /w/root grub-install") < pos("chroot /w/root update-grub"));
        assert!(pos("umount /w/root") < pos("e2fsck -fn /dev/loop7p2"));
        // GRUB 2.12 reads a checksum seed: the writer may give each drive its own fs UUID.
        assert!(pos("umount /w/root") < pos("tune2fs -O metadata_csum_seed /dev/loop7p2"));
        assert!(pos("tune2fs -O metadata_csum_seed") < pos("e2fsck -fn /dev/loop7p2"));
        assert!(pos("e2fsck -fn /dev/loop7p2") < pos("losetup -d /dev/loop7"));
        assert_eq!(h.ran.last().unwrap(), "umount /w/iso");
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("--removable") && l.contains("--no-nvram"))
        );
        assert!(!h.ran.iter().any(|l| l.contains("efibootmgr")));
        mounts_balanced(&h);

        // Files.
        let f = |p: &str| h.files.get(p).unwrap_or_else(|| panic!("missing file {p}"));
        assert_eq!(f("/w/root/etc/fstab"), &togo::fstab());
        assert_eq!(f("/w/root/etc/machine-id"), "");
        assert_eq!(h.modes["/w/root/etc/grub.d/01_hitch"], 0o755);
        assert_eq!(h.modes["/w/root/usr/lib/hitch/hitch-firstboot"], 0o755);
        assert!(f("/w/root/usr/lib/hitch/hitch-firstboot").starts_with("#!/bin/bash"));
        assert_eq!(
            h.links["/w/root/etc/systemd/system/multi-user.target.wants/hitch-firstboot.service"],
            "/etc/systemd/system/hitch-firstboot.service"
        );
        assert_eq!(
            h.links["/w/root/etc/systemd/system/multi-user.target.wants/hitch-account.service"],
            "/etc/systemd/system/hitch-account.service"
        );
        assert!(!h.files.contains_key("/w/root/etc/ssh/ssh_host_ed25519_key"));
        assert!(!h.files.contains_key("/w/root/usr/sbin/policy-rc.d"));
        assert!(!h.files.contains_key("/w/root/etc/apt/hitch-iso.list"));
        assert!(
            !h.files
                .contains_key("/w/root/var/lib/apt/lists/_media_hitch-iso_dists_noble_Release")
        );
    }

    #[test]
    fn iso_pool_installs_only_missing_boot_packages() {
        let mut h = host();
        run(&mut h).0.unwrap();
        assert!(h.ran.contains(
            &"chroot /w/root apt-get -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 install -y --no-install-recommends grub-efi-amd64-signed shim-signed".into()
        ));

        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  grub-efi-amd64-signed\nii  shim-signed\n",
        );
        run(&mut h).0.unwrap();
        assert!(!h.ran.iter().any(|l| l.contains("apt-get -o")));
    }

    #[test]
    fn iso_pool_signed_with_its_own_key() {
        let mut h = host();
        let key = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nmDMEao5x\n-----END PGP PUBLIC KEY BLOCK-----\n";
        let indented: String = key
            .lines()
            .map(|l| {
                if l.is_empty() {
                    " .\n".to_string()
                } else {
                    format!(" {l}\n")
                }
            })
            .collect();
        h.file(
            "/w/root/etc/apt/sources.list.d/cdrom.sources",
            &format!("Types: deb\nURIs: file:///cdrom\nSigned-By:\n{indented}"),
        );
        run(&mut h).0.unwrap();
        let wrote = |p: &str| {
            h.written
                .iter()
                .find(|(k, _)| k == p)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("{p} not written"))
        };
        assert_eq!(wrote("/w/root/etc/apt/hitch-iso.asc"), key);
        assert!(
            wrote("/w/root/etc/apt/hitch-iso.list")
                .starts_with("deb [check-date=no signed-by=/etc/apt/hitch-iso.asc] file:")
        );
        for gone in [
            "/w/root/etc/apt/hitch-iso.asc",
            "/w/root/etc/apt/hitch-iso.list",
            "/w/root/etc/apt/sources.list.d/cdrom.sources",
        ] {
            assert!(!h.files.contains_key(gone), "{gone} left in the image");
        }
    }

    #[test]
    fn failure_unmounts_everything_and_removes_the_image() {
        let mut h = host();
        h.file("/out/os.img", "partial");
        h.fail_on = Some("chroot /w/root update-grub".into());
        let (r, events) = run(&mut h);
        assert!(r.unwrap_err().to_string().contains("update-grub"));
        mounts_balanced(&h);
        let detach = h
            .position("losetup -d /dev/loop7")
            .expect("loop device detached");
        assert!(h.position("umount /w/root").unwrap() < detach);
        assert_eq!(h.ran.last().unwrap(), "umount /w/iso");
        assert!(!h.files.contains_key("/out/os.img"));
        assert!(!events.iter().any(|e| matches!(e, BuildEvent::Done { .. })));
    }

    #[test]
    fn refuses_a_grub_config_without_hitch_settings() {
        let mut h = host();
        h.file(
            "/w/root/boot/grub/grub.cfg",
            "linux /boot/vmlinuz root=UUID=x ro",
        );
        let err = run(&mut h).0.unwrap_err().to_string();
        assert!(err.contains("would not boot"), "{err}");
        mounts_balanced(&h);
    }

    #[test]
    fn installs_a_kernel_from_the_pool_when_the_squashfs_has_none() {
        let mut h = host();
        h.dir("/w/root/boot", &["grub"]);
        h.answer(
            "chroot /w/root apt-cache",
            "linux-generic\nlinux-generic-hwe-24.04\n",
        );
        h.dir("/w/root/lib/modules", &[]);
        let err = run(&mut h).0.unwrap_err().to_string();
        // The fake's /boot never gains a kernel, so the build stops after the install.
        assert!(err.contains("none could be installed"), "{err}");
        assert!(h.ran.contains(
            &"chroot /w/root apt-cache -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 pkgnames linux-".into()
        ));
        assert!(h.ran.iter().any(|l| l.contains("apt-get")
            && l.ends_with("install -y --no-install-recommends grub-efi-amd64-signed shim-signed linux-generic-hwe-24.04")));
        mounts_balanced(&h);
    }

    #[test]
    fn a_kernel_installed_without_its_file_comes_from_the_iso() {
        // Kubuntu 24.04, Ubuntu 22.04: linux-image is installed, /boot is empty, the kernel
        // is casper/vmlinuz on the ISO.
        let mut h = host();
        h.dir("/w/root/boot", &["grub"]);
        h.answer(
            "chroot /w/root apt-cache",
            "linux-generic\nlinux-generic-hwe-24.04\n",
        );
        h.dir("/w/root/lib/modules", &["6.8.0-41-generic"]);
        h.file("/w/iso/casper/vmlinuz", "");
        run(&mut h).0.unwrap();
        assert!(
            h.ran
                .contains(&"cp /w/iso/casper/vmlinuz /w/root/boot/vmlinuz-6.8.0-41-generic".into())
        );
        assert!(
            h.ran
                .contains(&"chroot /w/root update-initramfs -c -k 6.8.0-41-generic".into())
        );
    }

    #[test]
    fn kernel_args_go_into_grub_and_bad_ones_are_refused() {
        let mut h = host();
        let mut r = req();
        r.kernel_args = vec!["console=ttyS0,115200".into()];
        build(&r, &mut h, &mut |_| {}).unwrap();
        assert!(h.files["/w/root/etc/default/grub.d/hitch.cfg"].contains("console=ttyS0,115200"));

        let mut h = host();
        r.kernel_args = vec!["quiet\"; reboot; \"".into()];
        let err = build(&r, &mut h, &mut |_| {}).unwrap_err().to_string();
        assert!(err.contains("kernel argument"), "{err}");
        assert!(
            h.ran.is_empty(),
            "nothing runs before the arguments are checked"
        );
    }

    #[test]
    fn offline_builds_leave_no_language_download_for_first_start() {
        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash\nii  casper\nii  shim-signed\nii  grub-efi-amd64-signed\n\
             ii  language-pack-en\n",
        );
        h.answer(
            "chroot /w/root apt-cache -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list \
             -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 pkgnames",
            "bash\n",
        );
        h.fail_on = Some("chroot /w/root apt-get update".into());
        let lists = "/w/root/var/lib/apt/lists";
        h.file(
            &format!("{lists}/archive.ubuntu.com_ubuntu_dists_resolute_main_binary-amd64_Packages"),
            "",
        );
        h.file(
            &format!("{lists}/archive.ubuntu.com_ubuntu_dists_resolute_InRelease"),
            "",
        );
        h.file(&format!("{lists}/lock"), "");
        h.dirs.insert(
            lists.into(),
            vec![
                "archive.ubuntu.com_ubuntu_dists_resolute_InRelease".into(),
                "archive.ubuntu.com_ubuntu_dists_resolute_main_binary-amd64_Packages".into(),
                "lock".into(),
                "partial".into(),
            ],
        );
        let mut r = req();
        r.lang = "de_DE".into();
        let mut events = Vec::new();
        build(&r, &mut h, &mut |e| events.push(e)).unwrap();
        assert!(
            !h.files
                .keys()
                .any(|k| k.starts_with(lists) && k.contains("archive.ubuntu.com"))
        );
        assert!(h.files.contains_key(&format!("{lists}/lock")));
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Log { line }
            if line.starts_with("removed 2 out-of-date package lists"))));
    }

    #[test]
    fn a_german_build_gets_its_locale_keyboard_and_language_packs() {
        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash\nii  casper\nii  shim-signed\nii  grub-efi-amd64-signed\n\
             ii  language-pack-en\nii  language-pack-gnome-en\nii  libreoffice-core\n",
        );
        h.file("/w/root/usr/sbin/locale-gen", "");
        h.links.insert(
            "/w/root/etc/resolv.conf".into(),
            "../run/systemd/resolve/stub-resolv.conf".into(),
        );
        h.file("/etc/resolv.conf", "nameserver 127.0.0.53\n");
        // The distro's archive, after the online update.
        h.answer(
            "chroot /w/root apt-cache pkgnames",
            "language-pack-gnome-de-base\nbash\n",
        );
        let apt = "chroot /w/root apt-cache -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list \
                   -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 pkgnames";
        h.answer(
            apt,
            "language-pack-de\nlanguage-pack-de-base\nlanguage-pack-gnome-de\nbash\n",
        );
        let mut r = req();
        r.lang = "de_DE".into();
        r.keyboard = Some("de".into());
        let mut events = Vec::new();
        build(&r, &mut h, &mut |e| events.push(e)).unwrap();

        let install = h
            .ran
            .iter()
            .find(|l| l.contains("install -y --no-install-recommends language-pack-de"))
            .expect("language packs installed");
        assert!(install.ends_with(
            "install -y --no-install-recommends language-pack-de language-pack-de-base \
             language-pack-gnome-de"
        ));
        let logs: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                BuildEvent::Log { line } => Some(line.clone()),
                _ => None,
            })
            .collect();
        assert!(
            logs.iter()
                .any(|l| l.starts_with("not on this ISO: language-pack-gnome-de-base")),
            "{logs:#?}"
        );
        // What the ISO lacks comes from the distro's servers, with name lookups working
        // in the chroot; the files made for that are gone again.
        let online = h
            .position("chroot /w/root apt-get install -y --no-install-recommends language-pack-gnome-de-base")
            .expect("missing packs fetched online");
        assert!(h.position("chroot /w/root apt-get update").unwrap() < online);
        let stub = "/w/root/etc/../run/systemd/resolve/stub-resolv.conf";
        assert!(
            h.written
                .iter()
                .any(|(p, t)| p == stub && t.contains("127.0.0.53"))
        );
        assert!(!h.files.contains_key(stub));
        assert!(
            logs.iter().any(|l| l == "language support installed"),
            "{logs:#?}"
        );
        let generated = h.position("chroot /w/root locale-gen de_DE.UTF-8").unwrap();
        assert!(
            h.position("chroot /w/root update-locale LANG=de_DE.UTF-8")
                .unwrap()
                > generated
        );
        let kb = h
            .written
            .iter()
            .find(|(p, _)| p == "/w/root/etc/default/keyboard")
            .expect("keyboard written");
        assert!(kb.1.contains("XKBLAYOUT=\"de\""));
        let x11 = h
            .written
            .iter()
            .find(|(p, _)| p == "/w/root/etc/X11/xorg.conf.d/00-keyboard.conf")
            .expect("X11 keyboard written");
        assert!(x11.1.contains("\"XkbLayout\" \"de\""));
        mounts_balanced(&h);
    }

    #[test]
    fn first_start_setup_is_configured_and_its_language_support_preinstalled() {
        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash\nii  casper\nii  shim-signed\nii  grub-efi-amd64-signed\n",
        );
        h.file("/w/root/usr/libexec/gnome-initial-setup", "");
        h.file("/w/root/usr/bin/check-language-support", "");
        h.answer(
            "chroot /w/root check-language-support -l en",
            "hunspell-en-gb mythes-en-us\n",
        );
        h.answer(
            "chroot /w/root apt-cache -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list \
             -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 pkgnames",
            "hunspell-en-gb\nbash\n",
        );
        let mut events = Vec::new();
        build(&req(), &mut h, &mut |e| events.push(e)).unwrap();

        let vendor = h
            .written
            .iter()
            .find(|(p, _)| p == "/w/root/etc/gnome-initial-setup/vendor.conf")
            .expect("vendor.conf written");
        assert!(vendor.1.contains("skip=language\n"));
        assert!(
            vendor
                .1
                .contains("existing_user_only=ubuntu_pro;privacy;ubuntu-insights\n")
        );
        assert!(
            h.ran
                .iter()
                .any(|l| l.ends_with("install -y --no-install-recommends hunspell-en-gb"))
        );
        assert!(events.iter().any(|e| matches!(e,
            BuildEvent::Log { line } if line.starts_with("not on this ISO: mythes-en-us"))));
        mounts_balanced(&h);
    }

    #[test]
    fn unknown_languages_and_odd_keyboards_are_refused() {
        let mut r = req();
        r.lang = "klingon".into();
        assert!(build(&r, &mut host(), &mut |_| {}).is_err());
        let mut r = req();
        r.keyboard = Some("de\"; rm".into());
        assert!(build(&r, &mut host(), &mut |_| {}).is_err());
    }

    #[test]
    fn purge_falls_back_to_one_package_at_a_time() {
        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash\nii  casper\nii  ubiquity\nii  shim-signed\nii  grub-efi-amd64-signed\n",
        );
        h.file(
            "/w/iso/casper/filesystem.manifest-remove",
            "ubiquity\nshim-signed\n",
        );
        h.fail_on = Some("chroot /w/root apt-get -y purge casper ubiquity".into());
        let (r, events) = run(&mut h);
        r.unwrap();
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge casper".into())
        );
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge ubiquity".into())
        );
        assert!(
            !h.ran
                .iter()
                .any(|l| l.contains("purge") && l.contains("shim-signed"))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BuildEvent::Log { line } if line.contains("smaller groups")))
        );
    }

    #[test]
    fn a_remove_entry_that_takes_more_along_is_kept() {
        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  casper\nii  live-boot\nii  ubiquity\nii  zorin-appearance\n",
        );
        // apt would take part of the desktop along with one of the entries.
        let plan = "Purg casper [1]\nPurg live-boot [1]\nPurg zorin-appearance:amd64 [1]\n";
        h.answer(
            "chroot /w/root apt-get --simulate purge casper live-boot ubiquity",
            plan,
        );
        h.answer(
            "chroot /w/root apt-get --simulate purge live-boot",
            "Purg live-boot [1]\nRemv zorin-appearance [1]\n",
        );
        h.answer(
            "chroot /w/root apt-get --simulate purge casper live-boot",
            plan,
        );
        let (r, events) = run(&mut h);
        r.unwrap();
        let purges: Vec<&String> = h.ran.iter().filter(|l| l.contains(" purge ")).collect();
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge casper".into()),
            "{purges:#?}"
        );
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge ubiquity".into())
        );
        assert!(
            !h.ran
                .iter()
                .any(|l| l.contains("-y purge") && l.contains("live-boot"))
        );
        assert!(events.iter().any(|e| matches!(e,
            BuildEvent::Log { line }
                if line == "keeping live-boot: it would also remove zorin-appearance"
        )));
    }

    #[test]
    fn a_clean_purge_is_one_simulation_and_one_run() {
        let mut h = host();
        run(&mut h).0.unwrap();
        let purges: Vec<&String> = h.ran.iter().filter(|l| l.contains(" purge ")).collect();
        assert_eq!(purges.len(), 2, "{purges:?}");
        assert!(purges[0].starts_with("chroot /w/root apt-get --simulate purge "));
        assert!(purges[1].starts_with("chroot /w/root apt-get -y purge "));
    }

    #[test]
    fn essential_and_required_packages_are_never_purged() {
        let mut h = host();
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  casper no optional\nii  gawk no required\nii  ubiquity yes optional\n",
        );
        h.file(
            "/w/iso/casper/filesystem.manifest-remove",
            "gawk\nubiquity\n",
        );
        run(&mut h).0.unwrap();
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge casper".into())
        );
    }

    #[test]
    fn a_device_output_gets_a_size_limited_loop() {
        let mut h = host();
        let size = togo::image_size_bytes(9663676416).to_string();
        // Ahead of host()'s catch-all `losetup --find` answer.
        h.outputs.insert(
            0,
            (
                format!("losetup --find --show --sizelimit {size} /out/os.img"),
                "/dev/loop6\n".into(),
            ),
        );
        let mut r = req();
        r.out_device = true;
        let mut events = Vec::new();
        build(&r, &mut h, &mut |e| events.push(e)).unwrap();
        let sg = h.position("sgdisk").expect("partitioned");
        assert!(h.ran[sg].ends_with(" /dev/loop6"), "{}", h.ran[sg]);
        assert!(h.position("losetup -d /dev/loop6").unwrap() > sg);
        assert!(
            h.ran.iter().any(|l| l
                == &format!("losetup --find --show --partscan --sizelimit {size} /out/os.img"))
        );
        assert!(!h.ran.iter().any(|l| l.starts_with("truncate")));
        mounts_balanced(&h);
    }

    #[test]
    fn without_a_signed_shim_plain_grub_is_used() {
        let mut h = host();
        h.fail_on = Some(
            "chroot /w/root apt-get -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 install -y --no-install-recommends grub-efi-amd64-signed".into(),
        );
        h.answer(
            "chroot /w/root apt-cache -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 pkgnames grub-efi-amd64",
            "grub-efi-amd64\ngrub-efi-amd64-bin\n",
        );
        let (r, events) = run(&mut h);
        r.unwrap();
        assert!(
            h.ran
                .iter()
                .any(|l| l.ends_with("install -y --no-install-recommends grub-efi-amd64-bin"))
        );
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("grub-install") && l.contains("--no-uefi-secure-boot"))
        );
        assert!(
            !h.ran
                .iter()
                .any(|l| l.contains("grub-install") && l.contains(" --uefi-secure-boot"))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BuildEvent::Log { line } if line.contains("Secure Boot off")))
        );
    }

    /// The first bytes of a PE32+ EFI kernel, with or without a certificate table.
    fn pe_kernel(signed: bool) -> String {
        let mut b = vec![0u8; 512];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c] = 0x40;
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        let opt = 0x40 + 24;
        b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        b[opt + 108] = 16; // data directories
        if signed {
            b[opt + 112 + 4 * 8 + 4] = 0x10; // certificate table size
        }
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn pe_signatures_are_read_from_the_header() {
        assert_eq!(pe_signed(pe_kernel(true).as_bytes()), Some(true));
        assert_eq!(pe_signed(pe_kernel(false).as_bytes()), Some(false));
        assert_eq!(pe_signed(b"\x7fELF"), None);
        assert_eq!(pe_signed(b"MZ"), None);
    }

    #[test]
    fn an_unsigned_kernel_means_plain_grub_and_secure_boot_off() {
        // Pop!_OS 26.04: Ubuntu's signed shim and GRUB, but System76's unsigned kernels.
        let mut h = host();
        h.files.insert(
            "/w/root/boot/vmlinuz-6.8.0-41-generic".into(),
            pe_kernel(false),
        );
        let (r, events) = run(&mut h);
        r.unwrap();
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("grub-install") && l.contains("--no-uefi-secure-boot"))
        );
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Log { line }
            if line.contains("kernel 6.8.0-41-generic is not signed"))));
        // A signed kernel keeps Secure Boot.
        let mut h = host();
        h.files.insert(
            "/w/root/boot/vmlinuz-6.8.0-41-generic".into(),
            pe_kernel(true),
        );
        run(&mut h).0.unwrap();
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("grub-install") && l.contains(" --uefi-secure-boot"))
        );
    }

    #[test]
    fn grub_older_than_2_12_keeps_one_filesystem_uuid() {
        let mut h = host();
        h.outputs[0].1 = "2.06-2ubuntu14.4".into();
        let (r, events) = run(&mut h);
        r.unwrap();
        assert!(h.position("tune2fs").is_none());
        assert!(events.iter().any(|e| matches!(e,
            BuildEvent::Log { line } if line.contains("GRUB 2.06-2ubuntu14.4 cannot read")
        )));
    }

    #[test]
    fn grub_cfg_does_not_look_for_the_images_filesystem_uuid() {
        let mut h = host();
        h.file(
            "/w/root/boot/grub/grub.cfg",
            "set root='hd0,gpt2'\nsearch --no-floppy --fs-uuid --set=root abc\n\
             linux /boot/vmlinuz root=UUID=abc ro ${hitch_root}\n",
        );
        let (r, _) = run(&mut h);
        r.unwrap();
        let cfg = h.files.get("/w/root/boot/grub/grub.cfg").unwrap();
        assert_eq!(cfg, "linux /boot/vmlinuz root=UUID=abc ro ${hitch_root}\n");
    }

    #[test]
    fn an_unsigned_iso_pool_is_used_as_is() {
        // Linux Mint: dists/<suite>/ has neither Release.gpg nor InRelease.
        let mut h = host();
        h.files.remove("/w/iso/dists/noble/Release.gpg");
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer("chroot /w/root dpkg-query", "ii  bash\nii  casper\n");
        let (r, events) = run(&mut h);
        r.unwrap();
        let list = h
            .written
            .iter()
            .find(|(p, _)| p == "/w/root/etc/apt/hitch-iso.list")
            .expect("ISO source written");
        assert!(list.1.starts_with("deb [check-date=no trusted=yes] file:"));
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Log { line }
            if line.contains("package pool is not signed"))));
    }

    #[test]
    fn root_filesystem_gets_inodes_for_every_file() {
        let mut h = host();
        run(&mut h).0.unwrap();
        let size = togo::image_size_bytes(9663676416);
        let n = togo::root_inodes(412345, size - (togo::ESP_SIZE_MIB + 2) * (1 << 20));
        assert!(h.ran.contains(&format!(
            "mkfs.ext4 -q -F -L hitch-root -N {n} /dev/loop7p2"
        )));
    }

    #[test]
    fn busy_api_mounts_are_retried_then_detached_lazily() {
        let mut h = host();
        h.fail_on = Some("umount /w/root/sys".into());
        let (r, events) = run(&mut h);
        r.unwrap();
        let tries = h.ran.iter().filter(|l| *l == "umount /w/root/sys").count();
        assert_eq!(tries, UNDO_TRIES);
        assert!(h.ran.contains(&"umount --lazy /w/root/sys".into()));
        assert!(events.iter().any(
            |e| matches!(e, BuildEvent::Log { line } if line.contains("detaching it lazily"))
        ));
    }

    #[test]
    fn image_partitions_are_never_detached_lazily() {
        let mut h = host();
        h.fail_on = Some("umount /w/root/boot/efi".into());
        assert!(run(&mut h).0.is_err());
        assert!(!h.ran.iter().any(|l| l.contains("--lazy /w/root/boot/efi")));
    }

    #[test]
    fn stops_processes_left_in_the_chroot() {
        let mut h = host();
        h.dir("/proc", &["1", "4242", "self"]);
        h.links.insert("/proc/1/root".into(), "/".into());
        h.links.insert("/proc/4242/root".into(), "/w/root".into());
        h.file("/proc/4242/comm", "gpg-agent\n");
        let (r, events) = run(&mut h);
        r.unwrap();
        let kill = h
            .position("kill -KILL 4242")
            .expect("chroot process stopped");
        assert!(kill < h.position("umount /w/root/run").unwrap());
        assert!(!h.ran.contains(&"kill -KILL 1".into()));
        assert!(events.iter().any(
            |e| matches!(e, BuildEvent::Log { line } if line.contains("stopping gpg-agent (pid 4242)"))
        ));
    }

    #[test]
    fn refuses_non_amd64_and_non_casper_isos() {
        let mut h = host();
        h.file(
            "/w/iso/.disk/info",
            "Ubuntu 24.04 LTS \"Noble Numbat\" - Release arm64 (20240423)",
        );
        assert!(run(&mut h).0.unwrap_err().to_string().contains("arm64"));
        mounts_balanced(&h);

        let mut h = host();
        h.dir("/w/iso", &[".disk", "EFI", "live"]);
        assert!(
            run(&mut h)
                .0
                .unwrap_err()
                .to_string()
                .contains("no casper folder")
        );
        mounts_balanced(&h);
    }

    fn rootless_host() -> FakeHost {
        let mut h = host();
        h.iso_layers = vec![
            crate::iso::Layer {
                path: "casper/minimal.squashfs".into(),
                offset: Some(4096),
                size: 1000,
            },
            crate::iso::Layer {
                path: "casper/minimal.en.squashfs".into(),
                offset: Some(8192),
                size: 500,
            },
        ];
        h.file(
            "/proc/sys/kernel/random/uuid",
            "0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f\n",
        );
        h.answer(
            "unsquashfs -lln -o 8192",
            "crw-r--r-- 0/0 0, 0 2024-04-24 12:00 squashfs-root/etc/old\n\
             crw-rw-rw- 0/0 1, 3 2024-04-24 12:00 squashfs-root/dev/null\n",
        );
        h.answer(
            "sgdisk -i 1",
            "First sector: 2048 (at 1024.0 KiB)\nLast sector: 1050623 (at 513.0 MiB)\n",
        );
        h.answer(
            "sgdisk -i 2",
            "First sector: 1050624 (at 513.0 MiB)\nLast sector: 20971486 (at 10.0 GiB)\n",
        );
        h
    }

    #[test]
    fn builds_rootless_without_loop_devices_or_image_mounts() {
        let mut h = rootless_host();
        let mut r = req();
        r.rootless = true;
        let mut events = Vec::new();
        let built = build(&r, &mut h, &mut |e| events.push(e)).unwrap();
        assert_eq!(built.system, "Ubuntu 24.04.1 LTS");
        assert_eq!(built.size_bytes, togo::image_size_bytes(9663676416));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, BuildEvent::Step { .. }))
                .count(),
            rootless::STEPS.len()
        );
        // Never uses loop devices, squashfs/overlay/ext4 mounts, or grub-install directly.
        assert!(!h.ran.iter().any(|l| l.starts_with("losetup ")));
        assert!(!h.ran.iter().any(|l| l.contains("-t squashfs")));
        assert!(!h.ran.iter().any(|l| l.contains("-t overlay")));
        assert!(
            !h.ran
                .iter()
                .any(|l| l.starts_with("chroot /w/root grub-install"))
        );
        assert!(
            h.ran
                .contains(&"extract_iso /isos/ubuntu.iso /w/iso".into())
        );
        // Whiteouts removed before unpacking the upper layer, and special files excluded.
        let rm_whiteout = h
            .position("rm -rf --one-file-system /w/root/etc/old")
            .unwrap();
        let unpack_upper = h
            .position("unsquashfs -no-progress -f -d /w/root -o 8192")
            .unwrap();
        assert!(rm_whiteout < unpack_upper);
        assert!(h.ran[unpack_upper].contains("-exclude-file /w/excludes-1"));
        assert!(!h.files.contains_key("/w/excludes-1"));
        // Diverted tools put in place before apt/update-grub and restored before packing.
        let add_divert = h
            .position("chroot /w/root dpkg-divert --local --rename --add /usr/sbin/grub-probe")
            .unwrap();
        let update_grub = h.position("chroot /w/root update-grub").unwrap();
        let rm_divert = h
            .position("chroot /w/root dpkg-divert --local --rename --remove /usr/sbin/grub-probe")
            .unwrap();
        let mkfs = h.position("mkfs.ext4 -q -F -L hitch-root").unwrap();
        assert!(add_divert < update_grub);
        assert!(update_grub < rm_divert);
        assert!(rm_divert < mkfs);
        assert!(h.ran[mkfs].contains("-U 0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f"));
        assert!(h.ran[mkfs].contains("-O metadata_csum_seed"));
        assert!(h.ran[mkfs].contains("-E offset=537919488 -d /w/root /out/os.img 9960428K"));
        assert!(
            h.ran
                .contains(&"write_fat /out/os.img 1048576 536870912 HITCH-ESP /w/esp".into())
        );
        assert_eq!(
            h.ran.last().unwrap(),
            "rm -rf --one-file-system /w/root /w/esp /w/iso"
        );
        mounts_balanced(&h);
    }

    #[test]
    fn rootless_failure_cleans_up_inside_the_namespace() {
        let mut h = rootless_host();
        h.fail_on = Some("chroot /w/root update-grub".into());
        let mut r = req();
        r.rootless = true;
        assert!(build(&r, &mut h, &mut |_| {}).is_err());
        mounts_balanced(&h);
        assert_eq!(
            h.ran.last().unwrap(),
            "rm -rf --one-file-system /w/root /w/esp /w/iso"
        );
    }
}
