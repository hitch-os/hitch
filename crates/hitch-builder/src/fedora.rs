//! Build a portable `os.img` from a Fedora Live ISO (Workstation and Spins) using
//! `LiveOS/squashfs.img` (EROFS on Fedora 42+, squashfs on older releases), natively on a Linux
//! host (root or rootless user namespace).
//!
//! Fedora Live specifics (verified by inspecting Fedora 44 Workstation Live):
//! - `LiveOS/squashfs.img` is an EROFS filesystem containing the root tree directly (older ISOs
//!   may use squashfs or nest `LiveOS/rootfs.img` inside it; both are supported).
//! - Signed `shim-x64` and `grub2-efi-x64` (GRUB 2.12) and signed kernels are already installed
//!   in the image (`/boot/efi/EFI/{BOOT,fedora}` and `/boot/vmlinuz-*`).
//! - `grub2-mkconfig` reads `/etc/default/grub` directly (not `/etc/default/grub.d/`). Setting
//!   `GRUB_ENABLE_BLSCFG=false` generates standard GRUB menu entries with `${hitch_root}` from
//!   `/etc/grub.d/01_hitch`, matching our portable PARTUUID probe and twin-drive UUID rewrite.
//! - Initramfs is rebuilt with `dracut --force --no-hostonly` (omitting `dmsquash-live`) so all
//!   storage drivers for any PC are included.
//! - SELinux is enforcing by default: root builds preserve xattrs via `cp -a` and relabel newly
//!   created files via `setfiles`; rootless builds touch `/.autorelabel` for first-boot labeling.

use crate::host::{Cmd, Host};
use crate::iso::Iso;
use crate::rootless;
use crate::togo;
use crate::ubuntu::Built;
use anyhow::{Context, Result, bail};
use hitch_core::protocol::BuildEvent;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Live-session and installer RPMs removed from the installed system when present.
pub const LIVE_ONLY_PACKAGES: &[&str] = &[
    "livesys-scripts",
    "anaconda-live",
    "anaconda-webui",
    "anaconda-tui",
    "anaconda-core",
    "anaconda-install-env-deps",
    "dracut-live",
];

