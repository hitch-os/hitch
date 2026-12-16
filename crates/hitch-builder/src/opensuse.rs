//! Build a portable openSUSE Tumbleweed disk image from an official Live ISO
//! (KDE Plasma, GNOME, Xfce).
//!
//! Layout of openSUSE Tumbleweed Live ISOs (inspected 2026-12-15):
//! - `LiveOS/squashfs.img`: SquashFS 4.0 (zstd) containing the rootfs directly.
//! - Pre-installed signed Secure Boot bootloader in `/usr/share/efi/x86_64/` (`shim.efi`,
//!   `grub.efi`, `MokManager.efi`) and signed kernels in `/boot/vmlinuz-*`.
//! - GRUB 2.16 (`grub2-mkconfig -o /boot/grub2/grub.cfg`) with `metadata_csum_seed` support.
//! - `dracut` initramfs at `/boot/initrd-<kver>`.
//! - Live user `linux` (UID 1000) and autologin config removed during the build.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use hitch_core::protocol::BuildEvent;

use crate::host::{Cmd, Host};
use crate::{rootless, togo};

const FIRSTBOOT_SH: &str = include_str!("../../../assets/firstboot/hitch-firstboot.sh");
const FIRSTBOOT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-firstboot.service");
const ACCOUNT_SH: &str = include_str!("../../../assets/firstboot/hitch-account.sh");
const ACCOUNT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-account.service");

pub const STEPS: &[&str] = &[
    "Reading the ISO",
    "Opening the system image",
    "Creating the disk image",
    "Copying the system",
    "Removing the live session",
    "Setting up for any PC",
    "Building the initramfs",
    "Installing the bootloader",
    "Adding the first-boot service",
    "Finishing the disk image",
];

const LIVE_ONLY_PACKAGES: &[&str] = &[
    "calamares",
    "calamares-branding-openSUSE",
    "yast2-live-installer",
    "live-add-yast-repos",
    "live-net-installer",
    "live-langset-data",
    "dracut-kiwi-live",
    "dracut-kiwi-lib",
    "kiwi-tools",
    "jeos-firstboot",
    "jeos-firstboot-snapshot",
];

#[derive(Debug, Clone)]
pub struct OpenSuseBuild {
    pub iso: PathBuf,
    pub out: PathBuf,
    pub work: PathBuf,
    pub lang: String,
    pub keyboard: Option<String>,
    pub kernel_args: Vec<String>,
    pub out_device: bool,
    pub rootless: bool,
}

#[derive(Debug, Clone)]
pub struct Built {
    pub image: PathBuf,
    pub size_bytes: u64,
    pub system: String,
}

