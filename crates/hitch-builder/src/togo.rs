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
pub const ROOT_LABEL: &str = "hitch-root";
/// FAT volume label of the EFI partition (11 characters at most).
pub const ESP_FAT_LABEL: &str = "HITCH-ESP";

pub const ESP_SIZE_MIB: u64 = 512;
const MIB: u64 = 1024 * 1024;

/// Size of `os.img` for a system that uses `used_bytes`: 25% + 1.5 GiB of headroom for the
/// bootloader, initramfs and the first updates, plus the EFI partition and GPT, rounded up
/// to 256 MiB. The root partition grows to fill the drive on first boot.
pub fn image_size_bytes(used_bytes: u64) -> u64 {
    let root = used_bytes + used_bytes / 4 + 1536 * MIB;
    let total = MIB + ESP_SIZE_MIB * MIB + root + MIB;
    total.div_ceil(256 * MIB) * 256 * MIB
}

pub fn fstab() -> String {
    format!(
        "# Written by Hitch. hitch-firstboot replaces the labels with this drive's own\n\
         # PARTUUIDs on the first boot.\n\
         PARTLABEL={ROOT_LABEL}\t/\text4\terrors=remount-ro\t0\t1\n\
         PARTLABEL={ESP_LABEL}\t/boot/efi\tvfat\tumask=0077,nofail\t0\t1\n"
    )
}

/// `/etc/initramfs-tools/conf.d/hitch.conf`: drivers for any PC, not just the build host.
pub fn initramfs_conf() -> &'static str {
    "# Written by Hitch: include drivers for any PC, not just the one that built the image.\n\
     MODULES=most\n"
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
/// Ubuntu's own installer picks), else the plain generic kernel.
pub fn pick_kernel_package(names: &[String]) -> Option<String> {
    let mut hwe: Vec<&String> = names
        .iter()
        .filter(|n| n.starts_with("linux-generic-hwe-") && !n.ends_with("-edge"))
        .collect();
    hwe.sort();
    hwe.last()
        .map(|s| s.to_string())
        .or_else(|| names.iter().find(|n| *n == "linux-generic").cloned())
}

/// `/etc/grub.d/01_hitch`: a generator whose output goes near the top of grub.cfg.
pub fn grub_d_script() -> &'static str {
    "#!/bin/sh\n\
     # Written by Hitch. Partition GUIDs differ on every drive Hitch writes, so the root\n\
     # partition is found at boot: the one GRUB loaded this grub.cfg from.\n\
     cat <<'EOF'\n\
     if probe --set=hitch_partuuid --part-uuid \"($root)\"; then\n\
     \x20 set hitch_root=\"root=PARTUUID=$hitch_partuuid\"\n\
     fi\n\
     EOF\n"
}

/// debconf answers, set before the GRUB packages are installed or upgraded.
pub fn debconf_selections() -> &'static str {
    "grub-efi-amd64 grub2/force_efi_extra_removable boolean true\n\
     grub-efi-amd64 grub2/update_nvram boolean false\n"
}

/// `/usr/sbin/policy-rc.d` while building: no service may start inside the chroot.
pub fn policy_rc_d() -> &'static str {
    "#!/bin/sh\n# Written by Hitch while building; removed before the image is finished.\nexit 101\n"
}

/// An apt source for the ISO's own package pool, mounted at `mount` inside the chroot.
pub fn iso_apt_source(mount: &str, suite: &str, components: &[String]) -> String {
    format!(
        "deb [check-date=no] file:{mount} {suite} {}\n",
        components.join(" ")
    )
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(f.contains("PARTLABEL=hitch-esp\t/boot/efi\tvfat"));
        assert!(!f.contains("UUID="));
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
                &["main".into(), "restricted".into()]
            ),
            "deb [check-date=no] file:/media/hitch-iso noble main restricted\n"
        );
    }
}
