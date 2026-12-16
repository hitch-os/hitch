//! Build a portable Fedora Atomic (Silverblue, Kinoite, Sway Atomic, Budgie Atomic, COSMIC Atomic)
//! or Bazzite disk image from its official OCI `bootc` container image.
//!
//! Uses `podman` (or `docker`) to run `bootc install to-disk --via-loopback --generic-image`
//! inside the target image itself, then labels the GPT partitions (`hitch-esp`, `hitch-root`),
//! configures locale/keyboard, and installs Hitch's first-boot services into the writable OSTree
//! `/etc` and `/var/usrlocal/libexec/hitch` paths so they survive future `bootc upgrade` updates.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use hitch_core::protocol::BuildEvent;

use crate::host::{Cmd, Host};
use crate::togo;

const FIRSTBOOT_SH: &str = include_str!("../../../assets/firstboot/hitch-firstboot.sh");
const FIRSTBOOT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-firstboot.service");
const ACCOUNT_SH: &str = include_str!("../../../assets/firstboot/hitch-account.sh");
const ACCOUNT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-account.service");

pub const STEPS: &[&str] = &[
    "Pulling bootc container image",
    "Creating the disk image",
    "Installing bootc image to disk",
    "Labeling partitions for Hitch",
    "Setting up for any PC",
    "Finishing the disk image",
];

#[derive(Debug, Clone)]
pub struct AtomicBuild {
    /// Explicit OCI image reference (e.g. `quay.io/fedora/fedora-silverblue:44`).
    /// When omitted, resolved from `source`.
    pub image: Option<String>,
    /// Catalog entry id (e.g. `bazzite`, `fedora-silverblue@44`).
    pub source: Option<String>,
    pub out: PathBuf,
    pub work: PathBuf,
    pub lang: String,
    pub keyboard: Option<String>,
    pub kernel_args: Vec<String>,
    pub out_device: bool,
}

#[derive(Debug, Clone)]
pub struct Built {
    pub image: PathBuf,
    pub size_bytes: u64,
    pub system: String,
}

/// Resolve a catalog source id (with optional `@version`) to its official OCI image reference,
/// display title, and target sparse disk size in bytes.
pub fn resolve_image(source: Option<&str>, explicit: Option<&str>) -> (String, String, u64) {
    const GIB: u64 = 1 << 30;
    if let Some(img) = explicit.filter(|s| !s.is_empty()) {
        let is_bazzite = img.contains("bazzite");
        let size = if is_bazzite { 24 * GIB } else { 14 * GIB };
        let title = if is_bazzite {
            "Bazzite".to_string()
        } else {
            "Fedora Atomic".to_string()
        };
        return (img.to_string(), title, size);
    }
    let raw = source.unwrap_or("fedora-silverblue");
    let (id, ver) = match raw.split_once('@') {
        Some((i, v)) if !v.is_empty() => (i, v),
        _ => (raw, "44"),
    };
    match id {
        "fedora-silverblue" => (
            format!("quay.io/fedora/fedora-silverblue:{ver}"),
            format!("Fedora {ver} Silverblue"),
            14 * GIB,
        ),
        "fedora-kinoite" => (
            format!("quay.io/fedora/fedora-kinoite:{ver}"),
            format!("Fedora {ver} Kinoite"),
            14 * GIB,
        ),
        "fedora-sway-atomic" => (
            format!("quay.io/fedora/fedora-sway-atomic:{ver}"),
            format!("Fedora {ver} Sway Atomic"),
            14 * GIB,
        ),
        "fedora-budgie-atomic" => (
            format!("quay.io/fedora/fedora-budgie-atomic:{ver}"),
            format!("Fedora {ver} Budgie Atomic"),
            14 * GIB,
        ),
        "fedora-cosmic-atomic" => (
            format!("quay.io/fedora-ostree-desktops/cosmic-atomic:{ver}"),
            format!("Fedora {ver} COSMIC Atomic"),
            14 * GIB,
        ),
        "bazzite" | "bazzite-kde" => (
            "ghcr.io/ublue-os/bazzite:stable".to_string(),
            "Bazzite (KDE Plasma)".to_string(),
            24 * GIB,
        ),
        "bazzite-gnome" => (
            "ghcr.io/ublue-os/bazzite-gnome:stable".to_string(),
            "Bazzite (GNOME)".to_string(),
            24 * GIB,
        ),
        "bazzite-nvidia" => (
            "ghcr.io/ublue-os/bazzite-nvidia:stable".to_string(),
            "Bazzite (NVIDIA KDE)".to_string(),
            24 * GIB,
        ),
        "bazzite-gnome-nvidia" => (
            "ghcr.io/ublue-os/bazzite-gnome-nvidia:stable".to_string(),
            "Bazzite (NVIDIA GNOME)".to_string(),
            24 * GIB,
        ),
        "bazzite-deck" => (
            "ghcr.io/ublue-os/bazzite-deck:stable".to_string(),
            "Bazzite (Deck / Handheld)".to_string(),
            24 * GIB,
        ),
        other => (
            format!("quay.io/fedora/{other}:{ver}"),
            other.to_string(),
            14 * GIB,
        ),
    }
}