pub fn build(
    req: &OpenSuseBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    if req.rootless && req.out_device {
        bail!("rootless builds write to an image file, not a block device");
    }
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
    let result = if req.rootless {
        build_rootless(req, &mut cx)
    } else {
        build_native(req, &mut cx)
    };
    if result.is_err() {
        let _ = cx.undo.unwind_to(0, cx.host, cx.emit, false);
        if !req.out_device {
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

    fn mount_api(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo.push_with_fallback(
            Cmd::new("umount").arg(s(target)),
            Cmd::new("umount").arg("--lazy").arg(s(target)),
        );
        Ok(())
    }
}

#[derive(Default)]
struct Undo {
    actions: Vec<(Cmd, Option<Cmd>)>,
}

impl Undo {
    fn push(&mut self, cmd: Cmd) {
        self.actions.push((cmd, None));
    }

    fn push_with_fallback(&mut self, cmd: Cmd, fallback: Cmd) {
        self.actions.push((cmd, Some(fallback)));
    }

    fn mark(&self) -> usize {
        self.actions.len()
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
            let (cmd, fallback) = self.actions.pop().unwrap();
            emit(BuildEvent::Log {
                line: format!("$ {}", cmd.line()),
            });
            if let Err(e) = host.run(&cmd) {
                if let Some(fb) = fallback {
                    emit(BuildEvent::Log {
                        line: format!("$ {}", fb.line()),
                    });
                    if let Err(e2) = host.run(&fb)
                        && first_err.is_none()
                    {
                        first_err = Some(e2);
                    }
                } else if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        if strict && let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

fn build_native(req: &OpenSuseBuild, cx: &mut Ctx) -> Result<Built> {
    let iso_mnt = req.work.join("iso");
    let sq_mnt = req.work.join("squashfs");
    let root = req.work.join("root");

    // 1. Reading the ISO (or openSUSE Leap OEM .raw.xz image)
    cx.next_step();
    if is_xz_image(&req.iso) {
        let oem_raw = req.work.join("oem.raw");
        cx.undo.push(Cmd::new("rm").args(["-f", &s(&oem_raw)]));
        cx.run(Cmd::new("sh").args([
            "-c",
            "xz -dc < \"$1\" > \"$2\"",
            "sh",
            &s(&req.iso),
            &s(&oem_raw),
        ]))?;

        // 2. Opening the system image
        cx.next_step();
        let src_loop = cx
            .run(Cmd::new("losetup").args([
                "--find",
                "--show",
                "--partscan",
                "--read-only",
                &s(&oem_raw),
            ]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &src_loop]));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        let lsblk_out =
            cx.run(Cmd::new("lsblk").args(["-lnpo", "NAME,FSTYPE,SIZE", "--bytes", &src_loop]))?;
        let (src_part, src_fstype) = pick_oem_root_partition(&lsblk_out).ok_or_else(|| {
            anyhow!("could not find Linux root partition in Leap OEM image:\n{lsblk_out}")
        })?;
        cx.mount(&["-o", "ro", &src_part], &sq_mnt)?;
        if src_fstype == "btrfs"
            && let Some(fstab) = cx.host.read_to_string(&sq_mnt.join("etc/fstab"))?
        {
            for (mp, subvol) in btrfs_subvols_from_fstab(&fstab) {
                let target = sq_mnt.join(mp.trim_start_matches('/'));
                let opt = format!("ro,subvol={subvol}");
                let _ = cx.mount(&["-t", "btrfs", "-o", &opt, &src_part], &target);
            }
        }
    } else {
        cx.mount(&["-o", "loop,ro", &s(&req.iso)], &iso_mnt)?;
        let live_img = iso_mnt.join("LiveOS/squashfs.img");
        if !cx.host.exists(&live_img) {
            bail!("ISO does not contain LiveOS/squashfs.img");
        }

        // 2. Opening the system image
        cx.next_step();
        cx.mount(&["-t", "squashfs", "-o", "loop,ro", &s(&live_img)], &sq_mnt)?;
    }
    let (used_bytes, file_count) = measure_tree(cx, &sq_mnt)?;
    let size = togo::image_size_bytes(used_bytes);
    let root_bytes = size.saturating_sub((togo::ESP_SIZE_MIB + 4) * (1 << 20));
    let inodes = togo::root_inodes(file_count, root_bytes);

    // 3. Creating the disk image
    cx.next_step();
    let loop_dev = if req.out_device {
        let out_s = s(&req.out);
        let size_s = size.to_string();
        let l = cx
            .run(Cmd::new("losetup").args([
                "--find",
                "--show",
                "--partscan",
                "--sizelimit",
                &size_s,
                &out_s,
            ]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &l]));
        cx.run(Cmd::new("sgdisk").args([
            "--clear",
            &format!("--new=1:1MiB:+{}MiB", togo::ESP_SIZE_MIB),
            "--typecode=1:ef00",
            &format!("--change-name=1:{}", togo::ESP_LABEL),
            "--new=2:0:0",
            "--typecode=2:8304",
            &format!("--change-name=2:{}", togo::ROOT_LABEL),
            &l,
        ]))?;
        // Add the new partitions: `-u` only updates known ones, and where the kernel didn't
        // re-read the table after sgdisk (the Windows builder VM) there are none yet.
        let _ = cx.run(Cmd::new("partx").args(["-a", &l]));
        let _ = cx.run(Cmd::new("partx").args(["-u", &l]));
        l
    } else {
        cx.run(Cmd::new("truncate").args(["-s", &size.to_string(), &s(&req.out)]))?;
        cx.run(Cmd::new("sgdisk").args([
            "--clear",
            &format!("--new=1:1MiB:+{}MiB", togo::ESP_SIZE_MIB),
            "--typecode=1:ef00",
            &format!("--change-name=1:{}", togo::ESP_LABEL),
            "--new=2:0:0",
            "--typecode=2:8304",
            &format!("--change-name=2:{}", togo::ROOT_LABEL),
            &s(&req.out),
        ]))?;
        let l = cx
            .run(Cmd::new("losetup").args(["--find", "--show", "--partscan", &s(&req.out)]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &l]));
        l
    };
    let _ = cx.run(Cmd::new("udevadm").arg("settle"));
    let esp_part = format!("{loop_dev}p1");
    let root_part = format!("{loop_dev}p2");
    let fs_uuid = new_uuid(cx)?;
    cx.run(Cmd::new("mkfs.vfat").args(["-F", "32", "-n", togo::ESP_FAT_LABEL, &esp_part]))?;
    cx.run(Cmd::new("mkfs.ext4").args([
        "-q",
        "-F",
        "-L",
        togo::ROOT_LABEL,
        "-N",
        &inodes.to_string(),
        "-U",
        &fs_uuid,
        &root_part,
    ]))?;

    // 4. Copying the system
    cx.next_step();
    cx.host.create_dir_all(&root)?;
    cx.mount(&[&root_part], &root)?;
    cx.run(
        Cmd::new("cp")
            .arg("-a")
            .arg(format!("{}/.", sq_mnt.display()))
            .arg(&root),
    )?;
    let system = read_pretty_name(cx.host, &root);

    let esp_mount = root.join("boot/efi");
    cx.host.create_dir_all(&esp_mount)?;
    cx.mount(&[&esp_part], &esp_mount)?;
    mount_api(cx, &root, false)?;

    // 5..9: Shared chroot configuration
    configure_system(req, cx, &root, &fs_uuid, false)?;

    // 10. Finishing the disk image
    cx.next_step();
    let keep_loop = cx
        .undo
        .actions
        .iter()
        .rposition(|(c, _)| c.program == "losetup" && c.args.iter().any(|a| a == &loop_dev))
        .map(|i| i + 1)
        .unwrap_or(0);
    cx.undo.unwind_to(keep_loop, cx.host, cx.emit, true)?;
    cx.run(Cmd::new("tune2fs").args(["-O", "metadata_csum_seed", &root_part]))?;
    cx.run(Cmd::new("e2fsck").args(["-fn", &root_part]))?;
    cx.undo.unwind_to(0, cx.host, cx.emit, true)?;

    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system,
    })
}

