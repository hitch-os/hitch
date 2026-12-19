//! The "to go" setup: the files that make a system boot on any PC from a removable drive.
//!
//! How the boot finds its own drive:
//! - The image has two GPT partitions labelled `hitch-esp` and `hitch-root`. The writer gives
//!   every drive new GPT GUIDs, so nothing in the image may name a PARTUUID.
//! - Shim and GRUB sit on the removable fallback path (`EFI/BOOT/BOOTX64.EFI`), and debconf
//!   keeps Ubuntu's GRUB packages updating that path. NVRAM is never touched.
//! - `/etc/grub.d/01_hitch` probes, at boot, the PARTUUID of the partition GRUB loaded its
//!   config from, and the kernel command line ends with `root=PARTUUID=<that>`.
//! - fstab names the partitions by label until `hitch-firstboot` pins them to this drive's
//!   PARTUUIDs on the first boot.

/// GPT partition names; `hitch-firstboot` looks for the same names.
pub const ESP_LABEL: &str = "hitch-esp";
pub const RECOVERY_LABEL: &str = "hitch-recovery";
pub const ROOT_LABEL: &str = "hitch-root";
/// FAT volume labels (11 characters at most).
pub const ESP_FAT_LABEL: &str = "HITCH-ESP";
pub const RECOVERY_FAT_LABEL: &str = "RECOVERY";

pub const ESP_SIZE_MIB: u64 = 512;
pub const POP_ESP_SIZE_MIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

/// Size of `os.img` for a system that uses `used_bytes`: 25% + 1.5 GiB of headroom for the
/// bootloader, initramfs and the first updates, plus the EFI partition and GPT, rounded up
/// to 256 MiB. The root partition grows to fill the drive on first boot.
/// Inodes for a root filesystem of `root_bytes`: never fewer than ext4's default (one per
/// 16 KiB, which growing the drive keeps), more if the system has many small files.
pub fn root_inodes(files: u64, root_bytes: u64) -> u64 {
    let wanted = files + files / 2 + 200_000;
    wanted.max(root_bytes / 16384).div_ceil(1024) * 1024
}

pub fn image_size_bytes(used_bytes: u64) -> u64 {
    image_size_bytes_with_extra(used_bytes, ESP_SIZE_MIB, 0)
}

pub fn image_size_bytes_with_extra(used_bytes: u64, esp_mib: u64, extra_mib: u64) -> u64 {
    let root = used_bytes + used_bytes / 4 + 1536 * MIB;
    let total = MIB + (esp_mib + extra_mib) * MIB + root + MIB;
    total.div_ceil(256 * MIB) * 256 * MIB
}

/// `/boot/efi` until the first start: by label, `noauto` and never checked. Every Hitch system
/// has a `hitch-esp`, so on a drive with several (or with two Hitch drives in a PC) the label
/// can name another system's EFI partition; systemd would mount it and run `fsck -a` on it
/// (found 2026-12-19: a first start left another system's ESP dirty, with a renamed entry).
/// hitch-firstboot mounts this system's own, and pinning fstab to its PARTUUID turns the
/// entry into an ordinary one (mounted at boot, checked).
pub const ESP_LINE_OPTIONS: &str = "umask=0077,nofail,noauto\t0\t0";

pub fn fstab() -> String {
    format!(
        "# Written by Hitch. hitch-firstboot replaces the labels with this drive's own\n\
         # PARTUUIDs on the first boot.\n\
         PARTLABEL={ROOT_LABEL}\t/\text4\terrors=remount-ro\t0\t1\n\
         PARTLABEL={ESP_LABEL}\t/boot/efi\tvfat\t{ESP_LINE_OPTIONS}\n"
    )
}

/// `/etc/fstab` with an additional Pop!_OS `/recovery` FAT32 partition.
pub fn fstab_with_recovery() -> String {
    format!(
        "# Written by Hitch. hitch-firstboot replaces the labels with this drive's own\n\
         # PARTUUIDs on the first boot.\n\
         PARTLABEL={ROOT_LABEL}\t/\text4\terrors=remount-ro\t0\t1\n\
         PARTLABEL={ESP_LABEL}\t/boot/efi\tvfat\t{ESP_LINE_OPTIONS}\n\
         PARTLABEL={RECOVERY_LABEL}\t/recovery\tvfat\tumask=0077,nofail\t0\t0\n"
    )
}

