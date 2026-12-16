//! Build a portable Arch Linux or CachyOS disk image from Arch's official bootstrap tarball
//! (`archlinux-bootstrap-x86_64.tar.zst`).
//!
//! Why bootstrap + `pacstrap` inside the bootstrap chroot:
//! - Works identically on any Linux host (Ubuntu, Debian, Fedora, Arch, Alpine VM) without
//!   requiring `arch-install-scripts` or `pacman` on the host.
//! - Uses `systemd-boot` on the removable path (`EFI/BOOT/BOOTX64.EFI`) + a pacman hook
//!   (`/etc/pacman.d/hooks/95-hitch-kernel-sync.hook`) so future `pacman -Syu` kernel updates
//!   automatically sync `/boot/vmlinuz-*` and `/boot/initramfs-*.img` to the ESP.
//! - Strips `autodetect` from `/etc/mkinitcpio.conf` so initramfs stays portable across any PC.
//! - Supports both Arch Linux (`arch-linux`/KDE, `arch-gnome`, `arch-xfce`, `arch-minimal`) and
//!   CachyOS (`cachyos`/KDE, `cachyos-gnome`, `cachyos-xfce`, using `linux-cachyos` + CachyOS repos).

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use hitch_core::protocol::BuildEvent;

use crate::host::{Cmd, Host};
use crate::{rootless, togo};

const FIRSTBOOT_SH: &str = include_str!("../../../assets/firstboot/hitch-firstboot.sh");
const FIRSTBOOT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-firstboot.service");
const ACCOUNT_SH: &str = include_str!("../../../assets/firstboot/hitch-account.sh");
const ACCOUNT_UNIT: &str = include_str!("../../../assets/firstboot/hitch-account.service");