fn build_rootless(req: &OpenSuseBuild, cx: &mut Ctx) -> Result<Built> {
    if is_xz_image(&req.iso) {
        bail!("rootless build unavailable: openSUSE Leap OEM images require loop mounting");
    }
    let iso_dir = req.work.join("iso");
    let root = req.work.join("root");
    let esp_dir = req.work.join("esp");

    cx.undo.push(Cmd::new("rm").args([
        "-rf",
        "--one-file-system",
        &s(&root),
        &s(&esp_dir),
        &s(&iso_dir),
    ]));
    let cleanup_mark = cx.undo.mark();

    // 1. Reading the ISO
    cx.next_step();
    let layers = cx.host.extract_iso(&req.iso, &iso_dir)?;
    let (sq_path, sq_offset) = if let Some(sq_layer) = layers
        .iter()
        .find(|l| l.path.eq_ignore_ascii_case("LiveOS/squashfs.img"))
    {
        let offset = sq_layer
            .offset
            .ok_or_else(|| anyhow!("LiveOS/squashfs.img has multiple extents"))?;
        (req.iso.clone(), Some(offset))
    } else {
        let extracted = iso_dir.join("LiveOS/squashfs.img");
        if !cx.host.exists(&extracted) {
            bail!("ISO does not contain LiveOS/squashfs.img");
        }
        (extracted, None)
    };

    // 2. Opening the system image
    cx.next_step();
    cx.host.create_dir_all(&root)?;
    let mut list_cmd = Cmd::new("unsquashfs").arg("-lln");
    if let Some(off) = sq_offset {
        list_cmd = list_cmd.args(["-o", &off.to_string()]);
    }
    let listing = cx.run(list_cmd.arg(s(&sq_path)))?;
    let special = rootless::special_files(&listing);
    let excl_file = req.work.join("excludes");
    let mut cmd = Cmd::new("unsquashfs").args([
        "-no-progress",
        "-f",
        "-d",
        &s(&root),
        "-xattrs-exclude",
        r"^trusted\.",
    ]);
    if let Some(off) = sq_offset {
        cmd = cmd.args(["-o", &off.to_string()]);
    }
    if !special.is_empty() {
        let mut text = String::new();
        for sp in &special {
            text.push_str(&rootless::exclude_pattern(&sp.path));
            text.push('\n');
        }
        cx.host.write_file(&excl_file, &text, 0o644)?;
        cmd = cmd.args(["-exclude-file", &s(&excl_file)]);
    }
    let r = cx.run(cmd.arg(s(&sq_path)));
    if !special.is_empty() {
        let _ = cx.host.remove_file(&excl_file);
    }
    r?;

    // 3. Preparing build folder
    cx.next_step();
    cx.host.create_dir_all(&esp_dir)?;
    let esp_mount = root.join("boot/efi");
    cx.host.create_dir_all(&esp_mount)?;
    cx.mount(&["--bind", &s(&esp_dir)], &esp_mount)?;
    let fs_uuid = new_uuid(cx)?;

    // 4. Preparing chroot
    cx.next_step();
    mount_api(cx, &root, true)?;
    let system = read_pretty_name(cx.host, &root);

    // 5..9: Shared chroot configuration
    configure_system(req, cx, &root, &fs_uuid, true)?;

    // 10. Finishing the disk image
    cx.next_step();
    cx.undo.unwind_to(cleanup_mark, cx.host, cx.emit, true)?;
    let (used_bytes, file_count) = measure_tree(cx, &root)?;
    let size = togo::image_size_bytes(used_bytes);
    let root_bytes = size.saturating_sub((togo::ESP_SIZE_MIB + 4) * (1 << 20));
    let inodes = togo::root_inodes(file_count, root_bytes);

    let out_s = s(&req.out);
    cx.host.remove_file(&req.out)?;
    cx.run(Cmd::new("truncate").args(["-s", &size.to_string(), &out_s]))?;
    cx.run(Cmd::new("sgdisk").args([
        "--clear",
        &format!("--new=1:1MiB:+{}MiB", togo::ESP_SIZE_MIB),
        "--typecode=1:ef00",
        &format!("--change-name=1:{}", togo::ESP_LABEL),
        "--new=2:0:0",
        "--typecode=2:8304",
        &format!("--change-name=2:{}", togo::ROOT_LABEL),
        &out_s,
    ]))?;
    let esp_info = cx.run(Cmd::new("sgdisk").args(["-i", "1", &out_s]))?;
    let (esp_first, esp_last) = rootless::partition_sectors(&esp_info)
        .ok_or_else(|| anyhow!("could not read EFI partition from sgdisk: {esp_info:?}"))?;
    let root_info = cx.run(Cmd::new("sgdisk").args(["-i", "2", &out_s]))?;
    let (root_first, root_last) = rootless::partition_sectors(&root_info)
        .ok_or_else(|| anyhow!("could not read root partition from sgdisk: {root_info:?}"))?;

    cx.host.write_fat(
        &req.out,
        esp_first * 512,
        (esp_last - esp_first + 1) * 512,
        togo::ESP_FAT_LABEL,
        &esp_dir,
    )?;

    let root_off = root_first * 512;
    let root_kib = rootless::ext4_size_kib(root_first, root_last);
    cx.run(Cmd::new("mkfs.ext4").args([
        "-q",
        "-F",
        "-L",
        togo::ROOT_LABEL,
        "-N",
        &inodes.to_string(),
        "-U",
        &fs_uuid,
        "-O",
        "metadata_csum_seed",
        "-E",
        &format!("offset={root_off}"),
        "-d",
        &s(&root),
        &out_s,
        &format!("{root_kib}K"),
    ]))?;

    cx.undo.unwind_to(0, cx.host, cx.emit, false)?;
    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system,
    })
}