/// Standard Pop!_OS `/etc/kernelstub/configuration` so `apt upgrade` kernel updates
/// maintain `/boot/efi/EFI/Pop_OS-<uuid>/` and `Pop_OS-current.conf` / `Pop_OS-oldkern.conf`.
pub fn pop_kernelstub_config() -> &'static str {
    "{\n\
  \"default\": {\n\
    \"kernel_options\": [\n\
      \"quiet\",\n\
      \"splash\"\n\
    ],\n\
    \"esp_path\": \"/boot/efi\",\n\
    \"setup_loader\": false,\n\
    \"manage_mode\": false,\n\
    \"force_update\": false,\n\
    \"live_mode\": false,\n\
    \"config_rev\": 3\n\
  },\n\
  \"user\": {\n\
    \"kernel_options\": [\n\
      \"quiet\",\n\
      \"loglevel=0\",\n\
      \"systemd.show_status=false\",\n\
      \"splash\"\n\
    ],\n\
    \"esp_path\": \"/boot/efi\",\n\
    \"setup_loader\": false,\n\
    \"manage_mode\": false,\n\
    \"force_update\": false,\n\
    \"live_mode\": false,\n\
    \"config_rev\": 3\n\
  }\n\
}\n"
}

/// Pop!_OS `/recovery/recovery.conf`.
pub fn pop_recovery_conf(lang: &str, keyboard: Option<&str>) -> String {
    let locale = if lang.contains('_') {
        format!("{lang}.UTF-8")
    } else {
        "en_US.UTF-8".to_string()
    };
    let kbd = keyboard.unwrap_or("us");
    format!(
        "HOSTNAME=pop-os\n\
         LANG={locale}\n\
         KBD_LAYOUT={kbd}\n\
         KBD_MODEL=\n\
         KBD_VARIANT=\n\
         OEM_MODE=0\n"
    )
}

/// `/etc/initramfs-tools/conf.d/hitch.conf`: drivers for any PC, not just the build host.
pub fn initramfs_conf() -> &'static str {
    "# Written by Hitch: include drivers for any PC, not just the one that built the image.\n\
     MODULES=most\n"
}

/// `/etc/dracut.conf.d/hitch.conf`: the same for dracut (Ubuntu 26.04+): generic drivers for
/// any PC, and never bake the build host's root UUID into the initramfs.
pub fn dracut_conf() -> &'static str {
    "# Written by Hitch: include drivers for any PC, not just the one that built the image.\n\
     hostonly=\"no\"\n"
}

/// `/etc/default/grub.d/hitch.cfg`, sourced by `update-grub`. `extra` are kernel arguments
/// already checked with [`valid_kernel_arg`].
pub fn grub_default(extra: &[String]) -> String {
    let mut args = String::new();
    for a in extra {
        args.push(' ');
        args.push_str(a);
    }
    // `\${hitch_root}` stays literal in grub.cfg; GRUB expands it at boot, like `$vt_handoff`.
    format!(
        "# Written by Hitch: a drive that boots on any PC.\n\
         # Never list or probe the host PC's other disks.\n\
         GRUB_DISABLE_OS_PROBER=true\n\
         # Boot the root partition of the drive GRUB started from (see /etc/grub.d/01_hitch).\n\
         GRUB_CMDLINE_LINUX=\"$GRUB_CMDLINE_LINUX{args} \\${{hitch_root}}\"\n"
    )
}

/// A kernel argument that is safe inside a shell-sourced GRUB setting: no quotes, `$`,
/// backslashes or spaces.
pub fn valid_kernel_arg(a: &str) -> bool {
    !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "=._,:/-+".contains(c))
}

/// The kernel to install from an ISO's pool: the newest HWE kernel if there is one (what
/// Ubuntu's own installer picks), else the plain generic/lowlatency kernel, else Debian's
/// `linux-image-amd64`.
pub fn pick_kernel_package(names: &[String]) -> Option<String> {
    // Generic first; Ubuntu Studio's pool may carry only the low-latency kernel.
    ["generic", "lowlatency"]
        .iter()
        .find_map(|flavour| {
            let hwe_prefix = format!("linux-{flavour}-hwe-");
            let mut hwe: Vec<&String> = names
                .iter()
                .filter(|n| n.starts_with(&hwe_prefix) && !n.ends_with("-edge"))
                .collect();
            hwe.sort();
            let plain = format!("linux-{flavour}");
            hwe.last()
                .map(|s| s.to_string())
                .or_else(|| names.iter().find(|n| **n == plain).cloned())
        })
        .or_else(|| {
            names
                .iter()
                .find(|n| n.as_str() == "linux-image-amd64")
                .cloned()
        })
}