const STEPS: &[&str] = &[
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

const FIRSTBOOT_SH: &str = include_str!("../../../assets/firstboot/hitch-firstboot.sh");
const FIRSTBOOT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-firstboot.service");
const ACCOUNT_SH: &str = include_str!("../../../assets/firstboot/hitch-account.sh");
const ACCOUNT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-account.service");

#[derive(Debug, Clone)]
pub struct FedoraBuild {
    pub iso: PathBuf,
    /// The image to create (replaced if it exists).
    pub out: PathBuf,
    /// Scratch folder for mount points; nothing large is stored here.
    pub work: PathBuf,
    /// The system's language: a locale (`de_DE`) or a bare code (`en`); see `hitch_core::lang`.
    pub lang: String,
    /// XKB keyboard layouts (`de`, `us,ru`); `None` keeps the ISO's.
    pub keyboard: Option<String>,
    /// Extra kernel command-line arguments, e.g. `console=ttyS0` for a test VM.
    pub kernel_args: Vec<String>,
    /// `out` is a block device at least as big as the image (the builder VM's output disk).
    pub out_device: bool,
    /// Build inside a user namespace without root: no loop devices, no EROFS/ext4 mounts.
    pub rootless: bool,
}

/// Build the image from a Fedora Live ISO. On failure everything is unmounted and the partial
/// image is removed.
pub fn build(
    req: &FedoraBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    for a in &req.kernel_args {
        if !togo::valid_kernel_arg(a) {
            bail!("kernel argument {a:?} contains characters Hitch will not put in grub.cfg");
        }
    }
    if req.rootless && req.out_device {
        bail!("a rootless build cannot write straight to a block device");
    }

    let mut cx = Ctx {
        host,
        emit,
        undo: Vec::new(),
        step: 0,
    };
    let result = if req.rootless {
        build_rootless(req, &mut cx)
    } else {
        build_root(req, &mut cx)
    };
    let cleanup_err = cx.cleanup();
    match (result, cleanup_err) {
        (Ok(built), Ok(())) => Ok(built),
        (Err(e), _) => {
            if !req.out_device {
                let _ = cx.host.remove_file(&req.out);
            }
            Err(e)
        }
        (Ok(_), Err(e)) => {
            if !req.out_device {
                let _ = cx.host.remove_file(&req.out);
            }
            Err(e)
        }
    }
}

/// Format `/etc/default/grub` for Fedora with Hitch's portable settings appended.
pub fn fedora_grub_default(existing: &str, extra: &[String]) -> String {
    let mut out = String::with_capacity(existing.len() + 256);
    for line in existing.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("GRUB_ENABLE_BLSCFG=")
            || trimmed.starts_with("GRUB_DISABLE_OS_PROBER=")
        {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    let mut args = String::new();
    for a in extra {
        args.push(' ');
        args.push_str(a);
    }
    out.push_str(&format!(
        "\n# Written by Hitch: a drive that boots on any PC.\n\
         GRUB_DISABLE_OS_PROBER=true\n\
         GRUB_ENABLE_BLSCFG=false\n\
         GRUB_CMDLINE_LINUX=\"$GRUB_CMDLINE_LINUX{args} \\${{hitch_root}}\"\n"
    ));
    out
}

/// Fedora's `/etc/dracut.conf.d/hitch.conf`: generic drivers for any PC and no live modules.
pub fn fedora_dracut_conf() -> &'static str {
    "# Written by Hitch: include drivers for any PC, not just the build host.\n\
     hostonly=\"no\"\n\
     omit_dracutmodules+=\" dmsquash-live livenet \"\n"
}

/// EFI stub `grub.cfg` pointing at `/boot/grub2/grub.cfg` on the root filesystem with `fs_uuid`.
/// Sets `hitch_root` directly because Fedora's signed GRUB omits the `probe` module; `hitch-helper`
/// rewrites `fs_uuid` in every file under `EFI/` when writing each drive.
pub fn esp_stub_cfg(fs_uuid: &str) -> String {
    format!(
        "search.fs_uuid {fs_uuid} root\n\
         set hitch_root=\"root=UUID={fs_uuid}\"\n\
         set prefix=($root)'/boot/grub2'\n\
         configfile $prefix/grub.cfg\n"
    )
}

/// Detect whether `header` (at least 1028 bytes) is an EROFS filesystem (`0xE0F5E1E2` at offset 1024).
pub fn is_erofs_header(header: &[u8]) -> bool {
    header.len() >= 1028 && header[1024..1028] == [0xE2, 0xE1, 0xF5, 0xE0]
}

fn build_root(req: &FedoraBuild, cx: &mut Ctx) -> Result<Built> {
    let iso_dir = req.work.join("iso");
    let layer_dir = req.work.join("layer");
    let rootfs_dir = req.work.join("rootfs");
    let root = req.work.join("root");
    let efi_seed = req.work.join("efi-seed");

    // 1. Reading the ISO
    cx.next_step();
    cx.host.create_dir_all(&iso_dir)?;
    cx.mount(&["-o", "loop,ro"], &req.iso, &iso_dir)?;
    let live_img = iso_dir.join("LiveOS/squashfs.img");
    if !cx.host.exists(&live_img) {
        bail!("the ISO has no LiveOS/squashfs.img — is this a Fedora Live ISO?");
    }

    // 2. Opening the system image (EROFS on Fedora 42+, squashfs on older releases)
    cx.next_step();
    cx.host.create_dir_all(&layer_dir)?;
    if cx
        .mount(&["-t", "erofs", "-o", "loop,ro"], &live_img, &layer_dir)
        .is_err()
    {
        cx.mount(&["-t", "squashfs", "-o", "loop,ro"], &live_img, &layer_dir)?;
    }
    let nested_rootfs = layer_dir.join("LiveOS/rootfs.img");
    let source_root = if cx.host.exists(&nested_rootfs) {
        cx.host.create_dir_all(&rootfs_dir)?;
        cx.mount(&["-o", "loop,ro"], &nested_rootfs, &rootfs_dir)?;
        rootfs_dir.clone()
    } else {
        layer_dir.clone()
    };
    if !cx.host.exists(&source_root.join("etc/os-release")) {
        bail!("LiveOS/squashfs.img does not contain a Linux root filesystem");
    }

    // EROFS reports compressed st_blocks to plain `du`; `--apparent-size` gives the real
    // uncompressed bytes needed on ext4.
    let used = parse_du_value(
        &cx.run(
            Cmd::new("du")
                .args(["-s", "--apparent-size", "--block-size=1"])
                .arg(&source_root),
        )?,
    )?;
    let files =
        parse_du_value(&cx.run(Cmd::new("du").args(["-s", "--inodes"]).arg(&source_root))?)?;
    let size = togo::image_size_bytes(used);
    let inodes = togo::root_inodes(files, size);
    cx.log(format!(
        "system uses {} MiB in {files} files; image will be {} MiB with {inodes} inodes",
        used / (1024 * 1024),
        size / (1024 * 1024)
    ));

    // 3. Creating the disk image
    cx.next_step();
    if !req.out_device {
        if let Some(parent) = req.out.parent().filter(|p| !p.as_os_str().is_empty()) {
            cx.host.create_dir_all(parent)?;
        }
        let _ = cx.host.remove_file(&req.out);
        cx.run(
            Cmd::new("truncate")
                .args(["-s", &size.to_string()])
                .arg(&req.out),
        )?;
    }
    // Attach loop device with --sizelimit BEFORE partitioning so block-device outputs (the
    // Windows builder VM's output disk) get partitions sized to `size`, not the full disk.
    let mut losetup = Cmd::new("losetup").args(["--find", "--show", "--partscan"]);
    if req.out_device {
        losetup = losetup.args(["--sizelimit", &size.to_string()]);
    }
    let loop_dev = cx.run(losetup.arg(&req.out))?.trim().to_string();
    cx.undo.push(Undo::Loop(loop_dev.clone()));
    cx.run(Cmd::new("sgdisk").args([
        "--clear",
        &format!("--new=1:1MiB:+{}MiB", togo::ESP_SIZE_MIB),
        "--typecode=1:ef00",
        &format!("--change-name=1:{}", togo::ESP_LABEL),
        "--new=2:0:0",
        "--typecode=2:8304",
        &format!("--change-name=2:{}", togo::ROOT_LABEL),
        &loop_dev,
    ]))?;
    // Add the new partitions: `-u` only updates known ones, and where the kernel didn't
    // re-read the table after sgdisk (the Windows builder VM) there are none yet.
    let _ = cx.run(Cmd::new("partx").args(["-a", &loop_dev]));
    let _ = cx.run(Cmd::new("partx").args(["-u", &loop_dev]));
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
    cx.mount(&[], Path::new(&root_part), &root)?;
    cx.run(
        Cmd::new("cp")
            .arg("-a")
            .arg(format!("{}/.", source_root.display()))
            .arg(&root),
    )?;
    let system = read_pretty_name(cx.host, &root);

    // Preserve Fedora's pre-installed signed shim & GRUB from /boot/efi/EFI before mounting ESP.
    let root_efi = root.join("boot/efi/EFI");
    if cx.host.exists(&root_efi) {
        cx.host.create_dir_all(&efi_seed)?;
        cx.run(
            Cmd::new("cp")
                .arg("-a")
                .arg(format!("{}/.", root_efi.display()))
                .arg(&efi_seed),
        )?;
    }

    let esp_mount = root.join("boot/efi");
    cx.host.create_dir_all(&esp_mount)?;
    cx.mount(&[], Path::new(&esp_part), &esp_mount)?;
    seed_esp(cx, &efi_seed, &esp_mount)?;
    mount_api(cx, &root, false)?;

    // 5..9: Shared chroot configuration steps
    configure_system(req, cx, &root, &fs_uuid, false)?;

    // 10. Finishing the disk image
    cx.next_step();
    unmount_chroot_and_root(cx, &root, &esp_mount)?;
    // Fedora ships GRUB 2.12, which supports metadata_csum_seed for per-drive UUID rewrites.
    cx.run(Cmd::new("tune2fs").args(["-O", "metadata_csum_seed", &root_part]))?;
    cx.log("enabled metadata_csum_seed so each written drive gets its own root UUID");

    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system,
    })
}