pub const STEPS: &[&str] = &[
    "Extracting bootstrap environment",
    "Creating the disk image",
    "Initializing pacman & mirrors",
    "Installing system packages",
    "Setting up for any PC",
    "Building portable initramfs",
    "Installing systemd-boot",
    "Adding the first-boot service",
    "Finishing the disk image",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    Kde,
    Gnome,
    Xfce,
    Cinnamon,
    Mate,
    Lxqt,
    Budgie,
    Cosmic,
    Sway,
    Hyprland,
    I3,
    Minimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchProfile {
    pub cachy: bool,
    pub desktop: Desktop,
}

impl ArchProfile {
    pub fn from_source(s: Option<&str>) -> Self {
        let raw = s.unwrap_or("arch-linux");
        let (cachy, rest) = if let Some(r) = raw.strip_prefix("cachyos") {
            (true, r.trim_start_matches('-'))
        } else if let Some(r) = raw.strip_prefix("arch") {
            (false, r.trim_start_matches('-'))
        } else {
            (false, raw)
        };
        let desktop = match rest {
            "gnome" => Desktop::Gnome,
            "xfce" => Desktop::Xfce,
            "cinnamon" => Desktop::Cinnamon,
            "mate" => Desktop::Mate,
            "lxqt" => Desktop::Lxqt,
            "budgie" => Desktop::Budgie,
            "cosmic" => Desktop::Cosmic,
            "sway" => Desktop::Sway,
            "hyprland" => Desktop::Hyprland,
            "i3" => Desktop::I3,
            "minimal" => Desktop::Minimal,
            _ => Desktop::Kde,
        };
        Self { cachy, desktop }
    }

    pub fn is_cachy(self) -> bool {
        self.cachy
    }

    pub fn title(self) -> &'static str {
        if self.cachy { "CachyOS" } else { "Arch Linux" }
    }

    pub fn efi_dir_name(self) -> &'static str {
        if self.cachy { "cachyos" } else { "arch" }
    }

    pub fn kernel_pkg(self) -> &'static str {
        if self.cachy { "linux-cachyos" } else { "linux" }
    }

    pub fn vmlinuz_name(self) -> &'static str {
        if self.cachy {
            "vmlinuz-linux-cachyos"
        } else {
            "vmlinuz-linux"
        }
    }

    pub fn initramfs_name(self) -> &'static str {
        if self.cachy {
            "initramfs-linux-cachyos.img"
        } else {
            "initramfs-linux.img"
        }
    }

    pub fn image_size_bytes(self) -> u64 {
        const GIB: u64 = 1 << 30;
        match self.desktop {
            Desktop::Minimal => 4 * GIB,
            Desktop::Xfce | Desktop::Lxqt | Desktop::Sway | Desktop::I3 => 8 * GIB,
            _ => 10 * GIB,
        }
    }

    pub fn display_manager(self) -> Option<&'static str> {
        match self.desktop {
            Desktop::Kde | Desktop::Lxqt | Desktop::Sway | Desktop::Hyprland => Some("sddm"),
            Desktop::Gnome => Some("gdm"),
            Desktop::Xfce | Desktop::Cinnamon | Desktop::Mate | Desktop::Budgie | Desktop::I3 => {
                Some("lightdm")
            }
            Desktop::Cosmic => Some("cosmic-greeter"),
            Desktop::Minimal => None,
        }
    }

    pub fn packages(self) -> Vec<&'static str> {
        let mut pkgs = vec![
            "base",
            self.kernel_pkg(),
            "linux-firmware",
            "networkmanager",
            "sudo",
            "openssh",
            "dosfstools",
            "efibootmgr",
            "e2fsprogs",
            "parted",
            "nano",
            "ca-certificates",
            "util-linux",
        ];
        if self.cachy {
            pkgs.extend(["cachyos-keyring", "cachyos-mirrorlist", "cachyos-settings"]);
        }
        let desktop_common = [
            "pipewire",
            "pipewire-pulse",
            "wireplumber",
            "mesa",
            "ttf-dejavu",
            "noto-fonts",
            "firefox",
        ];
        match self.desktop {
            Desktop::Minimal => {}
            Desktop::Kde => {
                pkgs.extend(["plasma-desktop", "sddm", "konsole", "dolphin", "kate"]);
                if self.cachy {
                    pkgs.push("cachyos-kde-settings");
                }
                pkgs.extend(desktop_common);
            }
            Desktop::Gnome => {
                pkgs.extend([
                    "gnome-shell",
                    "gnome-console",
                    "gnome-control-center",
                    "nautilus",
                    "gdm",
                ]);
                if self.cachy {
                    pkgs.push("cachyos-gnome-settings");
                }
                pkgs.extend(desktop_common);
            }
            Desktop::Xfce => {
                pkgs.extend([
                    "xfce4",
                    "xfce4-terminal",
                    "lightdm",
                    "lightdm-gtk-greeter",
                    "xorg-server",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::Cinnamon => {
                pkgs.extend([
                    "cinnamon",
                    "gnome-terminal",
                    "lightdm",
                    "lightdm-gtk-greeter",
                    "xorg-server",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::Mate => {
                pkgs.extend([
                    "mate",
                    "mate-terminal",
                    "lightdm",
                    "lightdm-gtk-greeter",
                    "xorg-server",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::Lxqt => {
                pkgs.extend(["lxqt", "qterminal", "sddm", "xorg-server", "openbox"]);
                pkgs.extend(desktop_common);
            }
            Desktop::Budgie => {
                pkgs.extend([
                    "budgie-desktop",
                    "gnome-terminal",
                    "lightdm",
                    "lightdm-gtk-greeter",
                    "xorg-server",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::Cosmic => {
                pkgs.extend([
                    "cosmic-session",
                    "cosmic-greeter",
                    "cosmic-term",
                    "cosmic-files",
                    "cosmic-settings",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::Sway => {
                pkgs.extend([
                    "sway", "swaybg", "swaylock", "waybar", "wofi", "foot", "sddm",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::Hyprland => {
                pkgs.extend([
                    "hyprland",
                    "waybar",
                    "wofi",
                    "kitty",
                    "xdg-desktop-portal-hyprland",
                    "sddm",
                ]);
                pkgs.extend(desktop_common);
            }
            Desktop::I3 => {
                pkgs.extend([
                    "i3-wm",
                    "i3status",
                    "dmenu",
                    "xterm",
                    "lightdm",
                    "lightdm-gtk-greeter",
                    "xorg-server",
                ]);
                pkgs.extend(desktop_common);
            }
        }
        pkgs
    }
}

#[derive(Debug, Clone)]
pub struct ArchBuild {
    /// Path to `archlinux-bootstrap-x86_64.tar.zst`.
    pub bootstrap: PathBuf,
    pub out: PathBuf,
    pub work: PathBuf,
    pub source: Option<String>,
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

pub fn build(
    req: &ArchBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    for a in &req.kernel_args {
        if !togo::valid_kernel_arg(a) {
            bail!("invalid kernel argument: {a:?}");
        }
    }
    let profile = ArchProfile::from_source(req.source.as_deref());
    let mut cx = Ctx {
        host,
        emit,
        step: 0,
        undo: Undo::default(),
    };
    let result = build_inner(req, profile, &mut cx);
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

fn build_inner(req: &ArchBuild, profile: ArchProfile, cx: &mut Ctx) -> Result<Built> {
    let bs_parent = req.work.join("bootstrap");
    let bs_root = bs_parent.join("root.x86_64");
    let target_mnt = bs_root.join("mnt");

    // 1. Extracting bootstrap environment
    cx.next_step();
    cx.host.create_dir_all(&bs_parent)?;
    cx.run(Cmd::new("sh").args([
        "-c",
        "zstd -dc < \"$1\" | tar -xf - -C \"$2\"",
        "sh",
        &s(&req.bootstrap),
        &s(&bs_parent),
    ]))?;
    if !cx.host.exists(&bs_root.join("usr/bin/pacstrap")) {
        bail!("archive does not contain Arch Linux bootstrap root.x86_64/usr/bin/pacstrap");
    }

    // 2. Creating the disk image
    cx.next_step();
    let size = profile.image_size_bytes();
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
        "-U",
        &fs_uuid,
        &root_part,
    ]))?;

    // 3. Initializing pacman & mirrors inside bootstrap
    cx.next_step();
    // Bind-mount bs_root onto itself so pacstrap treats it as a mountpoint.
    cx.mount(&["--bind", &s(&bs_root)], &bs_root)?;
    cx.mount(&[&root_part], &target_mnt)?;
    cx.host.create_dir_all(&target_mnt.join("boot/efi"))?;
    cx.mount(&[&esp_part], &target_mnt.join("boot/efi"))?;
    cx.mount_api(&["--bind", "/dev"], &bs_root.join("dev"))?;
    cx.mount_api(&["--bind", "/dev/pts"], &bs_root.join("dev/pts"))?;
    cx.mount_api(&["-t", "proc", "proc"], &bs_root.join("proc"))?;
    cx.mount_api(&["-t", "sysfs", "sysfs"], &bs_root.join("sys"))?;
    cx.mount_api(&["-t", "tmpfs", "tmpfs"], &bs_root.join("run"))?;

    if let Some(resolv) = cx.host.read_to_string(Path::new("/etc/resolv.conf"))? {
        cx.host
            .write_file(&bs_root.join("etc/resolv.conf"), &resolv, 0o644)?;
    }
    cx.host.write_file(
        &bs_root.join("etc/pacman.d/mirrorlist"),
        "Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch\n\
         Server = https://mirrors.kernel.org/archlinux/$repo/os/$arch\n",
        0o644,
    )?;

    // Enable ParallelDownloads and disable CheckSpace inside chroot.
    if let Some(pconf) = cx.host.read_to_string(&bs_root.join("etc/pacman.conf"))? {
        let updated = pconf
            .replace("#ParallelDownloads = 5", "ParallelDownloads = 5")
            .replace("CheckSpace", "#CheckSpace");
        cx.host
            .write_file(&bs_root.join("etc/pacman.conf"), &updated, 0o644)?;
    }

    cx.run(chroot(&bs_root, &["pacman-key", "--init"]))?;
    cx.run(chroot(&bs_root, &["pacman-key", "--populate", "archlinux"]))?;

    if profile.is_cachy() {
        cx.log("configuring CachyOS repository and signing key");
        cx.run(chroot(
            &bs_root,
            &[
                "sh",
                "-c",
                "pacman-key --recv-keys F3B607488DB35A47 --keyserver keyserver.ubuntu.com \
                 && pacman-key --lsign-key F3B607488DB35A47",
            ],
        ))?;
        cx.run(chroot(
            &bs_root,
            &[
                "sh",
                "-c",
                "base=https://mirror.cachyos.org/repo/x86_64/cachyos; \
                 idx=$(curl -fsSL \"$base/\"); \
                 kr=$(printf '%s' \"$idx\" | grep -oE 'cachyos-keyring-[^\"]+\\.pkg\\.tar\\.zst' | head -n1); \
                 ml=$(printf '%s' \"$idx\" | grep -oE 'cachyos-mirrorlist-[^\"]+\\.pkg\\.tar\\.zst' | head -n1); \
                 pacman -U --noconfirm \"$base/$kr\" \"$base/$ml\"",
            ],
        ))?;
        let pconf = cx
            .host
            .read_to_string(&bs_root.join("etc/pacman.conf"))?
            .unwrap_or_default();
        let with_cachy = inject_cachyos_repo(&pconf);
        cx.host
            .write_file(&bs_root.join("etc/pacman.conf"), &with_cachy, 0o644)?;
    }

    // 4. Installing system packages
    cx.next_step();
    let pkgs = profile.packages();
    let mut pacstrap_args = vec!["pacstrap", "-K", "/mnt"];
    pacstrap_args.extend(pkgs.iter().copied());
    cx.run(chroot(&bs_root, &pacstrap_args))?;

    // Mount API filesystems onto the installed target so `pacman-key`,
    // `locale-gen`, and `mkinitcpio -P` see `/proc`, `/sys`, `/dev`, `/run`.
    cx.mount_api(&["--bind", "/dev"], &target_mnt.join("dev"))?;
    cx.mount_api(&["--bind", "/dev/pts"], &target_mnt.join("dev/pts"))?;
    cx.mount_api(&["-t", "proc", "proc"], &target_mnt.join("proc"))?;
    cx.mount_api(&["-t", "sysfs", "sysfs"], &target_mnt.join("sys"))?;
    cx.mount_api(&["-t", "tmpfs", "tmpfs"], &target_mnt.join("run"))?;

    if profile.is_cachy() {
        // Persist CachyOS repo config into the installed system so `pacman -Syu` keeps working.
        if let Some(pconf) = cx.host.read_to_string(&bs_root.join("etc/pacman.conf"))? {
            cx.host
                .write_file(&target_mnt.join("etc/pacman.conf"), &pconf, 0o644)?;
        }
        if let Some(ml) = cx
            .host
            .read_to_string(&bs_root.join("etc/pacman.d/cachyos-mirrorlist"))?
        {
            cx.host.write_file(
                &target_mnt.join("etc/pacman.d/cachyos-mirrorlist"),
                &ml,
                0o644,
            )?;
        }
        let _ = cx.run(chroot(
            &target_mnt,
            &[
                "sh",
                "-c",
                "pacman-key --populate archlinux cachyos || true",
            ],
        ));
    }

    // 5. Setting up for any PC
    cx.next_step();
    cx.host
        .write_file(&target_mnt.join("etc/fstab"), &togo::fstab(), 0o644)?;
    cx.host
        .write_file(&target_mnt.join("etc/hostname"), "hitch\n", 0o644)?;
    cx.host
        .write_file(&target_mnt.join("etc/machine-id"), "", 0o444)?;
    let _ = cx
        .host
        .remove_file(&target_mnt.join("var/lib/dbus/machine-id"));
    cx.host.create_dir_all(&target_mnt.join("etc/sudoers.d"))?;
    cx.host.write_file(
        &target_mnt.join("etc/sudoers.d/10-wheel"),
        "%wheel ALL=(ALL:ALL) ALL\n",
        0o440,
    )?;

    configure_language(cx, &target_mnt, &req.lang, req.keyboard.as_deref())?;

    // Enable NetworkManager and display manager via systemd symlinks.
    cx.host
        .create_dir_all(&target_mnt.join("etc/systemd/system/multi-user.target.wants"))?;
    cx.host.symlink(
        "/usr/lib/systemd/system/NetworkManager.service",
        &target_mnt.join("etc/systemd/system/multi-user.target.wants/NetworkManager.service"),
    )?;
    if let Some(dm) = profile.display_manager() {
        cx.host.symlink(
            &format!("/usr/lib/systemd/system/{dm}.service"),
            &target_mnt.join("etc/systemd/system/display-manager.service"),
        )?;
    }

    // 6. Building portable initramfs (without `autodetect` so it boots on any PC)
    cx.next_step();
    let mk_path = target_mnt.join("etc/mkinitcpio.conf");
    let mk_conf = cx.host.read_to_string(&mk_path)?.unwrap_or_default();
    cx.host
        .write_file(&mk_path, &portable_mkinitcpio_conf(&mk_conf), 0o644)?;
    cx.run(chroot(&target_mnt, &["mkinitcpio", "-P"]))?;

    // 7. Installing systemd-boot (removable UEFI path, no NVRAM)
    cx.next_step();
    cx.log("this system has no signed bootloader: PCs need Secure Boot off to start it");
    install_systemd_boot(cx, &target_mnt, profile, &fs_uuid, &req.kernel_args)?;

    // 8. Adding the first-boot service
    cx.next_step();
    install_firstboot(cx, &target_mnt)?;

    // 9. Finishing the disk image
    cx.next_step();
    let _ = cx.run(chroot(
        &target_mnt,
        &["sh", "-c", "rm -rf /var/cache/pacman/pkg/*"],
    ));
    // `pacstrap -K` and `pacman-key` leave background `gpg-agent`/`dirmngr`
    // daemons holding open sockets inside `target_mnt` and `bs_root`. Stop
    // them before unmounting so `umount` and `e2fsck` see a clean filesystem.
    let _ = cx.run(chroot(
        &target_mnt,
        &[
            "gpgconf",
            "--homedir",
            "/etc/pacman.d/gnupg",
            "--kill",
            "all",
        ],
    ));
    let _ = cx.run(chroot(
        &bs_root,
        &[
            "gpgconf",
            "--homedir",
            "/etc/pacman.d/gnupg",
            "--kill",
            "all",
        ],
    ));
    let _ = cx.run(Cmd::new("sh").args([
        "-c",
        "for sig in TERM KILL; do \
           found=0; \
           for p in /proc/[0-9]*; do \
             pid=${p#/proc/}; \
             [ \"$pid\" -le 1 ] && continue; \
             [ \"$pid\" = \"$$\" ] && continue; \
             r=$(readlink \"$p/root\" 2>/dev/null || true); \
             case \"$r\" in \"$1\"*) kill -$sig \"$pid\" 2>/dev/null && found=1 || true ;; esac; \
           done; \
           [ \"$found\" = 0 ] && break; \
           sleep 0.5; \
         done; sync",
        "sh",
        &s(&bs_parent),
    ]));
    let keep_loop = cx
        .undo
        .actions
        .iter()
        .position(|(c, _)| c.program == "losetup")
        .map(|i| i + 1)
        .unwrap_or(0);
    cx.undo.unwind_to(keep_loop, cx.host, cx.emit, true)?;
    cx.run(Cmd::new("tune2fs").args(["-O", "metadata_csum_seed", &root_part]))?;
    cx.run(Cmd::new("e2fsck").args(["-fn", &root_part]))?;
    cx.undo.unwind_to(0, cx.host, cx.emit, true)?;

    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system: profile.title().to_string(),
    })
}

fn configure_language(cx: &mut Ctx, root: &Path, lang: &str, keyboard: Option<&str>) -> Result<()> {
    let locale = if let Some(full) = hitch_core::lang::full_locale(lang) {
        format!("{full}.UTF-8")
    } else if lang.contains('_') {
        format!("{lang}.UTF-8")
    } else {
        "en_US.UTF-8".to_string()
    };
    let gen_path = root.join("etc/locale.gen");
    let mut gen_text = cx.host.read_to_string(&gen_path)?.unwrap_or_default();
    let want_line = format!("{locale} UTF-8");
    if !gen_text.lines().any(|l| l.trim() == want_line) {
        gen_text.push_str(&format!("\n{want_line}\n"));
    }
    if locale != "en_US.UTF-8" && !gen_text.lines().any(|l| l.trim() == "en_US.UTF-8 UTF-8") {
        gen_text.push_str("en_US.UTF-8 UTF-8\n");
    }
    cx.host.write_file(&gen_path, &gen_text, 0o644)?;
    cx.run(chroot(root, &["locale-gen"]))?;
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

fn install_systemd_boot(
    cx: &mut Ctx,
    root: &Path,
    profile: ArchProfile,
    fs_uuid: &str,
    kernel_args: &[String],
) -> Result<()> {
    let sd_efi = root.join("usr/lib/systemd/boot/efi/systemd-bootx64.efi");
    if !cx.host.exists(&sd_efi) {
        bail!("missing /usr/lib/systemd/boot/efi/systemd-bootx64.efi");
    }

    let esp = root.join("boot/efi");
    let boot_dir = esp.join("EFI/BOOT");
    let sd_dir = esp.join("EFI/systemd");
    let dir_name = profile.efi_dir_name();
    let kernel_dir = esp.join(format!("EFI/{dir_name}"));
    let loader_dir = esp.join("loader");
    let entries_dir = loader_dir.join("entries");
    for d in [&boot_dir, &sd_dir, &kernel_dir, &loader_dir, &entries_dir] {
        cx.host.create_dir_all(d)?;
    }

    cx.run(Cmd::new("cp").args([&s(&sd_efi), &s(&boot_dir.join("BOOTX64.EFI"))]))?;
    cx.run(Cmd::new("cp").args([&s(&sd_efi), &s(&sd_dir.join("systemd-bootx64.efi"))]))?;

    let vmlinuz = profile.vmlinuz_name();
    let initramfs = profile.initramfs_name();
    cx.run(Cmd::new("cp").args([
        &s(&root.join("boot").join(vmlinuz)),
        &s(&kernel_dir.join(vmlinuz)),
    ]))?;
    cx.run(Cmd::new("cp").args([
        &s(&root.join("boot").join(initramfs)),
        &s(&kernel_dir.join(initramfs)),
    ]))?;

    let mut extra = String::new();
    for a in kernel_args {
        extra.push(' ');
        extra.push_str(a);
    }

    cx.host.write_file(
        &loader_dir.join("loader.conf"),
        &format!("default {dir_name}\ntimeout 2\nconsole-mode max\n"),
        0o644,
    )?;
    cx.host.write_file(
        &entries_dir.join(format!("{dir_name}.conf")),
        &format!(
            "title {}\n\
             linux /EFI/{dir_name}/{vmlinuz}\n\
             initrd /EFI/{dir_name}/{initramfs}\n\
             options root=UUID={fs_uuid} rw quiet{extra}\n",
            profile.title()
        ),
        0o644,
    )?;

    // Pacman hook: keep /boot/efi/EFI/<dir_name> synced whenever the kernel updates.
    cx.host.create_dir_all(&root.join("etc/pacman.d/hooks"))?;
    cx.host.write_file(
        &root.join("etc/pacman.d/hooks/95-hitch-kernel-sync.hook"),
        &format!(
            "[Trigger]\n\
             Type = Path\n\
             Operation = Install\n\
             Operation = Upgrade\n\
             Target = usr/lib/modules/*/vmlinuz\n\
             Target = boot/{initramfs}\n\
             \n\
             [Action]\n\
             Description = Syncing kernel and initramfs to Hitch EFI partition...\n\
             When = PostTransaction\n\
             Exec = /bin/sh -c 'cp -f /boot/{vmlinuz} /boot/{initramfs} /boot/efi/EFI/{dir_name}/ 2>/dev/null || true'\n"
        ),
        0o644,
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
    Ok(())
}

/// Remove `autodetect` from `HOOKS=(...)` in `/etc/mkinitcpio.conf` so the initramfs includes
/// drivers for any PC's USB/NVMe/SATA controller.
pub fn portable_mkinitcpio_conf(existing: &str) -> String {
    let mut out = String::new();
    let mut saw_hooks = false;
    for line in existing.lines() {
        if line.trim_start().starts_with("HOOKS=") {
            saw_hooks = true;
            let cleaned = line
                .replace(" autodetect ", " ")
                .replace("(autodetect ", "(")
                .replace(" autodetect)", ")");
            out.push_str(&cleaned);
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !saw_hooks {
        out.push_str("HOOKS=(base udev microcode modconf kms keyboard keymap consolefont block filesystems fsck)\n");
    }
    out
}

/// Insert `[cachyos]` right before `[core]` in `/etc/pacman.conf`.
pub fn inject_cachyos_repo(pacman_conf: &str) -> String {
    if pacman_conf.contains("[cachyos]") {
        return pacman_conf.to_string();
    }
    let block = "[cachyos]\nInclude = /etc/pacman.d/cachyos-mirrorlist\n\n[core]";
    if pacman_conf.contains("[core]") {
        pacman_conf.replacen("[core]", block, 1)
    } else {
        format!("{pacman_conf}\n[cachyos]\nInclude = /etc/pacman.d/cachyos-mirrorlist\n")
    }
}

fn new_uuid(cx: &mut Ctx) -> Result<String> {
    let u = cx
        .host
        .read_to_string(Path::new("/proc/sys/kernel/random/uuid"))?
        .unwrap_or_default();
    rootless::check_uuid(&u)
}

fn chroot(root: &Path, args: &[&str]) -> Cmd {
    Cmd::new("chroot").arg(s(root)).args(args).env(
        "PATH",
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    )
}

fn s(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;

    #[test]
    fn portable_mkinitcpio_drops_autodetect() {
        let orig = "HOOKS=(base udev autodetect microcode modconf block filesystems fsck)\n";
        let out = portable_mkinitcpio_conf(orig);
        assert!(!out.contains("autodetect"));
        assert!(out.contains("base udev microcode"));
    }

    #[test]
    fn inject_cachyos_places_repo_before_core() {
        let orig = "[options]\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n";
        let out = inject_cachyos_repo(orig);
        assert!(out.find("[cachyos]").unwrap() < out.find("[core]").unwrap());
    }

    #[test]
    fn builds_arch_and_cachyos_end_to_end() {
        for (src, expect_kernel, expect_efi) in [
            ("arch-linux", "linux", "EFI/arch/vmlinuz-linux"),
            (
                "cachyos",
                "linux-cachyos",
                "EFI/cachyos/vmlinuz-linux-cachyos",
            ),
        ] {
            let mut h = FakeHost::default();
            h.files.insert(
                "/w/bootstrap/root.x86_64/usr/bin/pacstrap".into(),
                String::new(),
            );
            h.files.insert(
                "/w/bootstrap/root.x86_64/etc/pacman.conf".into(),
                "[options]\n#ParallelDownloads = 5\nCheckSpace\n[core]\n".into(),
            );
            h.files.insert(
                "/w/bootstrap/root.x86_64/mnt/usr/lib/systemd/boot/efi/systemd-bootx64.efi".into(),
                String::new(),
            );
            h.files.insert(
                "/w/bootstrap/root.x86_64/mnt/etc/mkinitcpio.conf".into(),
                "HOOKS=(base udev autodetect block filesystems)\n".into(),
            );
            h.files.insert(
                "/proc/sys/kernel/random/uuid".into(),
                "33333333-4444-4555-8666-777777777777\n".into(),
            );
            h.outputs.push((
                "losetup --find --show --partscan /out/os.img".into(),
                "/dev/loop6\n".into(),
            ));

            let req = ArchBuild {
                bootstrap: PathBuf::from("/isos/archlinux-bootstrap-x86_64.tar.zst"),
                out: PathBuf::from("/out/os.img"),
                work: PathBuf::from("/w"),
                source: Some(src.into()),
                lang: "de_DE".into(),
                keyboard: Some("de".into()),
                kernel_args: vec!["console=ttyS0,115200".into()],
                out_device: false,
            };
            let built = build(&req, &mut h, &mut |_| {}).unwrap();
            assert!(built.size_bytes > 0);
            assert!(
                h.ran
                    .iter()
                    .any(|c| c.contains("pacstrap -K /mnt") && c.contains(expect_kernel))
            );
            assert!(h.ran.iter().any(|c| c.contains(expect_efi)));
            assert!(h.ran.iter().any(|c| c.contains("mkinitcpio -P")));
            assert!(
                h.ran
                    .iter()
                    .any(|c| c.contains("tune2fs -O metadata_csum_seed /dev/loop6p2"))
            );
        }
    }
}