#[cfg(test)]
#[test]
fn a_low_latency_kernel_is_taken_when_there_is_no_generic_one() {
    let names = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        pick_kernel_package(&names(&["linux-lowlatency", "linux-generic"])).as_deref(),
        Some("linux-generic")
    );
    assert_eq!(
        pick_kernel_package(&names(&["linux-lowlatency-hwe-24.04", "linux-lowlatency"])).as_deref(),
        Some("linux-lowlatency-hwe-24.04")
    );
    assert_eq!(
        pick_kernel_package(&names(&[
            "linux-image-6.12.117+deb13-amd64",
            "linux-image-amd64"
        ]))
        .as_deref(),
        Some("linux-image-amd64")
    );
    assert_eq!(pick_kernel_package(&names(&["linux-firmware"])), None);
}

/// grub.cfg without the lines that look for the root filesystem by its UUID (`set root=`
/// with the build's disk number, then `search --fs-uuid`). When GRUB reads this file, `$root`
/// is already the partition it read it from, the root; and each drive gets its own
/// filesystem UUID, so the image's would not be found. `update-grub` on the drive writes them
/// again with the drive's own UUID. Returns the new text and how many were taken out.
pub fn drop_root_searches(cfg: &str) -> (String, usize) {
    let lines: Vec<&str> = cfg.lines().collect();
    let is_search = |l: &str| {
        let l = l.trim();
        l.starts_with("search ") && l.contains("--fs-uuid") && l.contains("--set=root")
    };
    let is_set_root = |l: &str| {
        let l = l.trim();
        l.strip_prefix("set root='hd")
            .and_then(|r| r.strip_suffix('\''))
            .and_then(|r| r.split_once(','))
            .is_some_and(|(disk, part)| {
                disk.chars().all(|c| c.is_ascii_digit())
                    && (part.starts_with("gpt") || part.starts_with("msdos"))
            })
    };
    let mut out = String::with_capacity(cfg.len());
    let mut dropped = 0;
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.trim() == "if [ x$feature_platform_search_hint = xy ]; then"
            && i + 4 < lines.len()
            && is_search(lines[i + 1])
            && lines[i + 2].trim() == "else"
            && is_search(lines[i + 3])
            && lines[i + 4].trim() == "fi"
        {
            i += 5;
            dropped += 1;
            continue;
        }
        if is_search(l) || is_set_root(l) {
            i += 1;
            dropped += 1;
            continue;
        }
        out.push_str(l);
        out.push('\n');
        i += 1;
    }
    (out, dropped)
}

/// Whether this GRUB (the `grub-common` package version) reads an ext4 filesystem with
/// `metadata_csum_seed`, which lets each drive get its own filesystem UUID. GRUB 2.12 skips
/// the feature; 2.06 refuses the whole filesystem.
pub fn grub_reads_csum_seed(version: &str) -> bool {
    let v = version.trim();
    let v = v.split_once(':').map_or(v, |(_, rest)| rest);
    let mut parts = v.split(|c: char| !c.is_ascii_digit());
    let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    (major, minor) >= (2, 12)
}

/// `/etc/grub.d/01_hitch`: a generator whose output goes near the top of grub.cfg.
pub fn grub_d_script() -> &'static str {
    "#!/bin/sh\n\
     # Written by Hitch. Partition GUIDs differ on every drive Hitch writes, so the root\n\
     # partition is found at boot: the one GRUB loaded this grub.cfg from.\n\
     cat <<'EOF'\n\
     if [ -z \"$hitch_root\" ]; then\n\
     \x20 if probe --set=hitch_partuuid --part-uuid \"($root)\"; then\n\
     \x20   if [ -n \"$hitch_partuuid\" ]; then\n\
     \x20     set hitch_root=\"root=PARTUUID=$hitch_partuuid\"\n\
     \x20   fi\n\
     \x20 fi\n\
     fi\n\
     if [ -z \"$hitch_root\" ]; then\n\
     \x20 if probe --set=hitch_fsuuid --fs-uuid \"($root)\"; then\n\
     \x20   if [ -n \"$hitch_fsuuid\" ]; then\n\
     \x20     set hitch_root=\"root=UUID=$hitch_fsuuid\"\n\
     \x20   fi\n\
     \x20 fi\n\
     fi\n\
     if [ -z \"$hitch_root\" ]; then\n\
     \x20 set hitch_root=\"root=PARTLABEL=hitch-root\"\n\
     fi\n\
     EOF\n"
}