fn build_rootless(req: &FedoraBuild, cx: &mut Ctx) -> Result<Built> {
    let live_img = req.work.join("liveos.img");
    let root = req.work.join("root");
    let esp = req.work.join("esp");
    let efi_seed = req.work.join("efi-seed");

    // 1. Reading the ISO
    cx.next_step();
    cx.host.create_dir_all(&req.work)?;
    extract_live_img_from_iso(&req.iso, &live_img)?;

    // 2. Opening/unpacking the system image
    cx.next_step();
    let erofs = file_is_erofs(&live_img)?;
    if erofs {
        // `--overwrite` prevents interactive prompts if any path already exists; stdin is null.
        cx.run(
            Cmd::new("fsck.erofs")
                .arg(format!("--extract={}", root.display()))
                .arg("--overwrite")
                .arg(&live_img),
        )
        .context("unpacking Fedora EROFS image (is erofs-utils installed?)")?;
    } else {
        cx.host.create_dir_all(&root)?;
        cx.run(
            Cmd::new("unsquashfs")
                .args(["-f", "-no-progress", "-d"])
                .arg(&root)
                .arg(&live_img),
        )?;
    }
    let _ = cx.host.remove_file(&live_img);
    if !cx.host.exists(&root.join("etc/os-release")) {
        bail!("LiveOS/squashfs.img does not contain a direct Linux root filesystem");
    }

    // 3. Preparing the build folder
    cx.next_step();
    cx.host.create_dir_all(&esp)?;

    // 4. Preparing the system
    cx.next_step();
    let root_efi = root.join("boot/efi/EFI");
    if cx.host.exists(&root_efi) {
        cx.host.create_dir_all(&efi_seed)?;
        cx.run(
            Cmd::new("cp")
                .arg("-a")
                .arg(format!("{}/.", root_efi.display()))
                .arg(&efi_seed),
        )?;
    }
    let esp_mount = root.join("boot/efi");
    cx.host.create_dir_all(&esp_mount)?;
    cx.mount(&["--bind"], &esp, &esp_mount)?;
    seed_esp(cx, &efi_seed, &esp_mount)?;
    mount_api(cx, &root, true)?;

    let fs_uuid = new_uuid(cx)?;
    let system = read_pretty_name(cx.host, &root);
    // 5..9: Shared chroot configuration steps
    configure_system(req, cx, &root, &fs_uuid, true)?;

    // 10. Finishing the disk image
    cx.next_step();
    unmount_chroot_and_root(cx, &root, &esp_mount)?;

    let used = parse_du_value(&cx.run(Cmd::new("du").args(["-s", "--block-size=1"]).arg(&root))?)?;
    let files = parse_du_value(&cx.run(Cmd::new("du").args(["-s", "--inodes"]).arg(&root))?)?;
    let size = togo::image_size_bytes(used);
    let inodes = togo::root_inodes(files, size);

    if let Some(parent) = req.out.parent().filter(|p| !p.as_os_str().is_empty()) {
        cx.host.create_dir_all(parent)?;
    }
    let _ = cx.host.remove_file(&req.out);
    cx.run(
        Cmd::new("truncate")
            .args(["-s", &size.to_string()])
            .arg(&req.out),
    )?;
    cx.run(
        Cmd::new("sgdisk")
            .args([
                "--clear",
                &format!("--new=1:1MiB:+{}MiB", togo::ESP_SIZE_MIB),
                "--typecode=1:ef00",
                &format!("--change-name=1:{}", togo::ESP_LABEL),
                "--new=2:0:0",
                "--typecode=2:8304",
                &format!("--change-name=2:{}", togo::ROOT_LABEL),
            ])
            .arg(&req.out),
    )?;
    let info1 = cx.run(Cmd::new("sgdisk").args(["-i", "1"]).arg(&req.out))?;
    let (esp_first, esp_last) =
        rootless::partition_sectors(&info1).context("reading EFI partition bounds from sgdisk")?;
    let info2 = cx.run(Cmd::new("sgdisk").args(["-i", "2"]).arg(&req.out))?;
    let (root_first, root_last) =
        rootless::partition_sectors(&info2).context("reading root partition bounds from sgdisk")?;
    rootless::write_fat(
        &req.out,
        esp_first * 512,
        (esp_last - esp_first + 1) * 512,
        togo::ESP_FAT_LABEL,
        &esp,
    )?;
    let root_kib = rootless::ext4_size_kib(root_first, root_last);
    cx.run(
        Cmd::new("mkfs.ext4")
            .args([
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
                "-d",
            ])
            .arg(&root)
            .args(["-E", &format!("offset={}", root_first * 512)])
            .arg(&req.out)
            .arg(format!("{root_kib}K")),
    )?;
    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system,
    })
}