pub fn build(
    req: &AtomicBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    for a in &req.kernel_args {
        if !togo::valid_kernel_arg(a) {
            bail!("invalid kernel argument: {a:?}");
        }
    }
    let mut cx = Ctx {
        host,
        emit,
        step: 0,
        undo: Undo::default(),
    };
    let result = build_inner(req, &mut cx);
    if result.is_err() {
        let _ = cx.undo.unwind_to(0, cx.host, cx.emit, false);
        if !req.out_device && !req.out.to_string_lossy().starts_with("/dev/") {
            let _ = cx.host.remove_file(&req.out);
        }
    }
    result
}

struct Ctx<'a> {
    host: &'a mut dyn Host,
    emit: &'a mut dyn FnMut(BuildEvent),
    step: usize,
    undo: Undo,
}

impl Ctx<'_> {
    fn next_step(&mut self) {
        self.step += 1;
        let label = STEPS
            .get(self.step - 1)
            .copied()
            .unwrap_or("Working")
            .to_string();
        (self.emit)(BuildEvent::Step {
            index: self.step as u32,
            total: STEPS.len() as u32,
            label,
        });
    }

    fn log(&mut self, line: impl Into<String>) {
        (self.emit)(BuildEvent::Log { line: line.into() });
    }

    fn run(&mut self, cmd: Cmd) -> Result<String> {
        (self.emit)(BuildEvent::Log {
            line: format!("$ {}", cmd.line()),
        });
        self.host.run(&cmd)
    }

    fn mount(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo.push(Cmd::new("umount").arg(s(target)));
        Ok(())
    }
}

#[derive(Default)]
struct Undo {
    actions: Vec<Cmd>,
}

impl Undo {
    fn push(&mut self, cmd: Cmd) {
        self.actions.push(cmd);
    }