fn configure_system(
    req: &OpenSuseBuild,
    cx: &mut Ctx,
    root: &Path,
    fs_uuid: &str,
    rootless_mode: bool,
) -> Result<()> {
    // 5. Removing the live session
    cx.next_step();
    remove_live_session(cx, root)?;

    // 6. Setting up for any PC
    cx.next_step();
    cx.host
        .write_file(&root.join("etc/fstab"), &togo::fstab(), 0o644)?;
    cx.host
        .write_file(&root.join("etc/hostname"), "hitch\n", 0o644)?;
    cx.host.create_dir_all(&root.join("etc/grub.d"))?;
    cx.host.write_file(
        &root.join("etc/grub.d/01_hitch"),
        togo::grub_d_script(),
        0o755,
    )?;

    let existing_grub = cx
        .host
        .read_to_string(&root.join("etc/default/grub"))?
        .unwrap_or_default();
    cx.host.write_file(
        &root.join("etc/default/grub"),
        &opensuse_grub_default(&existing_grub, &req.kernel_args),
        0o644,
    )?;

    configure_language(cx, root, &req.lang, req.keyboard.as_deref())?;

    cx.host
        .write_file(&root.join("etc/machine-id"), "", 0o444)?;
    let _ = cx.host.remove_file(&root.join("var/lib/dbus/machine-id"));

    // 7. Building the initramfs
    cx.next_step();
    rebuild_initramfs(cx, root)?;

    // 8. Installing the bootloader
    cx.next_step();
    install_bootloader(cx, root, fs_uuid, rootless_mode)?;

    // 9. Adding the first-boot service
    cx.next_step();
    install_firstboot(cx, root)?;
    Ok(())
}

