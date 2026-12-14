//! Build a portable `os.img` from a Debian Live ISO (Debian, Kali Linux, LMDE) using
//! `live/filesystem.squashfs`, natively on a Linux host (root or rootless user namespace).
//!
//! Shares the core image-building pipeline in [`crate::ubuntu`] while handling Debian Live's
//! own layout and conventions:
//! - `live/filesystem.squashfs` (and optional `live/filesystem.manifest-remove` on derivatives
//!   such as LMDE) instead of `casper/`;
//! - Debian live/installer packages (`live-boot*`, `live-config*`, `live-tools`, `live-task-*`,
//!   `calamares*`, `live-installer`);
//! - stripping `file:/run/live/medium` / `cdrom:` entries from `/etc/apt/sources.list`;
//! - Debian's `/etc/locale.gen` + `locale-gen` (which takes no positional locale arguments);
//! - `--bootloader-id=debian` alongside `--removable --no-nvram`.

use crate::host::Host;
use crate::ubuntu::{self, Built, LiveKind, UbuntuBuild};
use anyhow::Result;
use hitch_core::protocol::BuildEvent;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Packages belonging to a Debian Live session or its installer, purged when present.
pub const LIVE_ONLY_PACKAGES: &[&str] = &[
    "live-boot",
    "live-boot-doc",
    "live-boot-initramfs-tools",
    "live-config",
    "live-config-doc",
    "live-config-systemd",
    "live-config-sysvinit",
    "live-tools",
    "live-task-base",
    "live-task-recommended",
    "live-task-localisation",
    "live-task-localisation-desktop",
    "live-task-standard",
    "live-task-gnome",
    "live-task-kde",
    "live-task-xfce",
    "live-task-lxde",
    "live-task-lxqt",
    "live-task-mate",
    "live-task-cinnamon",
    "calamares",
    "calamares-settings-debian",
    "calamares-settings-kali",
    "live-installer",
];

#[derive(Debug, Clone)]
pub struct DebianBuild {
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
    /// Build inside a user namespace without root: no loop devices, no squashfs/ext4 mounts.
    pub rootless: bool,
}

/// Build the image from a Debian Live ISO. On failure everything is unmounted and the partial
/// image is removed.
pub fn build(
    req: &DebianBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    let inner = UbuntuBuild {
        iso: req.iso.clone(),
        out: req.out.clone(),
        work: req.work.clone(),
        source: None,
        lang: req.lang.clone(),
        keyboard: req.keyboard.clone(),
        kernel_args: req.kernel_args.clone(),
        out_device: req.out_device,
        rootless: req.rootless,
    };
    ubuntu::build_with_kind(&inner, LiveKind::DebianLive, host, emit)
}

/// Remove install-medium apt source lines (`file:/run/live/medium`, `file:/cdrom`, `cdrom:`)
/// from a `sources.list` file. Returns the updated text and how many lines were removed.
pub fn strip_live_apt_sources(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut removed = 0;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let is_live = !trimmed.starts_with('#')
            && (trimmed.contains("file:/run/live/medium")
                || trimmed.contains("file:///run/live/medium")
                || trimmed.contains("file:/cdrom")
                || trimmed.contains("file:///cdrom")
                || trimmed.contains("cdrom:"));
        if is_live {
            removed += 1;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, removed)
}