    fn unwind_to(
        &mut self,
        mark: usize,
        host: &mut dyn Host,
        emit: &mut dyn FnMut(BuildEvent),
        strict: bool,
    ) -> Result<()> {
        let mut first_err = None;
        while self.actions.len() > mark {
            let cmd = self.actions.pop().unwrap();
            emit(BuildEvent::Log {
                line: format!("$ {}", cmd.line()),
            });
            if let Err(e) = host.run(&cmd)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        if strict && let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

fn build_inner(req: &AtomicBuild, cx: &mut Ctx) -> Result<Built> {
    let (oci_ref, title, size) = resolve_image(req.source.as_deref(), req.image.as_deref());
    let is_bazzite = oci_ref.contains("bazzite");

    // 1. Pulling bootc container image
    cx.next_step();
    let runtime = if cx
        .run(Cmd::new("sh").args(["-c", "command -v podman"]))
        .is_ok()
    {
        "podman"
    } else if cx
        .run(Cmd::new("sh").args(["-c", "command -v docker"]))
        .is_ok()
    {
        "docker"
    } else {
        bail!("podman (or docker) is required to build Fedora Atomic / Bazzite images");
    };
    cx.run(Cmd::new(runtime).args(["pull", &oci_ref]))?;

    // 2. Creating the disk image
    cx.next_step();
    let out_abs = req.out.clone();
    let is_block = req.out_device || out_abs.to_string_lossy().starts_with("/dev/");
    if !is_block {
        if let Some(parent) = out_abs.parent() {
            cx.host.create_dir_all(parent)?;
        }
        cx.run(Cmd::new("truncate").args(["-s", &size.to_string(), &s(&out_abs)]))?;
    }
    // A whole-disk output (the Windows builder VM's sparse output disk, far larger than the
    // system) is used through a loop device cut to the image's size, as the other builders do.
    let block_dev = if req.out_device {
        let l = cx
            .run(Cmd::new("losetup").args([
                "--find",
                "--show",
                "--partscan",
                "--sizelimit",
                &size.to_string(),
                &s(&out_abs),
            ]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &l]));
        l
    } else {
        s(&out_abs)
    };

    // 3. Installing bootc image to disk
    cx.next_step();
    if is_bazzite {
        cx.log("this system uses Universal Blue's signing key: PCs need Secure Boot off or key enrollment");
    }
    let mut run_args: Vec<String> = vec![
        "run".into(),
        "--rm".into(),
        "--privileged".into(),
        "--pid=host".into(),
        "--security-opt".into(),
        "label=disable".into(),
        "-v".into(),
        "/dev:/dev".into(),
    ];
    let target_arg = if is_block {
        block_dev.clone()
    } else {
        let out_dir = out_abs
            .parent()
            .ok_or_else(|| anyhow!("output path has no parent directory"))?;
        let out_name = out_abs
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("output path has no valid file name"))?;
        run_args.push("-v".into());
        run_args.push(format!("{}:/output", s(out_dir)));
        format!("/output/{out_name}")
    };
    run_args.extend([
        oci_ref.clone(),
        "bootc".into(),
        "install".into(),
        "to-disk".into(),
    ]);
    if !is_block {
        run_args.push("--via-loopback".into());
    }
    run_args.extend([
        "--generic-image".into(),
        "--filesystem".into(),
        "ext4".into(),
        "--wipe".into(),
    ]);
    for karg in &req.kernel_args {
        run_args.push(format!("--karg={karg}"));
    }
    run_args.push(target_arg);
    cx.run(Cmd::new(runtime).args(&run_args))?;

    // 4. Labeling partitions for Hitch
    cx.next_step();
    let scan_dev = if is_block {
        let dev = if req.out_device {
            // bootc wrote the table inside its container: attach again so the kernel reads it.
            let _ = cx.run(Cmd::new("losetup").args(["-d", &block_dev]));
            let l = togo::attach_with_partitions(&mut |c| cx.run(c), &s(&out_abs), size, 2)?;
            if l != block_dev {
                cx.undo.push(Cmd::new("losetup").args(["-d", &l]));
            }
            l
        } else {
            block_dev.clone()
        };
        let _ = cx.run(Cmd::new("partprobe").arg(&dev));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        dev
    } else {
        let loop_dev = cx
            .run(Cmd::new("losetup").args(["--find", "--show", "--partscan", &s(&out_abs)]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &loop_dev]));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        loop_dev
    };

    let lsblk_out =
        cx.run(Cmd::new("lsblk").args(["-lnpo", "NAME,FSTYPE,SIZE", "--bytes", &scan_dev]))?;
    let (esp_part, root_part) = pick_bootc_partitions(&lsblk_out)
        .ok_or_else(|| anyhow!("could not find ESP and ext4 root partitions:\n{lsblk_out}"))?;
    if let Some(n) = part_number(&esp_part) {
        cx.run(
            Cmd::new("sgdisk").args([&format!("--change-name={n}:{}", togo::ESP_LABEL), &scan_dev]),
        )?;
    }
    if let Some(n) = part_number(&root_part) {
        cx.run(Cmd::new("sgdisk").args([
            &format!("--change-name={n}:{}", togo::ROOT_LABEL),
            &scan_dev,
        ]))?;
    }
    cx.run(Cmd::new("e2label").args([&root_part, togo::ROOT_LABEL]))?;
    cx.run(Cmd::new("tune2fs").args(["-O", "metadata_csum_seed", &root_part]))?;
    let root_uuid = cx
        .run(Cmd::new("blkid").args(["-o", "value", "-s", "UUID", &root_part]))?
        .trim()
        .to_string();

    // 5. Setting up for any PC
    cx.next_step();
    let root_mnt = req.work.join("root");
    cx.mount(&[&root_part], &root_mnt)?;