fn remove_live_session(cx: &mut Ctx, root: &Path) -> Result<()> {
    // Remove the live-CD user (`linux`, UID 1000) so the drive starts clean.
    let _ = cx.run(chroot(root, &["userdel", "-r", "linux"]));

    // Clear live autologin across SDDM, GDM, LightDM, and /etc/sysconfig/displaymanager.
    let dm_cfg = root.join("etc/sysconfig/displaymanager");
    if let Some(text) = cx.host.read_to_string(&dm_cfg)? {
        let updated: Vec<String> = text
            .lines()
            .map(|l| {
                if l.trim_start().starts_with("DISPLAYMANAGER_AUTOLOGIN=") {
                    "DISPLAYMANAGER_AUTOLOGIN=\"\"".to_string()
                } else {
                    l.to_string()
                }
            })
            .collect();
        cx.host
            .write_file(&dm_cfg, &(updated.join("\n") + "\n"), 0o644)?;
    }
    for path in [
        "etc/sddm.conf.d/autologin.conf",
        "etc/sddm.conf.d/10-autologin.conf",
        "etc/sddm.conf.d/00-live.conf",
        "etc/lightdm/lightdm.conf.d/50-autologin.conf",
        "etc/sudoers.d/50-livecd",
        "etc/sudoers.d/live",
        "var/lib/YaST2/reconfig_system",
        "etc/systemd/system/sysinit.target.wants/jeos-firstboot.service",
        "etc/systemd/system/multi-user.target.wants/jeos-firstboot.service",
    ] {
        let _ = cx.host.remove_file(&root.join(path));
    }
    let gdm_cfg = root.join("etc/gdm/custom.conf");
    if let Some(text) = cx.host.read_to_string(&gdm_cfg)? {
        let cleaned: Vec<&str> = text
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.starts_with("AutomaticLoginEnable") && !t.starts_with("AutomaticLogin=")
            })
            .collect();
        cx.host
            .write_file(&gdm_cfg, &(cleaned.join("\n") + "\n"), 0o644)?;
    }

    // Remove live-only RPMs if installed.
    if let Ok(installed_out) = cx.run(chroot(root, &["rpm", "-qa", "--qf", "%{NAME}\\n"])) {
        let installed: BTreeSet<&str> = installed_out.lines().map(str::trim).collect();
        let to_remove: Vec<&str> = LIVE_ONLY_PACKAGES
            .iter()
            .copied()
            .filter(|p| installed.contains(*p))
            .collect();
        if !to_remove.is_empty() {
            let mut args = vec!["rpm", "-e", "--nodeps"];
            args.extend(to_remove);
            let _ = cx.run(chroot(root, &args));
        }
    }
    Ok(())
}

fn configure_language(cx: &mut Ctx, root: &Path, lang: &str, keyboard: Option<&str>) -> Result<()> {
    let locale = if let Some(full) = hitch_core::lang::full_locale(lang) {
        format!("{full}.UTF-8")
    } else if lang.contains('_') {
        format!("{lang}.UTF-8")
    } else {
        "en_US.UTF-8".to_string()
    };
    cx.host.write_file(
        &root.join("etc/locale.conf"),
        &format!("LANG={locale}\n"),
        0o644,
    )?;
    if let Some(kb) = keyboard.filter(|k| !k.is_empty()) {
        cx.host.write_file(
            &root.join("etc/vconsole.conf"),
            &format!("KEYMAP={kb}\nXKBLAYOUT={kb}\n"),
            0o644,
        )?;
        cx.host.create_dir_all(&root.join("etc/X11/xorg.conf.d"))?;
        cx.host.write_file(
            &root.join("etc/X11/xorg.conf.d/00-keyboard.conf"),
            &hitch_core::lang::x11_keyboard_file(kb),
            0o644,
        )?;
    }
    Ok(())
}

fn rebuild_initramfs(cx: &mut Ctx, root: &Path) -> Result<()> {
    cx.host.create_dir_all(&root.join("etc/dracut.conf.d"))?;
    cx.host.write_file(
        &root.join("etc/dracut.conf.d/99-hitch-portable.conf"),
        "# Written by Hitch: keep initramfs portable across PCs after kernel updates.\nhostonly=\"no\"\n",
        0o644,
    )?;
    let kvers_out = cx.run(chroot(root, &["ls", "-1", "/usr/lib/modules"]))?;
    let kvers: Vec<&str> = kvers_out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if kvers.is_empty() {
        bail!("no kernel modules found under /usr/lib/modules");
    }
    let mut built = 0;
    for kver in &kvers {
        if !cx
            .host
            .exists(&root.join(format!("usr/lib/modules/{kver}/modules.dep")))
        {
            continue;
        }
        let img = format!("/boot/initrd-{kver}");
        cx.run(chroot(
            root,
            &["dracut", "--force", "--no-hostonly", "--kver", kver, &img],
        ))?;
        built += 1;
    }
    if built == 0 {
        for kver in &kvers {
            let img = format!("/boot/initrd-{kver}");
            cx.run(chroot(
                root,
                &["dracut", "--force", "--no-hostonly", "--kver", kver, &img],
            ))?;
        }
    }
    Ok(())
}