fn configure_system(
    req: &FedoraBuild,
    cx: &mut Ctx,
    root: &Path,
    fs_uuid: &str,
    rootless_mode: bool,
) -> Result<()> {
    // 5. Removing the live session
    cx.next_step();
    remove_live_packages(cx, root)?;

    // 6. Setting up for any PC
    cx.next_step();
    cx.host
        .write_file(&root.join("etc/fstab"), &togo::fstab(), 0o644)?;
    cx.host.create_dir_all(&root.join("etc/dracut.conf.d"))?;
    cx.host.write_file(
        &root.join("etc/dracut.conf.d/hitch.conf"),
        fedora_dracut_conf(),
        0o644,
    )?;
    cx.host.create_dir_all(&root.join("etc/grub.d"))?;
    let grub_hitch = root.join("etc/grub.d/01_hitch");
    cx.host
        .write_file(&grub_hitch, togo::grub_d_script(), 0o755)?;

    let existing_grub = cx
        .host
        .read_to_string(&root.join("etc/default/grub"))?
        .unwrap_or_default();
    cx.host.write_file(
        &root.join("etc/default/grub"),
        &fedora_grub_default(&existing_grub, &req.kernel_args),
        0o644,
    )?;

    configure_language(cx, root, &req.lang, req.keyboard.as_deref())?;

    // Empty machine-id so systemd creates a fresh one per drive on first boot.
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
    // Ensure SELinux (both `setfiles` and first-boot `/.autorelabel` on rootless images) labels
    // `/usr/lib/hitch/*` as `bin_t` so systemd runs them in `unconfined_service_t` instead of
    // `init_t` (which cannot read `dosfs_t` `/boot/efi/hitch/firstboot.conf`).
    let fc_local = root.join("etc/selinux/targeted/contexts/files/file_contexts.local");
    if let Some(parent) = fc_local.parent() {
        let _ = cx.host.create_dir_all(parent);
    }
    let mut fc_text = cx.host.read_to_string(&fc_local)?.unwrap_or_default();
    if !fc_text.contains("/usr/lib/hitch") {
        if !fc_text.is_empty() && !fc_text.ends_with('\n') {
            fc_text.push('\n');
        }
        fc_text.push_str("/usr/lib/hitch(/.*)?\tsystem_u:object_r:bin_t:s0\n");
        cx.host.write_file(&fc_local, &fc_text, 0o644)?;
    }
    if rootless_mode {
        cx.host.write_file(&root.join(".autorelabel"), "", 0o644)?;
    } else if cx
        .run(chroot(
            root,
            &[
                "setfiles",
                "-F",
                "/etc/selinux/targeted/contexts/files/file_contexts",
                "/etc",
                "/boot",
                "/usr/lib/hitch",
                "/var/lib/hitch",
            ],
        ))
        .is_ok()
    {
        let _ = cx.run(chroot(
            root,
            &[
                "chcon",
                "system_u:object_r:bin_t:s0",
                "/usr/lib/hitch/hitch-firstboot",
                "/usr/lib/hitch/hitch-account",
            ],
        ));
        if cx.host.exists(&root.join("usr/lib/hitch/hitch-setup")) {
            let _ = cx.run(chroot(
                root,
                &[
                    "chcon",
                    "system_u:object_r:bin_t:s0",
                    "/usr/lib/hitch/hitch-setup",
                ],
            ));
        }
    } else {
        cx.log("setfiles unavailable; marking /.autorelabel for first boot");
        cx.host.write_file(&root.join(".autorelabel"), "", 0o644)?;
    }
    Ok(())
}