    // Update ESP grub.cfg stubs so `hitch-helper personalize` rewrites the root UUID on every
    // drive, and remove bootc's hardcoded `/boot/grub2/bootuuid.cfg` on the root partition so
    // GRUB doesn't search for the pre-personalize build UUID.
    if !root_uuid.is_empty() {
        let esp_mnt = req.work.join("esp");
        cx.mount(&[&esp_part], &esp_mnt)?;
        let stub = format!(
            "search --no-floppy --fs-uuid --set=root {root_uuid}\n\
             set boot=$root\n\
             export boot\n\
             set prefix=($root)/boot/grub2\n\
             set hitch_root=\"root=UUID={root_uuid}\"\n\
             export hitch_root\n\
             configfile $prefix/grub.cfg\n"
        );
        for sub in ["EFI/BOOT", "EFI/fedora"] {
            let d = esp_mnt.join(sub);
            if cx.host.exists(&d) {
                cx.host.write_file(&d.join("grub.cfg"), &stub, 0o644)?;
            }
        }
        let _ = cx
            .host
            .remove_file(&root_mnt.join("boot/grub2/bootuuid.cfg"));
        let grub_cfg_path = root_mnt.join("boot/grub2/grub.cfg");
        if let Some(grub_cfg) = cx.host.read_to_string(&grub_cfg_path)? {
            // Strip any hardcoded `search` (by UUID or label `boot`) so GRUB keeps
            // `$root` and `$boot` as resolved by the drive's own ESP stub.
            let cleaned: Vec<String> = grub_cfg
                .lines()
                .map(|l| {
                    if l.trim_start().starts_with("search ") {
                        "true".to_string()
                    } else {
                        l.to_string()
                    }
                })
                .collect();
            cx.host
                .write_file(&grub_cfg_path, &(cleaned.join("\n") + "\n"), 0o644)?;
        }
        // Rewrite hardcoded build root UUID in BLS entries to `PARTLABEL=hitch-root` so
        // per-drive ext4 UUID personalization doesn't break booting.
        let _ = cx.run(Cmd::new("sh").args([
            "-c",
            "for f in \"$1\"/boot/loader/entries/*.conf; do \
               [ -f \"$f\" ] || continue; \
               sed -i \"s|root=UUID=$2|root=PARTLABEL=hitch-root|g\" \"$f\"; \
             done",
            "sh",
            &s(&root_mnt),
            &root_uuid,
        ]));
    }

    let deploy_rel = cx
        .run(Cmd::new("sh").args([
            "-c",
            "cd \"$1\" && ls -d ostree/deploy/*/deploy/*.0 | head -n1",
            "sh",
            &s(&root_mnt),
        ]))?
        .trim()
        .to_string();
    if deploy_rel.is_empty() {
        bail!("could not locate OSTree deployment under /ostree/deploy");
    }
    let (stateroot_rel, _) = deploy_rel
        .rsplit_once("/deploy/")
        .ok_or_else(|| anyhow!("unexpected OSTree deploy path: {deploy_rel}"))?;
    let deploy_dir = root_mnt.join(&deploy_rel);
    let var_dir = root_mnt.join(stateroot_rel).join("var");

    cx.host
        .write_file(&deploy_dir.join("etc/fstab"), &togo::fstab(), 0o644)?;
    cx.host
        .write_file(&deploy_dir.join("etc/hostname"), "hitch\n", 0o644)?;
    cx.host
        .write_file(&deploy_dir.join("etc/machine-id"), "", 0o444)?;

    configure_language(cx, &deploy_dir, &req.lang, req.keyboard.as_deref())?;
    install_firstboot(cx, &deploy_dir, &var_dir)?;

    // 6. Finishing the disk image
    cx.next_step();
    let keep_loop = cx
        .undo
        .actions
        .iter()
        .rposition(|c| c.program == "losetup")
        .map(|i| i + 1)
        .unwrap_or(0);
    cx.undo.unwind_to(keep_loop, cx.host, cx.emit, true)?;
    cx.run(Cmd::new("e2fsck").args(["-fn", &root_part]))?;
    cx.undo.unwind_to(0, cx.host, cx.emit, true)?;

    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system: title,
    })
}