fn install_bootloader(cx: &mut Ctx, root: &Path, fs_uuid: &str, rootless_mode: bool) -> Result<()> {
    let efi_src = root.join("usr/share/efi/x86_64");
    let shim = efi_src.join("shim.efi");
    let grub = efi_src.join("grub.efi");
    if !cx.host.exists(&shim) || !cx.host.exists(&grub) {
        bail!("openSUSE image is missing signed /usr/share/efi/x86_64/{{shim.efi,grub.efi}}");
    }

    let esp_boot = root.join("boot/efi/EFI/BOOT");
    cx.host.create_dir_all(&esp_boot)?;

    // Install only on the removable path `EFI/BOOT/` (matching openSUSE's own Live ISO).
    // openSUSE's signed shim.efi loads `grub.efi` beside it, and omitting `EFI/opensuse/`
    // prevents signed `grub.efi` from picking another Hitch drive's `EFI/opensuse/grub.cfg`
    // when two openSUSE Hitch drives are plugged into the same PC.
    cx.run(Cmd::new("cp").args([&s(&shim), &s(&esp_boot.join("BOOTX64.EFI"))]))?;
    cx.run(Cmd::new("cp").args([&s(&grub), &s(&esp_boot.join("grub.efi"))]))?;
    let mok = efi_src.join("MokManager.efi");
    if cx.host.exists(&mok) {
        cx.run(Cmd::new("cp").args([&s(&mok), &s(&esp_boot.join("MokManager.efi"))]))?;
    }

    let stub = esp_stub_cfg(fs_uuid);
    cx.host
        .write_file(&esp_boot.join("grub.cfg"), &stub, 0o644)?;

    let probe_path = root.join("usr/sbin/grub2-probe");
    let probe_real = root.join("usr/sbin/grub2-probe.hitch-real");
    let diverted = if rootless_mode && cx.host.exists(&probe_path) {
        cx.run(Cmd::new("mv").arg(&probe_path).arg(&probe_real))?;
        cx.host
            .write_file(&probe_path, &rootless::grub_probe_stand_in(fs_uuid), 0o755)?;
        true
    } else {
        false
    };

    let mkconfig = cx.run(chroot(
        root,
        &["grub2-mkconfig", "-o", "/boot/grub2/grub.cfg"],
    ));
    if diverted {
        let _ = cx.run(Cmd::new("mv").arg(&probe_real).arg(&probe_path));
    }
    mkconfig?;

    let grub_cfg_path = root.join("boot/grub2/grub.cfg");
    let grub_cfg = cx
        .host
        .read_to_string(&grub_cfg_path)?
        .context("grub2-mkconfig did not write /boot/grub2/grub.cfg")?;
    if !grub_cfg.contains("${hitch_root}") {
        bail!("grub2-mkconfig did not include ${{hitch_root}} in /boot/grub2/grub.cfg");
    }
    let (cleaned, dropped) = togo::drop_root_searches(&grub_cfg);
    if dropped > 0 {
        cx.host.write_file(&grub_cfg_path, &cleaned, 0o644)?;
    }
    Ok(())
}

fn install_firstboot(cx: &mut Ctx, root: &Path) -> Result<()> {
    cx.host.create_dir_all(&root.join("usr/lib/hitch"))?;
    cx.host.create_dir_all(&root.join("var/lib/hitch"))?;
    cx.host
        .create_dir_all(&root.join("etc/systemd/system/sysinit.target.wants"))?;
    cx.host
        .create_dir_all(&root.join("etc/systemd/system/multi-user.target.wants"))?;

    cx.host.write_file(
        &root.join("usr/lib/hitch/hitch-firstboot"),
        FIRSTBOOT_SH,
        0o755,
    )?;
    cx.host.write_file(
        &root.join("etc/systemd/system/hitch-firstboot.service"),
        FIRSTBOOT_UNIT,
        0o644,
    )?;
    cx.host.symlink(
        "/etc/systemd/system/hitch-firstboot.service",
        &root.join("etc/systemd/system/sysinit.target.wants/hitch-firstboot.service"),
    )?;

    cx.host
        .write_file(&root.join("usr/lib/hitch/hitch-account"), ACCOUNT_SH, 0o755)?;
    if let Some(setup_bin) = togo::find_setup_binary() {
        let dst = root.join("usr/lib/hitch/hitch-setup");
        let _ = cx.run(
            Cmd::new("install")
                .args(["-m", "755"])
                .arg(&setup_bin)
                .arg(&dst),
        );
    }
    cx.host.write_file(
        &root.join("etc/systemd/system/hitch-account.service"),
        ACCOUNT_UNIT,
        0o644,
    )?;
    cx.host.symlink(
        "/etc/systemd/system/hitch-account.service",
        &root.join("etc/systemd/system/multi-user.target.wants/hitch-account.service"),
    )?;
    // openSUSE Leap 16.0 runs SELinux enforcing: label Hitch's files and give
    // our first-boot binaries `bin_t` so systemd transitions them to
    // `unconfined_service_t` (otherwise `chpasswd` / ESP reads are denied).
    if cx.host.exists(&root.join("etc/selinux/config")) {
        let _ = cx.run(chroot(
            root,
            &[
                "setfiles",
                "-F",
                "/etc/selinux/targeted/contexts/files/file_contexts",
                "/etc/fstab",
                "/etc/hostname",
                "/etc/locale.conf",
                "/etc/vconsole.conf",
                "/etc/systemd/system",
                "/usr/lib/hitch",
                "/var/lib/hitch",
                "/boot/grub2",
            ],
        ));
        for bin in [
            "/usr/lib/hitch/hitch-firstboot",
            "/usr/lib/hitch/hitch-account",
            "/usr/lib/hitch/hitch-setup",
        ] {
            if cx.host.exists(&root.join(bin.trim_start_matches('/'))) {
                let _ = cx.run(chroot(root, &["chcon", "system_u:object_r:bin_t:s0", bin]));
            }
        }
    }
    Ok(())
}