/// Ensure `utf8_locale` (e.g. `de_DE.UTF-8`) is enabled in Debian's `/etc/locale.gen`.
/// Uncomments a matching `# <locale> UTF-8` line if present, keeps it if already enabled,
/// or appends `<locale> UTF-8`.
pub fn enable_locale_in_gen(text: &str, utf8_locale: &str) -> String {
    let target = format!("{utf8_locale} UTF-8");
    let mut out = String::with_capacity(text.len() + target.len() + 1);
    let mut found = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == target {
            found = true;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#')
            && rest.trim() == target
        {
            found = true;
            out.push_str(&target);
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !found {
        out.push_str(&target);
        out.push('\n');
    }
    out
}

/// Optional localisation packages to add on Debian Live for `locale` (`de_DE`).
/// Unlike Ubuntu, Debian does not use `language-pack-*` packages (translations ship in the
/// packages themselves and `locales`/`locales-all` provide locales), so only app l10n packs
/// for installed apps are requested.
pub fn language_packs_wanted(locale: &str, installed: &BTreeSet<String>) -> Vec<String> {
    let code = hitch_core::lang::pack_code(locale);
    if code == "en" {
        return Vec::new();
    }
    let region = locale.to_lowercase().replace('_', "-");
    let has = |prefix: &str| installed.iter().any(|p| p.starts_with(prefix));
    let mut v = Vec::new();
    if has("firefox-esr") {
        v.push(format!("firefox-esr-l10n-{code}"));
        if region != code {
            v.push(format!("firefox-esr-l10n-{region}"));
        }
    }
    if has("libreoffice-core") {
        for f in ["libreoffice-l10n-", "libreoffice-help-"] {
            v.push(format!("{f}{code}"));
            if region != code {
                v.push(format!("{f}{region}"));
            }
        }
    }
    v.dedup();
    v.retain(|p| !installed.contains(p));
    v
}

/// GNOME Initial Setup vendor file for Debian Live (upstream page ids only, no Ubuntu pages).
pub fn gnome_initial_setup_vendor_conf() -> &'static str {
    "# Written by Hitch.\n\
     [pages]\n\
     skip=language\n\
     existing_user_only=privacy\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;
    use crate::togo;

    fn req() -> DebianBuild {
        DebianBuild {
            iso: "/isos/debian-live-13.8.0-amd64-gnome.iso".into(),
            out: "/out/os.img".into(),
            work: "/w".into(),
            lang: "en".into(),
            keyboard: None,
            kernel_args: vec![],
            out_device: false,
            rootless: false,
        }
    }

    fn debian_host() -> FakeHost {
        let mut h = FakeHost::default();
        h.answer(
            "chroot /w/root dpkg-query --showformat=${Version} --show grub-common",
            "2.12-9+deb13u4",
        );
        h.dir("/w/iso", &[".disk", "EFI", "boot", "dists", "live", "pool"]);
        h.dir(
            "/w/iso/live",
            &[
                "filesystem.packages",
                "filesystem.squashfs",
                "initrd.img",
                "initrd.img-6.12.117+deb13-amd64",
                "vmlinuz",
                "vmlinuz-6.12.117+deb13-amd64",
            ],
        );
        h.dir("/w/iso/dists", &["stable", "testing", "trixie", "unstable"]);
        h.dir(
            "/w/iso/dists/trixie",
            &["Release", "main", "non-free-firmware"],
        );
        h.dir("/w/iso/pool", &["main"]);
        h.file(
            "/w/iso/.disk/info",
            "Official Debian GNU/Linux Live 13.8.0 gnome 2026-11-21T09:15:44Z\n",
        );
        h.dir(
            "/w/root/boot",
            &[
                "System.map-6.12.117+deb13-amd64",
                "config-6.12.117+deb13-amd64",
                "initrd.img-6.12.117+deb13-amd64",
                "vmlinuz-6.12.117+deb13-amd64",
            ],
        );
        h.dir("/w/root/etc/ssh", &["ssh_config", "ssh_host_ed25519_key"]);
        h.file("/w/root/etc/ssh/ssh_host_ed25519_key", "secret");
        h.file("/w/root/etc/live/config.conf", "LIVE=1\n");
        h.file(
            "/w/root/etc/apt/sources.list",
            "deb [trusted=yes] file:/run/live/medium trixie main non-free-firmware\n\
             deb http://deb.debian.org/debian/ trixie main non-free-firmware\n\
             deb-src http://deb.debian.org/debian/ trixie main non-free-firmware\n",
        );
        h.file("/w/root/usr/libexec/gnome-initial-setup", "");
        h.file("/w/root/usr/sbin/locale-gen", "");
        h.file(
            "/w/root/etc/locale.gen",
            "# en_US.UTF-8 UTF-8\n# de_DE.UTF-8 UTF-8\n",
        );
        h.dir(
            "/w/root/var/lib/apt/lists",
            &["_media_hitch-iso_dists_trixie_Release", "lock"],
        );
        h.file(
            "/w/root/var/lib/apt/lists/_media_hitch-iso_dists_trixie_Release",
            "x",
        );
        h.file("/w/root/boot/efi/EFI/BOOT/BOOTX64.EFI", "shim");
        h.file(
            "/w/root/boot/grub/grub.cfg",
            "set root='hd0,gpt2'\n\
             search --no-floppy --fs-uuid --set=root abc\n\
             linux /boot/vmlinuz-6.12.117+deb13-amd64 root=UUID=abc ro ${hitch_root}\n",
        );
        h.answer("du -s --inodes", "250000\t/w/layers/0\n");
        h.answer("du ", "7516192768\t/w/layers/0\n");
        h.answer("losetup --find", "/dev/loop5\n");
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash yes required\n\
             ii  calamares no optional\n\
             ii  calamares-settings-debian no optional\n\
             ii  grub-common no optional\n\
             ii  linux-image-6.12.117+deb13-amd64 no optional\n\
             ii  live-boot no optional\n\
             ii  live-config-systemd no optional\n\
             ii  live-task-gnome no optional\n\
             ii  live-tools no optional\n",
        );
        h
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
    fn strips_live_medium_lines_from_sources_list() {
        let src = "\
# Debian live medium
deb [trusted=yes] file:/run/live/medium trixie main non-free-firmware
deb http://deb.debian.org/debian/ trixie main non-free-firmware
deb-src http://deb.debian.org/debian/ trixie main non-free-firmware
deb cdrom:[Debian GNU/Linux 13.8.0]/ trixie main
# deb file:/cdrom trixie main
";
        let (clean, removed) = strip_live_apt_sources(src);
        assert_eq!(removed, 2);
        assert!(!clean.contains("file:/run/live/medium"));
        assert!(!clean.contains("deb cdrom:"));
        assert!(clean.contains("deb http://deb.debian.org/debian/ trixie main non-free-firmware"));
        assert!(clean.contains("# deb file:/cdrom trixie main"));
    }

    #[test]
    fn enables_locale_in_debian_locale_gen() {
        let locale_gen = "# en_US.UTF-8 UTF-8\n# de_DE.UTF-8 UTF-8\n# fr_FR.UTF-8 UTF-8\n";
        let out = enable_locale_in_gen(locale_gen, "de_DE.UTF-8");
        assert!(out.contains("\nde_DE.UTF-8 UTF-8\n"));
        assert!(out.contains("# en_US.UTF-8 UTF-8\n"));
        // Idempotent when already uncommented.
        assert_eq!(enable_locale_in_gen(&out, "de_DE.UTF-8"), out);
        // Appends when absent.
        let added = enable_locale_in_gen("# en_US.UTF-8 UTF-8\n", "ja_JP.UTF-8");
        assert!(added.ends_with("ja_JP.UTF-8 UTF-8\n"));
    }

    #[test]
    fn debian_language_packs_skip_ubuntu_pack_names() {
        let installed: BTreeSet<String> = ["firefox-esr", "libreoffice-core"]
            .into_iter()
            .map(String::from)
            .collect();
        let wanted = language_packs_wanted("pt_BR", &installed);
        assert!(!wanted.iter().any(|p| p.starts_with("language-pack-")));
        assert_eq!(
            wanted,
            [
                "firefox-esr-l10n-pt",
                "firefox-esr-l10n-pt-br",
                "libreoffice-l10n-pt",
                "libreoffice-l10n-pt-br",
                "libreoffice-help-pt",
                "libreoffice-help-pt-br",
            ]
        );
        assert!(language_packs_wanted("en_US", &installed).is_empty());
    }

    #[test]
    fn builds_a_debian_live_13_gnome_iso() {
        let mut h = debian_host();
        let mut events = Vec::new();
        let built = build(&req(), &mut h, &mut |e| events.push(e)).unwrap();
        assert_eq!(
            built.system,
            "Official Debian GNU/Linux Live 13.8.0 gnome 2026-11-21T09:15:44Z"
        );
        assert_eq!(built.size_bytes, togo::image_size_bytes(7516192768));

        // Mounts live/filesystem.squashfs directly without overlayfs.
        assert!(h.ran.contains(
            &"mount -t squashfs -o loop,ro /w/iso/live/filesystem.squashfs /w/layers/0".into()
        ));
        assert!(!h.ran.iter().any(|l| l.contains("overlay")));

        // Purges Debian Live and Calamares packages.
        let purge = h
            .ran
            .iter()
            .find(|l| l.starts_with("chroot /w/root apt-get -y purge "))
            .expect("live packages purged");
        for pkg in [
            "calamares",
            "calamares-settings-debian",
            "live-boot",
            "live-config-systemd",
            "live-task-gnome",
            "live-tools",
        ] {
            assert!(purge.contains(pkg), "missing {pkg} in `{purge}`");
        }
        assert!(!h.files.contains_key("/w/root/etc/live/config.conf"));

        // Strips file:/run/live/medium from /etc/apt/sources.list.
        let sources = &h.files["/w/root/etc/apt/sources.list"];
        assert!(!sources.contains("file:/run/live/medium"));
        assert!(sources.contains("http://deb.debian.org/debian/"));

        // Writes Debian's GNOME Initial Setup vendor.conf (no Ubuntu-only pages).
        let vendor = &h.files["/w/root/etc/gnome-initial-setup/vendor.conf"];
        assert!(vendor.contains("skip=language\n"));
        assert!(vendor.contains("existing_user_only=privacy\n"));
        assert!(!vendor.contains("ubuntu_pro"));

        // Uses unsigned ISO pool (dists/trixie has no Release.gpg) to install signed boot pkgs.
        let list = h
            .written
            .iter()
            .find(|(p, _)| p == "/w/root/etc/apt/hitch-iso.list")
            .expect("ISO source written");
        assert_eq!(
            list.1,
            "deb [check-date=no trusted=yes] file:/media/hitch-iso trixie main non-free-firmware\n"
        );
        assert!(h.ran.iter().any(|l| {
            l.ends_with("install -y --no-install-recommends grub-efi-amd64-signed shim-signed")
        }));

        // Debian locale-gen takes no arguments; /etc/locale.gen is updated first.
        assert!(h.files["/w/root/etc/locale.gen"].contains("en_US.UTF-8 UTF-8\n"));
        assert!(h.ran.contains(&"chroot /w/root locale-gen".into()));
        assert!(
            !h.ran
                .iter()
                .any(|l| l.starts_with("chroot /w/root locale-gen "))
        );
        assert!(
            h.ran
                .contains(&"chroot /w/root update-locale LANG=en_US.UTF-8".into())
        );

        // Uses --bootloader-id=debian alongside --removable --no-nvram --uefi-secure-boot.
        assert!(
            h.ran.contains(
                &"chroot /w/root grub-install --target=x86_64-efi --efi-directory=/boot/efi \
              --uefi-secure-boot --no-nvram --bootloader-id=debian"
                    .into()
            )
        );
        assert!(
            h.ran.contains(
                &"chroot /w/root grub-install --target=x86_64-efi --efi-directory=/boot/efi \
              --uefi-secure-boot --no-nvram --removable"
                    .into()
            )
        );

        // GRUB 2.12 enables metadata_csum_seed and strips hardcoded root searches.
        assert!(
            h.ran
                .contains(&"tune2fs -O metadata_csum_seed /dev/loop5p2".into())
        );
        assert!(!h.files["/w/root/boot/grub/grub.cfg"].contains("search "));
        mounts_balanced(&h);
    }

    #[test]
    fn rootless_debian_live_build() {
        let mut h = debian_host();
        h.iso_layers = vec![crate::iso::Layer {
            path: "live/filesystem.squashfs".into(),
            offset: Some(8192),
            size: 3_000_000_000,
        }];
        h.file(
            "/proc/sys/kernel/random/uuid",
            "11223344-5566-7788-99aa-bbccddeeff00\n",
        );
        h.answer(
            "sgdisk -i 1",
            "First sector: 2048 (at 1024.0 KiB)\nLast sector: 1050623 (at 513.0 MiB)\n",
        );
        h.answer(
            "sgdisk -i 2",
            "First sector: 1050624 (at 513.0 MiB)\nLast sector: 20971486 (at 10.0 GiB)\n",
        );
        let mut r = req();
        r.rootless = true;
        build(&r, &mut h, &mut |_| {}).unwrap();

        assert!(
            h.ran
                .iter()
                .any(|l| l.starts_with("extract_iso /isos/debian-live-13.8.0-amd64-gnome.iso"))
        );
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("unsquashfs") && l.contains("-o 8192"))
        );
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("EFI/debian") || l.contains("$efi/debian"))
        );
        assert!(h.ran.iter().any(|l| l.starts_with("write_fat /out/os.img")));
        assert!(
            h.ran
                .iter()
                .any(|l| l.starts_with("mkfs.ext4") && l.contains("-O metadata_csum_seed"))
        );
        assert!(!h.ran.iter().any(|l| l.starts_with("losetup")));
        mounts_balanced(&h);
    }

    #[test]
    fn german_debian_live_build_updates_locale_gen_and_keyboard() {
        let mut h = debian_host();
        let mut r = req();
        r.lang = "de_DE".into();
        r.keyboard = Some("de".into());
        build(&r, &mut h, &mut |_| {}).unwrap();

        assert!(h.files["/w/root/etc/locale.gen"].contains("\nde_DE.UTF-8 UTF-8\n"));
        assert!(h.ran.contains(&"chroot /w/root locale-gen".into()));
        assert!(
            h.ran
                .contains(&"chroot /w/root update-locale LANG=de_DE.UTF-8".into())
        );
        assert!(h.files["/w/root/etc/default/keyboard"].contains("XKBLAYOUT=\"de\""));
        assert!(
            h.files["/w/root/etc/X11/xorg.conf.d/00-keyboard.conf"]
                .contains("\"XkbLayout\" \"de\"")
        );
        // Never requests Ubuntu's language-pack-* packages.
        assert!(!h.ran.iter().any(|l| l.contains("language-pack-")));
        mounts_balanced(&h);
    }

    #[test]
    fn kali_without_signed_shim_uses_plain_grub() {
        let mut h = debian_host();
        h.file(
            "/w/iso/.disk/info",
            "Kali GNU/Linux 2026.3 \"Kali-rolling\" - Official amd64 LIVE Binary",
        );
        h.fail_on = Some(
            "chroot /w/root apt-get -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list \
             -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 install -y \
             --no-install-recommends grub-efi-amd64-signed"
                .into(),
        );
        h.answer(
            "chroot /w/root apt-cache -o Dir::Etc::SourceList=/etc/apt/hitch-iso.list \
             -o Dir::Etc::SourceParts=- -o APT::Get::List-Cleanup=0 pkgnames grub-efi-amd64",
            "grub-efi-amd64\ngrub-efi-amd64-bin\n",
        );
        let mut events = Vec::new();
        let built = build(&req(), &mut h, &mut |e| events.push(e)).unwrap();
        assert_eq!(built.system, "Kali GNU/Linux 2026.3");
        assert!(
            h.ran
                .iter()
                .any(|l| l.contains("grub-install") && l.contains("--no-uefi-secure-boot"))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BuildEvent::Log { line } if line.contains("Secure Boot off")))
        );
        mounts_balanced(&h);
    }

    #[test]
    fn lmde_manifest_remove_protects_boot_and_essential_packages() {
        let mut h = debian_host();
        h.dir(
            "/w/iso/live",
            &["filesystem.squashfs", "filesystem.manifest-remove"],
        );
        h.file(
            "/w/iso/live/filesystem.manifest-remove",
            "live-installer\ngrub-efi-amd64-signed\nlinux-image-amd64\nbash\n",
        );
        h.outputs.retain(|(p, _)| !p.contains("dpkg-query"));
        h.answer(
            "chroot /w/root dpkg-query --showformat=${Version} --show grub-common",
            "2.12-9+deb13u4",
        );
        h.answer(
            "chroot /w/root dpkg-query",
            "ii  bash yes required\n\
             ii  grub-efi-amd64-signed no optional\n\
             ii  shim-signed no optional\n\
             ii  linux-image-amd64 no optional\n\
             ii  live-installer no optional\n",
        );
        build(&req(), &mut h, &mut |_| {}).unwrap();
        assert!(
            h.ran
                .contains(&"chroot /w/root apt-get -y purge live-installer".into())
        );
        assert!(
            !h.ran
                .iter()
                .any(|l| l.contains("purge") && (l.contains("grub") || l.contains("linux-image")))
        );
        mounts_balanced(&h);
    }

    #[test]
    fn stripped_kernel_falls_back_to_live_vmlinuz() {
        let mut h = debian_host();
        h.dir("/w/root/boot", &["grub"]);
        h.dir("/w/root/lib/modules", &["6.12.117+deb13-amd64"]);
        h.file("/w/iso/live/vmlinuz-6.12.117+deb13-amd64", "");
        build(&req(), &mut h, &mut |_| {}).unwrap();
        assert!(h.ran.contains(
            &"cp /w/iso/live/vmlinuz-6.12.117+deb13-amd64 /w/root/boot/vmlinuz-6.12.117+deb13-amd64"
                .into()
        ));
        assert!(
            h.ran
                .contains(&"chroot /w/root update-initramfs -c -k 6.12.117+deb13-amd64".into())
        );
        mounts_balanced(&h);
    }

    #[test]
    fn refuses_casper_and_non_amd64_isos() {
        let mut h = debian_host();
        h.dir("/w/iso", &[".disk", "EFI", "casper"]);
        let err = build(&req(), &mut h, &mut |_| {}).unwrap_err().to_string();
        assert!(err.contains("no live folder"), "{err}");
        mounts_balanced(&h);

        let mut h = debian_host();
        h.file(
            "/w/iso/.disk/info",
            "Official Debian GNU/Linux Live 13.8.0 arm64",
        );
        let err = build(&req(), &mut h, &mut |_| {}).unwrap_err().to_string();
        assert!(err.contains("arm64"), "{err}");
        mounts_balanced(&h);
    }

    #[test]
    fn failure_unmounts_everything_and_removes_partial_image() {
        let mut h = debian_host();
        h.file("/out/os.img", "partial");
        h.fail_on = Some("chroot /w/root update-grub".into());
        let err = build(&req(), &mut h, &mut |_| {}).unwrap_err().to_string();
        assert!(err.contains("update-grub"), "{err}");
        assert!(!h.files.contains_key("/out/os.img"));
        assert_eq!(h.ran.last().unwrap(), "umount /w/iso");
        mounts_balanced(&h);
    }
}