fn seed_esp(cx: &mut Ctx, seed: &Path, esp_mount: &Path) -> Result<()> {
    let efi_dir = esp_mount.join("EFI");
    cx.host.create_dir_all(&efi_dir)?;
    if cx.host.exists(seed) {
        cx.run(
            Cmd::new("cp")
                .arg("-a")
                .arg(format!("{}/.", seed.display()))
                .arg(&efi_dir),
        )?;
    }
    // Ensure removable path EFI/BOOT has grubx64.efi alongside BOOTX64.EFI (shim).
    let fedora_grub = efi_dir.join("fedora/grubx64.efi");
    let boot_grub = efi_dir.join("BOOT/grubx64.efi");
    if cx.host.exists(&fedora_grub) && !cx.host.exists(&boot_grub) {
        cx.host.create_dir_all(&efi_dir.join("BOOT"))?;
        cx.run(Cmd::new("cp").arg(&fedora_grub).arg(&boot_grub))?;
    }
    Ok(())
}

fn remove_live_packages(cx: &mut Ctx, root: &Path) -> Result<()> {
    let installed_out = cx.run(chroot(root, &["rpm", "-qa", "--qf", "%{NAME}\\n"]))?;
    let installed: BTreeSet<&str> = installed_out.lines().map(str::trim).collect();
    let to_remove: Vec<&str> = LIVE_ONLY_PACKAGES
        .iter()
        .copied()
        .filter(|p| installed.contains(p))
        .collect();
    if !to_remove.is_empty() {
        let mut args = vec![
            "dnf5",
            "remove",
            "-y",
            "--setopt=clean_requirements_on_remove=false",
        ];
        args.extend(to_remove.iter().copied());
        if cx.run(chroot(root, &args)).is_err() {
            let mut rpm_args = vec!["rpm", "-e", "--nodeps"];
            rpm_args.extend(to_remove.iter().copied());
            cx.run(chroot(root, &rpm_args))?;
        }
    }
    // Clean any leftover livesys symlinks and build-host rescue images.
    for unit in ["livesys.service", "livesys-late.service"] {
        let _ = cx.host.remove_file(
            &root
                .join("etc/systemd/system/multi-user.target.wants")
                .join(unit),
        );
    }
    let _ = cx.run(chroot(
        root,
        &[
            "sh",
            "-c",
            "rm -f /boot/initramfs-0-rescue-* /boot/vmlinuz-0-rescue-* /boot/loader/entries/*-0-rescue.conf",
        ],
    ));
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
    // Persist hostonly="no" so future `dnf upgrade` kernel installs keep portable initramfs images.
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
    for kver in kvers {
        let img = format!("/boot/initramfs-{kver}.img");
        cx.run(chroot(
            root,
            &["dracut", "--force", "--no-hostonly", "--kver", kver, &img],
        ))?;
    }
    Ok(())
}