fn mount_api(cx: &mut Ctx, root: &Path, rootless_mode: bool) -> Result<()> {
    if rootless_mode {
        cx.mount_api(&["--rbind", "/dev"], &root.join("dev"))?;
        cx.mount_api(&["--rbind", "/sys"], &root.join("sys"))?;
    } else {
        cx.mount_api(&["--bind", "/dev"], &root.join("dev"))?;
        cx.mount_api(&["--bind", "/dev/pts"], &root.join("dev/pts"))?;
        cx.mount_api(&["-t", "sysfs", "sysfs"], &root.join("sys"))?;
    }
    cx.mount_api(&["-t", "proc", "proc"], &root.join("proc"))?;
    cx.mount_api(&["-t", "tmpfs", "tmpfs"], &root.join("run"))?;
    Ok(())
}

fn esp_stub_cfg(fs_uuid: &str) -> String {
    format!(
        "search --no-floppy --fs-uuid --set=root {fs_uuid}\n\
         set prefix=($root)/boot/grub2\n\
         set hitch_root=\"root=UUID={fs_uuid}\"\n\
         export hitch_root\n\
         configfile $prefix/grub.cfg\n"
    )
}

pub fn opensuse_grub_default(existing: &str, extra_args: &[String]) -> String {
    let mut out = String::new();
    for line in existing.lines() {
        let t = line.trim();
        if t.starts_with("GRUB_CMDLINE_LINUX=") || t.starts_with("GRUB_TIMEOUT=") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    let mut cmdline = String::from(r"\${hitch_root}");
    for a in extra_args {
        cmdline.push(' ');
        cmdline.push_str(a);
    }
    out.push_str(&format!("GRUB_CMDLINE_LINUX=\"{cmdline}\"\n"));
    out.push_str("GRUB_TIMEOUT=2\n");
    out
}

fn measure_tree(cx: &mut Ctx, dir: &Path) -> Result<(u64, u64)> {
    let bytes_s =
        cx.run(Cmd::new("du").args(["-s", "--apparent-size", "--block-size=1", &s(dir)]))?;
    let bytes: u64 = bytes_s
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("could not parse du bytes: {bytes_s:?}"))?;
    let inodes_s = cx.run(Cmd::new("du").args(["-s", "--inodes", &s(dir)]))?;
    let inodes: u64 = inodes_s
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("could not parse du inodes: {inodes_s:?}"))?;
    Ok((bytes, inodes))
}

fn new_uuid(cx: &mut Ctx) -> Result<String> {
    let u = cx
        .host
        .read_to_string(Path::new("/proc/sys/kernel/random/uuid"))?
        .unwrap_or_default();
    rootless::check_uuid(&u)
}

fn read_pretty_name(host: &mut dyn Host, root: &Path) -> String {
    host.read_to_string(&root.join("etc/os-release"))
        .ok()
        .flatten()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim().trim_matches('"').to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "openSUSE Tumbleweed".to_string())
}

fn chroot(root: &Path, args: &[&str]) -> Cmd {
    Cmd::new("chroot")
        .arg(s(root))
        .args(args)
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
}

fn s(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn is_xz_image(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".xz"))
    {
        return true;
    }
    if let Ok(mut f) = std::fs::File::open(path) {
        use std::io::Read;
        let mut magic = [0u8; 6];
        if f.read_exact(&mut magic).is_ok() {
            return magic == [0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00];
        }
    }
    false
}

/// Pick the largest Linux root partition (`btrfs`, `ext4`, or `xfs`) from `lsblk -lnpo NAME,FSTYPE,SIZE --bytes`.
fn pick_oem_root_partition(lsblk: &str) -> Option<(String, String)> {
    let mut best: Option<(u64, String, String)> = None;
    for line in lsblk.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(fstype) = parts.next() else { continue };
        let Some(size_s) = parts.next() else { continue };
        if !matches!(fstype, "btrfs" | "ext4" | "xfs") {
            continue;
        }
        let Ok(size) = size_s.parse::<u64>() else {
            continue;
        };
        if best.as_ref().is_none_or(|(b, _, _)| size > *b) {
            best = Some((size, name.to_string(), fstype.to_string()));
        }
    }
    best.map(|(_, n, f)| (n, f))
}