/// debconf answers, set before the GRUB packages are installed or upgraded.
/// GNOME Initial Setup's vendor file. When a drive asks for its account on first start,
/// Initial Setup runs twice on Ubuntu: to create the account, then Ubuntu's welcome at the
/// first login. Ubuntu Pro and Location Services stay in the welcome only, and the language
/// page goes: Hitch has set the language chosen in the app.
pub fn gnome_initial_setup_vendor_conf() -> &'static str {
    "# Written by Hitch.\n\
     [pages]\n\
     skip=language\n\
     existing_user_only=ubuntu_pro;privacy;ubuntu-insights\n"
}

pub fn debconf_selections() -> &'static str {
    "grub-efi-amd64 grub2/force_efi_extra_removable boolean true\n\
     grub-efi-amd64 grub2/update_nvram boolean false\n"
}

/// `/usr/sbin/policy-rc.d` while building: no service may start inside the chroot.
pub fn policy_rc_d() -> &'static str {
    "#!/bin/sh\n# Written by Hitch while building; removed before the image is finished.\nexit 101\n"
}

/// An apt source for the ISO's own package pool, mounted at `mount` inside the chroot.
/// `signed_by` is a keyring file for ISOs whose pool is signed with their own key.
pub fn iso_apt_source(mount: &str, suite: &str, components: &[String], trust: PoolTrust) -> String {
    let key = match trust {
        PoolTrust::Keyring => String::new(),
        PoolTrust::Key(k) => format!(" signed-by={k}"),
        PoolTrust::Unsigned => " trusted=yes".to_string(),
    };
    format!(
        "deb [check-date=no{key}] file:{mount} {suite} {}\n",
        components.join(" ")
    )
}

/// How apt is to trust the ISO's package pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolTrust<'a> {
    /// Signed by a key the system already trusts (Ubuntu's CD image key).
    Keyring,
    /// Signed by this key file (26.04+: a one-time key from the ISO's `cdrom.sources`).
    Key(&'a str),
    /// Not signed at all (Linux Mint): it is part of the same ISO the whole system comes from.
    Unsigned,
}

/// The armored key in a deb822 `Signed-By:` field, if the field holds one inline.
///
/// Since 26.04 the ISO pool is signed with a one-time key that only lives in the system's
/// own `cdrom.sources`; the ISO (whose checksum is verified) is what vouches for it.
pub fn inline_signed_by(deb822: &str) -> Option<String> {
    let mut lines = deb822.lines();
    lines.find(|l| {
        l.split_once(':')
            .is_some_and(|(k, v)| k.eq_ignore_ascii_case("signed-by") && v.trim().is_empty())
    })?;
    let mut key = String::new();
    for l in lines {
        let Some(rest) = l.strip_prefix([' ', '\t']) else {
            break; // the next field
        };
        key.push_str(if rest.trim() == "." {
            ""
        } else {
            rest.trim_end()
        });
        key.push('\n');
    }
    (key.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----")
        && key
            .trim_end()
            .ends_with("-----END PGP PUBLIC KEY BLOCK-----"))
    .then_some(key)
}

/// The suite in the ISO's `dists/`, skipping the `stable`/`unstable` alias links.
pub fn pick_suite(dists: &[String]) -> Option<String> {
    let mut v: Vec<&String> = dists
        .iter()
        .filter(|d| !matches!(d.as_str(), "stable" | "unstable" | "testing"))
        .collect();
    v.sort();
    v.first().map(|s| s.to_string())
}