fn install_bootloader(cx: &mut Ctx, root: &Path, fs_uuid: &str, rootless_mode: bool) -> Result<()> {
    let stub = esp_stub_cfg(fs_uuid);
    for dir in ["boot/efi/EFI/BOOT", "boot/efi/EFI/fedora"] {
        let d = root.join(dir);
        cx.host.create_dir_all(&d)?;
        cx.host.write_file(&d.join("grub.cfg"), &stub, 0o644)?;
    }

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
    if !grub_cfg.contains("hitch_root") {
        bail!("grub2-mkconfig did not include Hitch's root probe in /boot/grub2/grub.cfg");
    }
    let (cleaned, dropped) = togo::drop_root_searches(&grub_cfg);
    if dropped > 0 {
        cx.host.write_file(&grub_cfg_path, &cleaned, 0o644)?;
    }

    // Regenerate /boot/grub2/grub.cfg on future `dnf upgrade` kernel installs/removals
    // (because Hitch sets GRUB_ENABLE_BLSCFG=false for portable root discovery).
    cx.host.create_dir_all(&root.join("etc/kernel/install.d"))?;
    cx.host.write_file(
        &root.join("etc/kernel/install.d/99-hitch-grub.install"),
        "#!/bin/sh\n\
         # Written by Hitch: regenerate /boot/grub2/grub.cfg when kernels are added or removed.\n\
         case \"${1:-}\" in\n\
             add|remove)\n\
                 if [ -x /usr/sbin/grub2-mkconfig ] && [ -d /boot/grub2 ]; then\n\
                     /usr/sbin/grub2-mkconfig -o /boot/grub2/grub.cfg >/dev/null 2>&1 || true\n\
                 fi\n\
                 ;;\n\
         esac\n\
         exit 0\n",
        0o755,
    )?;
    Ok(())
}

fn install_firstboot(cx: &mut Ctx, root: &Path) -> Result<()> {
    cx.host.create_dir_all(&root.join("usr/lib/hitch"))?;
    cx.host.create_dir_all(&root.join("var/lib/hitch"))?;
    cx.host
        .create_dir_all(&root.join("etc/systemd/system/sysinit.target.wants"))?;
    cx.host
        .create_dir_all(&root.join("etc/systemd/system/multi-user.target.wants"))?;

    let fb = root.join("usr/lib/hitch/hitch-firstboot");
    cx.host.write_file(&fb, FIRSTBOOT_SH, 0o755)?;
    cx.host.write_file(
        &root.join("etc/systemd/system/hitch-firstboot.service"),
        FIRSTBOOT_UNIT,
        0o644,
    )?;
    cx.host.symlink(
        "/etc/systemd/system/hitch-firstboot.service",
        &root.join("etc/systemd/system/sysinit.target.wants/hitch-firstboot.service"),
    )?;

    let acc = root.join("usr/lib/hitch/hitch-account");
    cx.host.write_file(&acc, ACCOUNT_SH, 0o755)?;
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
    Ok(())
}

fn mount_api(cx: &mut Ctx, root: &Path, rootless_mode: bool) -> Result<()> {
    if rootless_mode {
        cx.mount_lazy(&["--rbind"], Path::new("/dev"), &root.join("dev"))?;
        cx.mount_lazy(&["--rbind"], Path::new("/sys"), &root.join("sys"))?;
        cx.mount(&["-t", "proc"], Path::new("proc"), &root.join("proc"))?;
        cx.mount(&["-t", "tmpfs"], Path::new("tmpfs"), &root.join("run"))?;
    } else {
        cx.mount(&["--bind"], Path::new("/dev"), &root.join("dev"))?;
        cx.mount(&["--bind"], Path::new("/dev/pts"), &root.join("dev/pts"))?;
        cx.mount(&["-t", "proc"], Path::new("proc"), &root.join("proc"))?;
        cx.mount(&["-t", "sysfs"], Path::new("sysfs"), &root.join("sys"))?;
        cx.mount(&["-t", "tmpfs"], Path::new("tmpfs"), &root.join("run"))?;
    }
    Ok(())
}

fn unmount_chroot_and_root(cx: &mut Ctx, root: &Path, esp_mount: &Path) -> Result<()> {
    while let Some(u) = cx.undo.last() {
        let inside = match u {
            Undo::Mount(p, _) => p.starts_with(root) || p == esp_mount,
            Undo::Loop(_) => false,
        };
        if !inside {
            break;
        }
        let u = cx.undo.pop().unwrap();
        cx.apply_undo(u)?;
    }
    Ok(())
}

fn extract_live_img_from_iso(iso_path: &Path, dest: &Path) -> Result<()> {
    let mut iso = Iso::open(iso_path)?;
    let entry = iso
        .lookup("LiveOS/squashfs.img")?
        .context("the ISO has no LiveOS/squashfs.img — is this a Fedora Live ISO?")?;
    let mut out = std::fs::File::create(dest)?;
    iso.copy(&entry, &mut out)?;
    Ok(())
}