/// Extract `(mountpoint, subvol)` pairs for extra btrfs subvolumes in openSUSE's `/etc/fstab`
/// (such as `/var`, `/opt`, `/usr/local`, `/boot/grub2/x86_64-efi`), skipping `/` and `/.snapshots`.
fn btrfs_subvols_from_fstab(fstab: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in fstab.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = t.split_whitespace().collect();
        if cols.len() < 4 || cols[2] != "btrfs" {
            continue;
        }
        let mp = cols[1];
        if mp == "/" || mp == "/.snapshots" || mp.starts_with("/boot/efi") {
            continue;
        }
        for opt in cols[3].split(',') {
            if let Some(sv) = opt.strip_prefix("subvol=") {
                let sv = sv.trim_start_matches('/');
                if !sv.is_empty() {
                    out.push((mp.to_string(), sv.to_string()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;

    fn req() -> OpenSuseBuild {
        OpenSuseBuild {
            iso: PathBuf::from("/isos/openSUSE-Tumbleweed-KDE-Live-x86_64-Current.iso"),
            out: PathBuf::from("/out/os.img"),
            work: PathBuf::from("/w"),
            lang: "de_DE".into(),
            keyboard: Some("de".into()),
            kernel_args: vec!["console=ttyS0,115200".into()],
            out_device: false,
            rootless: false,
        }
    }

    #[test]
    fn builds_opensuse_live_end_to_end() {
        let mut h = FakeHost::default();
        h.files
            .insert("/w/iso/LiveOS/squashfs.img".into(), String::new());
        h.files.insert(
            "/w/root/etc/os-release".into(),
            "PRETTY_NAME=\"openSUSE Tumbleweed\"\n".into(),
        );
        h.files.insert(
            "/w/root/etc/sysconfig/displaymanager".into(),
            "DISPLAYMANAGER_AUTOLOGIN=\"linux\"\n".into(),
        );
        h.files.insert(
            "/w/root/usr/share/efi/x86_64/shim.efi".into(),
            String::new(),
        );
        h.files.insert(
            "/w/root/usr/share/efi/x86_64/grub.efi".into(),
            String::new(),
        );
        h.files.insert(
            "/w/root/usr/share/efi/x86_64/MokManager.efi".into(),
            String::new(),
        );
        h.files.insert(
            "/w/root/boot/grub2/grub.cfg".into(),
            "search --no-floppy --fs-uuid --set=root 1111\nlinux /boot/vmlinuz ${hitch_root}\n"
                .into(),
        );
        h.files.insert(
            "/proc/sys/kernel/random/uuid".into(),
            "22222222-3333-4444-8555-666666666666\n".into(),
        );
        h.outputs.push((
            "du -s --apparent-size --block-size=1 /w/squashfs".into(),
            "3500000000\t/w/squashfs\n".into(),
        ));
        h.outputs.push((
            "du -s --inodes /w/squashfs".into(),
            "95000\t/w/squashfs\n".into(),
        ));
        h.outputs.push((
            "losetup --find --show --partscan /out/os.img".into(),
            "/dev/loop5\n".into(),
        ));
        h.outputs.push((
            "chroot /w/root rpm -qa --qf %{NAME}\\n".into(),
            "kernel-default\ncalamares\nlive-add-yast-repos\n".into(),
        ));
        h.outputs.push((
            "chroot /w/root ls -1 /usr/lib/modules".into(),
            "7.3.8-1-default\n".into(),
        ));

        let mut events = Vec::new();
        let built = build(&req(), &mut h, &mut |e| events.push(e)).unwrap();
        assert_eq!(built.system, "openSUSE Tumbleweed");
        assert!(h.ran.iter().any(|c| c.contains("userdel -r linux")));
        assert!(h.ran.iter().any(|c| c.contains(
            "dracut --force --no-hostonly --kver 7.3.8-1-default /boot/initrd-7.3.8-1-default"
        )));
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("grub2-mkconfig -o /boot/grub2/grub.cfg"))
        );
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("tune2fs -O metadata_csum_seed /dev/loop5p2"))
        );
        assert!(
            h.read_to_string(Path::new("/w/root/etc/sysconfig/displaymanager"))
                .unwrap()
                .unwrap()
                .contains("DISPLAYMANAGER_AUTOLOGIN=\"\"")
        );
        assert!(
            h.read_to_string(Path::new("/w/root/boot/efi/EFI/BOOT/grub.cfg"))
                .unwrap()
                .unwrap()
                .contains("22222222-3333-4444-8555-666666666666")
        );
    }
}