fn configure_language(
    cx: &mut Ctx,
    deploy: &Path,
    lang: &str,
    keyboard: Option<&str>,
) -> Result<()> {
    let locale = if let Some(full) = hitch_core::lang::full_locale(lang) {
        format!("{full}.UTF-8")
    } else if lang.contains('_') {
        format!("{lang}.UTF-8")
    } else {
        "en_US.UTF-8".to_string()
    };
    cx.host.write_file(
        &deploy.join("etc/locale.conf"),
        &format!("LANG={locale}\n"),
        0o644,
    )?;
    if let Some(kb) = keyboard.filter(|k| !k.is_empty()) {
        cx.host.write_file(
            &deploy.join("etc/vconsole.conf"),
            &format!("KEYMAP={kb}\nXKBLAYOUT={kb}\n"),
            0o644,
        )?;
        cx.host
            .create_dir_all(&deploy.join("etc/X11/xorg.conf.d"))?;
        cx.host.write_file(
            &deploy.join("etc/X11/xorg.conf.d/00-keyboard.conf"),
            &hitch_core::lang::x11_keyboard_file(kb),
            0o644,
        )?;
    }
    Ok(())
}

fn install_firstboot(cx: &mut Ctx, deploy: &Path, var_dir: &Path) -> Result<()> {
    // On OSTree / bootc, `/usr` is read-only and `/usr/local` symlinks to `/var/usrlocal`.
    let libexec = var_dir.join("usrlocal/libexec/hitch");
    cx.host.create_dir_all(&libexec)?;
    cx.host.create_dir_all(&var_dir.join("lib/hitch"))?;
    cx.host
        .create_dir_all(&deploy.join("etc/systemd/system/sysinit.target.wants"))?;
    cx.host
        .create_dir_all(&deploy.join("etc/systemd/system/multi-user.target.wants"))?;

    let account_sh = ACCOUNT_SH.replace(
        "/usr/lib/hitch/hitch-setup",
        "/usr/local/libexec/hitch/hitch-setup",
    );
    let fb_unit = FIRSTBOOT_UNIT.replace("/usr/lib/hitch/", "/usr/local/libexec/hitch/");
    let acc_unit = ACCOUNT_UNIT.replace("/usr/lib/hitch/", "/usr/local/libexec/hitch/");

    cx.host
        .write_file(&libexec.join("hitch-firstboot"), FIRSTBOOT_SH, 0o755)?;
    cx.host
        .write_file(&libexec.join("hitch-account"), &account_sh, 0o755)?;
    if let Some(setup_bin) = togo::find_setup_binary() {
        let dst = libexec.join("hitch-setup");
        let _ = cx.run(
            Cmd::new("install")
                .args(["-m", "755"])
                .arg(&setup_bin)
                .arg(&dst),
        );
    }

    cx.host.write_file(
        &deploy.join("etc/systemd/system/hitch-firstboot.service"),
        &fb_unit,
        0o644,
    )?;
    cx.host.symlink(
        "/etc/systemd/system/hitch-firstboot.service",
        &deploy.join("etc/systemd/system/sysinit.target.wants/hitch-firstboot.service"),
    )?;
    cx.host.write_file(
        &deploy.join("etc/systemd/system/hitch-account.service"),
        &acc_unit,
        0o644,
    )?;
    cx.host.symlink(
        "/etc/systemd/system/hitch-account.service",
        &deploy.join("etc/systemd/system/multi-user.target.wants/hitch-account.service"),
    )?;

    // Label files for SELinux enforcing (Fedora Atomic & Bazzite).
    if cx.host.exists(&deploy.join("etc/selinux/config")) {
        cx.mount(&["--bind", &s(var_dir)], &deploy.join("var"))?;
        let _ = cx.run(
            Cmd::new("chroot")
                .arg(s(deploy))
                .args([
                    "setfiles",
                    "-F",
                    "/etc/selinux/targeted/contexts/files/file_contexts",
                    "/etc/hostname",
                    "/etc/locale.conf",
                    "/etc/vconsole.conf",
                    "/etc/systemd/system",
                    "/var/lib/hitch",
                    "/var/usrlocal/libexec/hitch",
                ])
                .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin"),
        );
        for bin in [
            "/var/usrlocal/libexec/hitch/hitch-firstboot",
            "/var/usrlocal/libexec/hitch/hitch-account",
            "/var/usrlocal/libexec/hitch/hitch-setup",
        ] {
            if cx
                .host
                .exists(&var_dir.join(bin.trim_start_matches("/var/")))
            {
                let _ = cx.run(
                    Cmd::new("chroot")
                        .arg(s(deploy))
                        .args(["chcon", "system_u:object_r:bin_t:s0", bin])
                        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin"),
                );
            }
        }
    }
    Ok(())
}