/// Locate the optional static Linux `hitch-setup` binary to embed in built OS images.
/// Checks `HITCH_SETUP_BIN` first, then a sibling `hitch-setup` binary next to `hitch-build`.
pub fn find_setup_binary() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("HITCH_SETUP_BIN") {
        let pb = std::path::PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.parent()?.join("hitch-setup");
    if sibling.is_file() {
        return Some(sibling);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parts of a grub.cfg written by GRUB 2.12's update-grub for a root on hd0,gpt2.
    const GRUB_CFG: &str = "\
if [ x$feature_default_font_path = xy ] ; then
   font=unicode
else
insmod part_gpt
insmod ext2
set root='hd0,gpt2'
if [ x$feature_platform_search_hint = xy ]; then
  search --no-floppy --fs-uuid --set=root --hint-bios=hd0,gpt2 --hint-efi=hd0,gpt2 --hint-baremetal=ahci0,gpt2  0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f
else
  search --no-floppy --fs-uuid --set=root 0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f
fi
    font=\"/usr/share/grub/unicode.pf2\"
fi
if probe --set=hitch_partuuid --part-uuid \"($root)\"; then
  set hitch_root=\"root=PARTUUID=$hitch_partuuid\"
fi
menuentry 'Ubuntu' --class ubuntu $menuentry_id_option 'gnulinux-simple-0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f' {
\tinsmod part_gpt
\tinsmod ext2
\tset root='hd0,gpt2'
\tif [ x$feature_platform_search_hint = xy ]; then
\t  search --no-floppy --fs-uuid --set=root --hint-bios=hd0,gpt2 --hint-efi=hd0,gpt2 --hint-baremetal=ahci0,gpt2  0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f
\telse
\t  search --no-floppy --fs-uuid --set=root 0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f
\tfi
\tlinux\t/boot/vmlinuz-6.8.0-31-generic root=UUID=0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f ro quiet splash ${hitch_root}
\tinitrd\t/boot/initrd.img-6.8.0-31-generic
}
submenu 'Advanced options' {
\tmenuentry 'Ubuntu, with Linux 6.8.0-31-generic (recovery mode)' {
\t\tset root='hd0,gpt2'
\t\tsearch --no-floppy --fs-uuid --set=root 0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f
\t\tlinux\t/boot/vmlinuz-6.8.0-31-generic root=UUID=0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f ro recovery nomodeset ${hitch_root}
\t}
}
";

    #[test]
    fn root_searches_are_dropped_and_nothing_else() {
        let (cfg, n) = drop_root_searches(GRUB_CFG);
        assert_eq!(n, 6);
        assert!(!cfg.contains("search "), "{cfg}");
        assert!(!cfg.contains("set root="), "{cfg}");
        // The rest is untouched: fonts, Hitch's probe, the entries and their kernels.
        assert!(cfg.contains(
            "else\ninsmod part_gpt\ninsmod ext2\n    font=\"/usr/share/grub/unicode.pf2\"\nfi\n"
        ));
        assert!(cfg.contains("if probe --set=hitch_partuuid"));
        assert!(cfg.contains("\tinsmod ext2\n\tlinux\t/boot/vmlinuz-6.8.0-31-generic root=UUID="));
        assert!(cfg.contains("recovery nomodeset ${hitch_root}\n\t}\n}\n"));
        assert_eq!(cfg.matches("menuentry ").count(), 2);
        // Twice changes nothing more.
        assert_eq!(drop_root_searches(&cfg), (cfg.clone(), 0));
    }

    #[test]
    fn other_searches_and_roots_stay() {
        let cfg = "search --file --set=root /.disk/info\nset root=(hd0,gpt1)\nset root='lvmid/x'\n";
        assert_eq!(drop_root_searches(cfg), (cfg.to_string(), 0));
    }

    #[test]
    fn grub_versions_that_read_a_checksum_seed() {
        for (v, ok) in [
            ("2.12-1ubuntu7", true),
            ("2.12-5ubuntu2.1", true),
            ("2.14-1", true),
            ("3.0-1", true),
            ("2.06-2ubuntu14.4", false),
            ("2.04-1ubuntu26", false),
            ("1:2.12-1", true),
            ("", false),
            ("garbage", false),
        ] {
            assert_eq!(grub_reads_csum_seed(v), ok, "{v}");
        }
    }

    #[test]
    fn inodes_follow_the_file_count() {
        assert_eq!(root_inodes(0, 0), 200_704);
        let n = root_inodes(400_000, 0);
        assert!(n >= 800_000 && n.is_multiple_of(1024));
        // 168k files on an 8.5 GiB root: ext4's default ratio wins.
        assert_eq!(root_inodes(168_271, 8704 << 20), 557_056);
    }

    #[test]
    fn image_size_has_headroom_and_alignment() {
        let used = 9 * 1024 * MIB;
        let size = image_size_bytes(used);
        assert_eq!(size % (256 * MIB), 0);
        assert!(size >= used + used / 4 + (ESP_SIZE_MIB + 1536) * MIB);
        assert!(size < used * 2);
        // A typical desktop fits the 16 GB minimum drive size.
        assert!(size < hitch_core::MIN_TARGET_BYTES);
    }

    #[test]
    fn fstab_uses_labels_not_uuids() {
        let f = fstab();
        assert!(f.contains("PARTLABEL=hitch-root\t/\text4"));
        assert!(
            f.contains("PARTLABEL=hitch-esp\t/boot/efi\tvfat\tumask=0077,nofail,noauto\t0\t0\n")
        );
        assert!(!f.contains("UUID="));
        assert!(fstab_with_recovery().contains("nofail,noauto\t0\t0\nPARTLABEL=hitch-recovery"));
    }

    #[test]
    fn grub_files_keep_the_variable_literal() {
        assert!(
            grub_default(&[])
                .contains(r#"GRUB_CMDLINE_LINUX="$GRUB_CMDLINE_LINUX \${hitch_root}""#)
        );
        assert!(grub_default(&["console=ttyS0,115200".into()]).contains(
            r#"GRUB_CMDLINE_LINUX="$GRUB_CMDLINE_LINUX console=ttyS0,115200 \${hitch_root}""#
        ));
        let s = grub_d_script();
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.contains("cat <<'EOF'\n"));
        assert!(s.contains(r#"probe --set=hitch_partuuid --part-uuid "($root)""#));
        assert!(s.contains("  set hitch_root=\"root=PARTUUID=$hitch_partuuid\"\n"));
        assert!(s.ends_with("EOF\n"));
    }

    #[test]
    fn kernel_args_and_kernel_choice() {
        assert!(valid_kernel_arg("console=ttyS0,115200"));
        assert!(!valid_kernel_arg("quiet\" x=\"$(reboot)"));
        assert!(!valid_kernel_arg("a b"));
        assert!(!valid_kernel_arg(""));
        let names: Vec<String> = [
            "linux-generic",
            "linux-generic-hwe-24.04",
            "linux-generic-hwe-24.04-edge",
            "linux-generic-hwe-22.04",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            pick_kernel_package(&names).as_deref(),
            Some("linux-generic-hwe-24.04")
        );
        assert_eq!(
            pick_kernel_package(&names[..1]).as_deref(),
            Some("linux-generic")
        );
        assert_eq!(pick_kernel_package(&[]), None);
    }

    #[test]
    fn debconf_keeps_removable_path_and_spares_nvram() {
        let d = debconf_selections();
        assert!(d.contains("grub2/force_efi_extra_removable boolean true"));
        assert!(d.contains("grub2/update_nvram boolean false"));
    }

    #[test]
    fn iso_source_and_suite() {
        let dists = vec!["noble".to_string(), "stable".into(), "unstable".into()];
        assert_eq!(pick_suite(&dists).as_deref(), Some("noble"));
        assert_eq!(
            iso_apt_source(
                "/media/hitch-iso",
                "noble",
                &["main".into(), "restricted".into()],
                PoolTrust::Keyring
            ),
            "deb [check-date=no] file:/media/hitch-iso noble main restricted\n"
        );
        assert_eq!(
            iso_apt_source(
                "/m",
                "resolute",
                &["main".into()],
                PoolTrust::Key("/etc/apt/k.asc")
            ),
            "deb [check-date=no signed-by=/etc/apt/k.asc] file:/m resolute main\n"
        );
        assert_eq!(
            iso_apt_source("/m", "wilma", &["main".into()], PoolTrust::Unsigned),
            "deb [check-date=no trusted=yes] file:/m wilma main\n"
        );
    }

    #[test]
    fn inline_key_from_cdrom_sources() {
        let sources = "Types: deb\nURIs: file:///cdrom\nSuites: resolute\nSigned-By:\n \
                       -----BEGIN PGP PUBLIC KEY BLOCK-----\n .\n mDMEao5x\n =SE6N\n \
                       -----END PGP PUBLIC KEY BLOCK-----\nCheck-Date: no\n";
        assert_eq!(
            inline_signed_by(sources).as_deref(),
            Some(
                "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nmDMEao5x\n=SE6N\n\
                 -----END PGP PUBLIC KEY BLOCK-----\n"
            )
        );
        assert_eq!(
            inline_signed_by("Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg\n"),
            None
        );
        assert_eq!(inline_signed_by("Types: deb\n"), None);
        assert_eq!(inline_signed_by("Signed-By:\n not a key\n"), None);
    }
}

/// sgdisk's arguments for Hitch's usual layout on `dev`: the ESP, then the root partition
/// filling the rest.
pub fn esp_root_layout(dev: &str) -> Vec<String> {
    vec![
        "--clear".into(),
        format!("--new=1:1MiB:+{ESP_SIZE_MIB}MiB"),
        "--typecode=1:ef00".into(),
        format!("--change-name=1:{ESP_LABEL}"),
        "--new=2:0:0".into(),
        "--typecode=2:8304".into(),
        format!("--change-name=2:{ROOT_LABEL}"),
        dev.into(),
    ]
}

/// Partition a whole-disk output (the Windows builder VM's sparse output disk) with
/// [`esp_root_layout`] through a loop device cut to `size`, so the GPT's backup header lands
/// at the image's end; then attach it again with `--partscan`, so the kernel reads the new
/// table as the device appears, and wait for the partitions (the VM has no udev to wait on).
/// Returns that loop device; the caller detaches it.
pub fn partition_whole_disk(
    run: &mut dyn FnMut(crate::host::Cmd) -> anyhow::Result<String>,
    out: &str,
    size: u64,
) -> anyhow::Result<String> {
    use crate::host::Cmd;
    let size_s = size.to_string();
    let attach = |partscan: bool| {
        let mut c = Cmd::new("losetup").args(["--find", "--show"]);
        if partscan {
            c = c.arg("--partscan");
        }
        c.args(["--sizelimit", &size_s, out])
    };
    let l = run(attach(false))?.trim().to_string();
    if !l.starts_with("/dev/loop") {
        anyhow::bail!("losetup returned {l:?}, not a loop device");
    }
    let table = run(Cmd::new("sgdisk").args(esp_root_layout(&l)));
    run(Cmd::new("losetup").args(["-d", &l]))?;
    table?;
    attach_with_partitions(run, out, size, 2)
}

/// Attach `out` (a whole disk holding a partitioned image of `size` bytes) as a loop device
/// cut to that size, with its partitions read, and wait until partition `last` is there.
pub fn attach_with_partitions(
    run: &mut dyn FnMut(crate::host::Cmd) -> anyhow::Result<String>,
    out: &str,
    size: u64,
    last: u32,
) -> anyhow::Result<String> {
    use crate::host::Cmd;
    let l = run(Cmd::new("losetup").args([
        "--find",
        "--show",
        "--partscan",
        "--sizelimit",
        &size.to_string(),
        out,
    ]))?
    .trim()
    .to_string();
    if !l.starts_with("/dev/loop") {
        anyhow::bail!("losetup returned {l:?}, not a loop device");
    }
    let name = l.trim_start_matches("/dev/");
    let _ = run(Cmd::new("sh").args([
        "-c",
        "i=0; while [ ! -e \"$1\" ]; do i=$((i + 1)); [ \"$i\" -ge 100 ] && exit 1; sleep 0.1; done",
        "sh",
        &format!("/sys/class/block/{name}p{last}"),
    ]));
    Ok(l)
}

/// A whole disk is partitioned through a plain loop device, which is let go before the one
/// with `--partscan` is attached (so the kernel reads the new table), and the partitions are
/// waited for.
#[cfg(test)]
#[test]
fn a_whole_disk_is_partitioned_then_attached_again_with_its_partitions() {
    let mut seen: Vec<String> = Vec::new();
    let mut run = |c: crate::host::Cmd| {
        let line = format!("{} {}", c.program, c.args.join(" "));
        seen.push(line.clone());
        Ok(
            if c.program == "losetup" && c.args.contains(&"--show".to_string()) {
                "/dev/loop3\n".to_string()
            } else {
                String::new()
            },
        )
    };
    let l = partition_whole_disk(&mut run, "/dev/vdc", 1 << 30).unwrap();
    assert_eq!(l, "/dev/loop3");
    assert_eq!(
        seen[0],
        "losetup --find --show --sizelimit 1073741824 /dev/vdc"
    );
    assert!(seen[1].starts_with("sgdisk --clear") && seen[1].ends_with(" /dev/loop3"));
    assert_eq!(seen[2], "losetup -d /dev/loop3");
    assert_eq!(
        seen[3],
        "losetup --find --show --partscan --sizelimit 1073741824 /dev/vdc"
    );
    assert!(seen[4].starts_with("sh -c") && seen[4].ends_with("/sys/class/block/loop3p2"));
}