fn file_is_erofs(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = [0u8; 1028];
    let n = f.read(&mut buf)?;
    Ok(is_erofs_header(&buf[..n]))
}

fn new_uuid(cx: &mut Ctx) -> Result<String> {
    let raw = cx
        .host
        .read_to_string(Path::new("/proc/sys/kernel/random/uuid"))?
        .context("could not read /proc/sys/kernel/random/uuid")?;
    rootless::check_uuid(&raw)
}

fn read_pretty_name(host: &mut dyn Host, root: &Path) -> String {
    host.read_to_string(&root.join("etc/os-release"))
        .ok()
        .flatten()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim().trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Fedora Linux".to_string())
}

fn parse_du_value(out: &str) -> Result<u64> {
    out.split_whitespace()
        .next()
        .context("empty du output")?
        .parse()
        .context("invalid du number")
}

fn chroot(root: &Path, args: &[&str]) -> Cmd {
    Cmd::new("chroot").arg(root).args(args.iter().copied())
}

enum Undo {
    Mount(PathBuf, bool),
    Loop(String),
}

struct Ctx<'a> {
    host: &'a mut dyn Host,
    emit: &'a mut dyn FnMut(BuildEvent),
    undo: Vec<Undo>,
    step: usize,
}

impl Ctx<'_> {
    fn emit(&mut self, e: BuildEvent) {
        (self.emit)(e);
    }

    fn log(&mut self, line: impl Into<String>) {
        self.emit(BuildEvent::Log { line: line.into() });
    }

    fn next_step(&mut self) {
        let label = STEPS.get(self.step).copied().unwrap_or("Building");
        self.step += 1;
        self.emit(BuildEvent::Step {
            index: self.step as u32,
            total: STEPS.len() as u32,
            label: label.to_string(),
        });
    }

    fn run(&mut self, cmd: Cmd) -> Result<String> {
        self.log(format!("$ {}", cmd.line()));
        self.host.run(&cmd)
    }

    fn mount(&mut self, opts: &[&str], src: &Path, dst: &Path) -> Result<()> {
        self.run(
            Cmd::new("mount")
                .args(opts.iter().copied())
                .arg(src)
                .arg(dst),
        )?;
        self.undo.push(Undo::Mount(dst.to_path_buf(), false));
        Ok(())
    }

    fn mount_lazy(&mut self, opts: &[&str], src: &Path, dst: &Path) -> Result<()> {
        self.run(
            Cmd::new("mount")
                .args(opts.iter().copied())
                .arg(src)
                .arg(dst),
        )?;
        self.undo.push(Undo::Mount(dst.to_path_buf(), true));
        Ok(())
    }

    fn apply_undo(&mut self, u: Undo) -> Result<()> {
        match u {
            Undo::Mount(p, lazy) => {
                let mut cmd = Cmd::new("umount");
                if lazy {
                    cmd = cmd.arg("--lazy");
                }
                if self.run(cmd.arg(&p)).is_err() {
                    let _ = self.run(Cmd::new("umount").arg("--lazy").arg(&p));
                }
            }
            Undo::Loop(dev) => {
                let _ = self.run(Cmd::new("losetup").args(["-d", &dev]));
            }
        }
        Ok(())
    }

    fn cleanup(&mut self) -> Result<()> {
        let mut first_err = None;
        while let Some(u) = self.undo.pop() {
            if let Err(e) = self.apply_undo(u)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;

    fn req() -> FedoraBuild {
        FedoraBuild {
            iso: PathBuf::from("/iso/Fedora-Workstation-Live-44-1.7.x86_64.iso"),
            out: PathBuf::from("/out/os.img"),
            work: PathBuf::from("/w"),
            lang: "en".into(),
            keyboard: None,
            kernel_args: vec![],
            out_device: false,
            rootless: false,
        }
    }

    fn fake_fedora_host() -> FakeHost {
        let mut h = FakeHost::default();
        h.file(
            "/proc/sys/kernel/random/uuid",
            "11111111-2222-4333-8444-555555555555\n",
        );
        h.file("/w/iso/LiveOS/squashfs.img", "");
        h.file("/w/layer/etc/os-release", "ID=fedora\nVERSION_ID=44\n");
        h.file("/w/root/boot/efi/EFI/BOOT/BOOTX64.EFI", "shim");
        h.file("/w/root/boot/efi/EFI/fedora/grubx64.efi", "grub");
        h.file(
            "/w/root/etc/default/grub",
            "GRUB_TIMEOUT=10\nGRUB_ENABLE_BLSCFG=true\nGRUB_CMDLINE_LINUX_DEFAULT=\"quiet rhgb\"\n",
        );
        h.file(
            "/w/root/boot/grub2/grub.cfg",
            "set root='hd0,gpt2'\nsearch --no-floppy --fs-uuid --set=root 1111-2222\nlinux /boot/vmlinuz-6.19 ${hitch_root}\n",
        );
        h.answer(
            "du -s --apparent-size --block-size=1",
            "6000000000\t/w/layer\n",
        );
        h.answer("du -s --inodes", "250000\t/w/layer\n");
        h.answer("losetup --find", "/dev/loop5\n");
        let root_str = Path::new("/w").join("root").display().to_string();
        h.answer(
            &format!("chroot {root_str} rpm -qa"),
            "kernel-core\nlivesys-scripts\nanaconda-live\ndracut-live\nshim-x64\n",
        );
        h.answer(
            &format!("chroot {root_str} ls -1 /usr/lib/modules"),
            "6.19.10-300.fc44.x86_64\n",
        );
        h
    }

    #[test]
    fn fedora_grub_default_disables_bls_and_adds_hitch_root() {
        let orig = "GRUB_TIMEOUT=10\nGRUB_ENABLE_BLSCFG=true\nGRUB_DISABLE_OS_PROBER=false\n";
        let out = fedora_grub_default(orig, &["console=ttyS0,115200".into()]);
        assert!(out.contains("GRUB_ENABLE_BLSCFG=false"));
        assert!(out.contains("GRUB_DISABLE_OS_PROBER=true"));
        assert!(!out.contains("GRUB_ENABLE_BLSCFG=true"));
        assert!(out.contains("console=ttyS0,115200 \\${hitch_root}"));
    }

    #[test]
    fn detects_erofs_magic_at_offset_1024() {
        let mut buf = vec![0u8; 1028];
        assert!(!is_erofs_header(&buf));
        buf[1024..1028].copy_from_slice(&[0xE2, 0xE1, 0xF5, 0xE0]);
        assert!(is_erofs_header(&buf));
    }

    #[test]
    fn builds_fedora_live_erofs_image_end_to_end() {
        let mut h = fake_fedora_host();
        let mut r = req();
        r.lang = "de_DE".into();
        r.keyboard = Some("de".into());
        r.kernel_args = vec!["console=ttyS0,115200".into()];

        let mut events = Vec::new();
        let built = build(&r, &mut h, &mut |e| events.push(e)).unwrap();
        assert!(built.size_bytes > 0);
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Step { .. })));

        // Mounted EROFS, removed live RPMs, rebuilt initramfs, ran grub2-mkconfig, enabled csum seed.
        assert!(h.ran.iter().any(|c| c.contains("mount -t erofs")));
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("dnf5 remove -y") && c.contains("livesys-scripts"))
        );
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("dracut --force --no-hostonly --kver 6.19.10-300.fc44.x86_64"))
        );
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
        assert!(h.ran.iter().any(|c| c.contains("setfiles -F")));

        // Language, keyboard, ESP stubs, and cleaned grub.cfg are all written.
        assert_eq!(
            h.read_to_string(Path::new("/w/root/etc/locale.conf"))
                .unwrap()
                .unwrap(),
            "LANG=de_DE.UTF-8\n"
        );
        assert!(
            h.read_to_string(Path::new("/w/root/etc/vconsole.conf"))
                .unwrap()
                .unwrap()
                .contains("KEYMAP=de")
        );
        assert!(
            h.read_to_string(Path::new("/w/root/boot/efi/EFI/BOOT/grub.cfg"))
                .unwrap()
                .unwrap()
                .contains("/boot/grub2")
        );
        assert!(
            h.read_to_string(Path::new("/w/root/boot/efi/EFI/fedora/grub.cfg"))
                .unwrap()
                .unwrap()
                .contains("/boot/grub2")
        );
        let grub_cfg = h
            .read_to_string(Path::new("/w/root/boot/grub2/grub.cfg"))
            .unwrap()
            .unwrap();
        assert!(!grub_cfg.contains("search --no-floppy --fs-uuid"));
        assert!(grub_cfg.contains("${hitch_root}"));
        assert!(
            h.read_to_string(Path::new(
                "/w/root/etc/dracut.conf.d/99-hitch-portable.conf"
            ))
            .unwrap()
            .unwrap()
            .contains("hostonly=\"no\"")
        );
        assert!(
            h.read_to_string(Path::new(
                "/w/root/etc/kernel/install.d/99-hitch-grub.install"
            ))
            .unwrap()
            .unwrap()
            .contains("grub2-mkconfig -o /boot/grub2/grub.cfg")
        );
    }

    #[test]
    fn refuses_bad_kernel_args_and_missing_liveos() {
        let mut h = fake_fedora_host();
        let mut r = req();
        r.kernel_args = vec!["bad arg; rm -rf /".into()];
        assert!(build(&r, &mut h, &mut |_| {}).is_err());

        let mut h2 = FakeHost::default();
        assert!(build(&req(), &mut h2, &mut |_| {}).is_err());
    }
}