/// From `lsblk -lnpo NAME,FSTYPE,SIZE --bytes /dev/loopN`, pick the `vfat` ESP and the largest
/// `ext4` partition (the OSTree sysroot, ignoring any smaller `/boot` ext4 partition).
pub fn pick_bootc_partitions(lsblk: &str) -> Option<(String, String)> {
    let mut esp: Option<String> = None;
    let mut root: Option<(u64, String)> = None;
    for line in lsblk.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(fstype) = parts.next() else { continue };
        let Some(size_s) = parts.next() else { continue };
        let Ok(size) = size_s.parse::<u64>() else {
            continue;
        };
        if fstype == "vfat" && esp.is_none() {
            esp = Some(name.to_string());
        } else if fstype == "ext4" && root.as_ref().is_none_or(|(b, _)| size > *b) {
            root = Some((size, name.to_string()));
        }
    }
    Some((esp?, root?.1))
}

fn part_number(part_path: &str) -> Option<&str> {
    let idx = part_path.rfind(|c: char| !c.is_ascii_digit())?;
    let digits = &part_path[idx + 1..];
    (!digits.is_empty()).then_some(digits)
}

fn s(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;

    #[test]
    fn resolves_fedora_atomic_and_bazzite_refs() {
        let (img, title, _) = resolve_image(Some("fedora-silverblue@44"), None);
        assert_eq!(img, "quay.io/fedora/fedora-silverblue:44");
        assert_eq!(title, "Fedora 44 Silverblue");

        let (img, title, _) = resolve_image(Some("bazzite-gnome"), None);
        assert_eq!(img, "ghcr.io/ublue-os/bazzite-gnome:stable");
        assert_eq!(title, "Bazzite (GNOME)");
    }

    #[test]
    fn picks_esp_and_largest_ext4_root() {
        let lsblk = "\
/dev/loop3       15032385536
/dev/loop3p1     1048576
/dev/loop3p2 vfat 536870912
/dev/loop3p3 ext4 1073741824
/dev/loop3p4 ext4 13420724224
";
        let (esp, root) = pick_bootc_partitions(lsblk).unwrap();
        assert_eq!(esp, "/dev/loop3p2");
        assert_eq!(root, "/dev/loop3p4");
    }

    #[test]
    fn builds_atomic_end_to_end() {
        let mut h = FakeHost::default();
        h.outputs.push((
            "losetup --find --show --partscan /out/os.img".into(),
            "/dev/loop5\n".into(),
        ));
        h.outputs.push((
            "lsblk -lnpo NAME,FSTYPE,SIZE --bytes /dev/loop5".into(),
            "/dev/loop5p2 vfat 536870912\n/dev/loop5p3 ext4 1073741824\n/dev/loop5p4 ext4 13420724224\n"
                .into(),
        ));
        h.outputs.push((
            "sh -c 'cd".into(),
            "ostree/deploy/default/deploy/abc123.0\n".into(),
        ));
        let req = AtomicBuild {
            image: None,
            source: Some("fedora-silverblue@44".into()),
            out: PathBuf::from("/out/os.img"),
            work: PathBuf::from("/w"),
            lang: "de_DE".into(),
            keyboard: Some("de".into()),
            kernel_args: vec!["console=ttyS0,115200".into()],
            out_device: false,
        };
        let built = build(&req, &mut h, &mut |_| {}).unwrap();
        assert_eq!(built.system, "Fedora 44 Silverblue");
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("bootc install to-disk --via-loopback --generic-image"))
        );
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("sgdisk --change-name=2:hitch-esp /dev/loop5"))
        );
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("sgdisk --change-name=4:hitch-root /dev/loop5"))
        );
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("e2label /dev/loop5p4 hitch-root"))
        );
    }
}
