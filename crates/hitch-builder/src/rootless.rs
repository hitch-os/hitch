//! Building without root. `hitch-build` starts itself again inside a user namespace (see
//! `main.rs`), where it is root over its own files but may not use loop devices or mount
//! disk filesystems. So nothing is mounted from the ISO or into the image:
//!
//! - the ISO is read with [`crate::iso`]: its small files are copied out, and each squashfs
//!   layer is unpacked with `unsquashfs` straight from its place inside the ISO;
//! - the system is set up in a folder (the same chroot steps as the root build), with the EFI
//!   partition's files in a folder of their own, bound onto `/boot/efi`;
//! - `grub-install` and `grub-probe` look at block devices, so while building they are
//!   replaced by stand-ins: the EFI files are copied the way `grub-install` copies them, and
//!   `update-grub` gets the answers for the drive being made;
//! - the image is made at the end: `sgdisk` on the file, the EFI partition written with
//!   `fatfs`, the root filesystem with `mkfs.ext4 -d` at the root partition's offset.

use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The build's steps without root (as many as the root build's, so progress reads the same).
pub const STEPS: &[&str] = &[
    "Reading the ISO",
    "Unpacking the system layers",
    "Preparing the build folder",
    "Preparing the system",
    "Removing the live session",
    "Setting up for any PC",
    "Installing packages from the ISO",
    "Building the initramfs",
    "Installing the bootloader",
    "Adding the first-boot service",
    "Making the disk image",
];

/// Lowest `unsquashfs` that has `-excludes` and `-xattrs-exclude`.
pub const MIN_SQUASHFS_TOOLS: (u32, u32) = (4, 6);
/// Lowest `unshare` (util-linux) that has `--map-auto`.
pub const MIN_UTIL_LINUX: (u32, u32) = (2, 38);
/// Exit code when `hitch-build` is run without root on a host that cannot do a rootless
/// build (missing subuids, old tools, or user namespaces restricted); the GUI falls back to
/// `pkexec`.
pub const UNAVAILABLE_EXIT: u8 = 42;

/// Whether `/etc/subuid` or `/etc/subgid` grants `user` (or numeric `uid`) at least 65,535
/// subordinate IDs (enough for a Debian/Ubuntu system's UIDs/GIDs).
pub fn has_subid_range(text: &str, user: Option<&str>, uid: &str) -> bool {
    text.lines().any(|line| {
        let line = line.split('#').next().unwrap_or("").trim();
        let mut parts = line.split(':');
        let (Some(who), Some(_start), Some(count)) = (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let matches = who == uid || user.is_some_and(|u| who == u);
        matches && count.parse::<u64>().is_ok_and(|n| n >= 65_535)
    })
}

/// Tools diverted while building; the stand-ins are removed and the real ones put back
/// before the image is made.
pub const DIVERTED: &[&str] = &["/usr/sbin/grub-install", "/usr/sbin/grub-probe"];

/// `x.y` from a tool's `--version` line ("unsquashfs version 4.6.1 (2023/03/25)",
/// "unshare from util-linux 2.39.3").
pub fn tool_version(out: &str) -> Option<(u32, u32)> {
    out.split_whitespace().find_map(|w| {
        let mut p = w.split('.');
        let major = p.next()?.parse().ok()?;
        let minor = p.next()?.parse().ok()?;
        Some((major, minor))
    })
}

/// A file in a squashfs that a user namespace cannot create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Special {
    /// Path inside the layer, without a leading `/`.
    pub path: String,
    /// An overlayfs whiteout (character device 0,0): the file below it is deleted.
    pub whiteout: bool,
}

/// Device nodes (and whiteouts) in `unsquashfs -lln` output. Lines look like
/// `crw-r--r-- 0/0  0,  0 2024-04-24 12:00 squashfs-root/etc/gone`.
pub fn special_files(listing: &str) -> Vec<Special> {
    let mut out = Vec::new();
    for line in listing.lines() {
        if !(line.starts_with('c') || line.starts_with('b')) {
            continue;
        }
        let Some(at) = line.find(" squashfs-root/") else {
            continue;
        };
        let path = line[at + " squashfs-root/".len()..].to_string();
        let fields: Vec<&str> = line[..at].split_whitespace().collect();
        // perms, owner, "major,", "minor", date, time ("0,0" when the numbers are wide).
        let numbers: String = fields
            .get(2..fields.len().saturating_sub(2))
            .map_or(String::new(), |f| f.concat());
        let whiteout = line.starts_with('c') && numbers == "0,0";
        out.push(Special { path, whiteout });
    }
    out
}

/// A path from a layer, safe to delete below the build folder: no `..`, no empty parts.
pub fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
}

/// An exclude pattern for `unsquashfs -excludes` naming exactly `path` (its patterns are
/// shell wildcards; a backslash makes the next character plain).
pub fn exclude_pattern(path: &str) -> String {
    let mut s = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s
}

/// The first and last sector of a partition, from `sgdisk -i N`.
pub fn partition_sectors(info: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        info.lines()
            .find_map(|l| l.trim().strip_prefix(name))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
    };
    let first = field("First sector:")?;
    let last = field("Last sector:")?;
    (last > first).then_some((first, last))
}

/// A new random filesystem UUID, from the kernel's `/proc/sys/kernel/random/uuid`.
pub fn check_uuid(text: &str) -> Result<String> {
    let u = text.trim().to_ascii_lowercase();
    let ok = u.len() == 36
        && u.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        });
    if !ok {
        bail!("not a UUID: {u:?}");
    }
    Ok(u)
}

/// What `grub-install` writes next to shim and GRUB on the EFI partition: find the root
/// filesystem and read its grub.cfg. The writer puts each drive's own UUID in its place.
pub fn esp_stub_cfg(fs_uuid: &str) -> String {
    format!(
        "search.fs_uuid {fs_uuid} root hd0,gpt2\n\
         set prefix=($root)'/boot/grub'\n\
         configfile $prefix/grub.cfg\n"
    )
}

/// The stand-in for `grub-probe` while building: `update-grub` asks it about the disk
/// behind `/` and `/boot`, which here is a folder. It answers for the root partition of
/// the drive being made. The grub.cfg lines that use the UUID are taken out afterwards
/// (`togo::drop_root_searches`), as in the root build.
pub fn grub_probe_stand_in(fs_uuid: &str) -> String {
    format!(
        r#"#!/bin/sh
# Written by Hitch while building without root; removed before the image is finished.
# Answers for the root partition of the drive being built.
target=
while [ $# -gt 0 ]; do
  case $1 in
    --target=*) target=${{1#--target=}} ;;
    -t|--target) shift; target=$1 ;;
  esac
  shift
done
case $target in
  device|disk) echo /dev/disk/by-partlabel/hitch-root ;;
  fs) echo ext2 ;;
  fs_uuid) echo {fs_uuid} ;;
  fs_label) echo hitch-root ;;
  partmap) echo gpt ;;
  abstraction|cryptodisk_uuid) ;;
  drive) echo '(hd0,gpt2)' ;;
  compatibility_hint|bios_hints|efi_hint|baremetal_hint) echo hd0,gpt2 ;;
  hints_string) echo '--hint-bios=hd0,gpt2 --hint-efi=hd0,gpt2 --hint-baremetal=ahci0,gpt2' ;;
  *) echo "grub-probe (Hitch build): no answer for --target=$target" >&2; exit 1 ;;
esac
"#
    )
}

/// The stand-in for `grub-install` while building: package scripts (shim-signed, GRUB,
/// kernels) call it, and it would look for the disk. The bootloader is put on the EFI
/// partition by [`esp_install_script`] instead.
pub fn grub_install_stand_in() -> &'static str {
    "#!/bin/sh\n\
     # Written by Hitch while building without root; removed before the image is finished.\n\
     echo \"grub-install $*: left to Hitch's build\" >&2\n\
     exit 0\n"
}

/// A shell script, run in the chroot, that does what `grub-install --removable` and
/// `grub-install --bootloader-id=<id>` do for this image: shim + signed GRUB (or a plain
/// GRUB image with Secure Boot off) on the EFI partition, GRUB's modules, font and
/// translations in /boot/grub.
pub fn esp_install_script(signed: bool, fs_uuid: &str) -> String {
    esp_install_script_for("ubuntu", signed, fs_uuid)
}

/// Like [`esp_install_script`], with an explicit `--bootloader-id` directory under `EFI/`
/// (e.g. `"ubuntu"` for casper ISOs, `"debian"` for Debian Live ISOs).
pub fn esp_install_script_for(bootloader_id: &str, signed: bool, fs_uuid: &str) -> String {
    let stub = esp_stub_cfg(fs_uuid);
    let mut s = format!(
        "set -eu\n\
         efi=/boot/efi/EFI\n\
         mkdir -p \"$efi/BOOT\" \"$efi/{bootloader_id}\" /boot/grub/fonts /boot/grub/locale\n\
         if [ -d /usr/lib/grub/x86_64-efi ]; then\n\
         \x20 mkdir -p /boot/grub/x86_64-efi\n\
         \x20 find /usr/lib/grub/x86_64-efi -maxdepth 1 -type f \\( -name '*.mod' -o -name '*.lst' \\) \
         -exec cp {{}} /boot/grub/x86_64-efi/ \\;\n\
         fi\n\
         if [ -e /usr/share/grub/unicode.pf2 ]; then cp /usr/share/grub/unicode.pf2 /boot/grub/fonts/; fi\n\
         for mo in /usr/share/locale/*/LC_MESSAGES/grub.mo; do\n\
         \x20 [ -e \"$mo\" ] || continue\n\
         \x20 l=${{mo#/usr/share/locale/}}\n\
         \x20 cp \"$mo\" \"/boot/grub/locale/${{l%%/*}}.mo\"\n\
         done\n\
         [ -e /boot/grub/grubenv ] || grub-editenv /boot/grub/grubenv create\n"
    );
    if signed {
        s.push_str(&format!(
            "first() {{ for f in \"$@\"; do if [ -e \"$f\" ]; then echo \"$f\"; return 0; fi; done; return 1; }}\n\
             shim=$(first /usr/lib/shim/shimx64.efi.signed.latest /usr/lib/shim/shimx64.efi.signed)\n\
             grub=/usr/lib/grub/x86_64-efi-signed/grubx64.efi.signed\n\
             mm=$(first /usr/lib/shim/mmx64.efi.signed /usr/lib/shim/mmx64.efi) || mm=\n\
             cp \"$shim\" \"$efi/BOOT/BOOTX64.EFI\"\n\
             cp \"$grub\" \"$efi/BOOT/grubx64.efi\"\n\
             cp \"$shim\" \"$efi/{bootloader_id}/shimx64.efi\"\n\
             cp \"$grub\" \"$efi/{bootloader_id}/grubx64.efi\"\n\
             if [ -n \"$mm\" ]; then cp \"$mm\" \"$efi/BOOT/mmx64.efi\"; cp \"$mm\" \"$efi/{bootloader_id}/mmx64.efi\"; fi\n\
             if [ -e /usr/lib/shim/BOOTX64.CSV ]; then cp /usr/lib/shim/BOOTX64.CSV \"$efi/{bootloader_id}/\"; fi\n\
             cat > \"$efi/BOOT/grub.cfg\" <<'HITCH'\n{stub}HITCH\n\
             cp \"$efi/BOOT/grub.cfg\" \"$efi/{bootloader_id}/grub.cfg\"\n"
        ));
    } else {
        // What grub-install builds without Secure Boot: GRUB with the search built in.
        let load = stub
            .lines()
            .filter(|l| !l.starts_with("configfile"))
            .collect::<Vec<_>>()
            .join("\n");
        s.push_str(&format!(
            "cat > /tmp/hitch-load.cfg <<'HITCH'\n{load}\nHITCH\n\
             grub-mkimage -O x86_64-efi -d /usr/lib/grub/x86_64-efi -c /tmp/hitch-load.cfg \
             -p /boot/grub -o \"$efi/BOOT/BOOTX64.EFI\" part_gpt ext2 search_fs_uuid\n\
             cp \"$efi/BOOT/BOOTX64.EFI\" \"$efi/{bootloader_id}/grubx64.efi\"\n\
             rm -f /tmp/hitch-load.cfg\n"
        ));
    }
    s
}

/// Size of the root filesystem for `mkfs.ext4`, in KiB: the partition, whole 4 KiB blocks.
pub fn ext4_size_kib(first_sector: u64, last_sector: u64) -> u64 {
    let bytes = (last_sector - first_sector + 1) * 512;
    bytes / 4096 * 4
}

/// Format `len` bytes of `image`, from `offset`, as FAT32 labelled `label` (at most 11
/// characters), and copy the folder `from` into it.
pub fn write_fat(image: &Path, offset: u64, len: u64, label: &str, from: &Path) -> Result<()> {
    if label.len() > 11 || !label.is_ascii() {
        bail!("FAT label {label:?} is longer than 11 characters");
    }
    let mut name = [b' '; 11];
    name[..label.len()].copy_from_slice(label.as_bytes());
    let f = File::options()
        .read(true)
        .write(true)
        .open(image)
        .with_context(|| format!("opening {}", image.display()))?;
    if f.metadata()?.len() < offset + len {
        bail!("{} ends before its EFI partition", image.display());
    }
    let mut part = Part {
        f,
        start: offset,
        len,
        pos: 0,
    };
    fatfs::format_volume(
        &mut part,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .volume_label(name),
    )
    .context("formatting the EFI partition")?;
    part.pos = 0;
    let fs = fatfs::FileSystem::new(&mut part, fatfs::FsOptions::new())?;
    copy_into_fat(from, &fs.root_dir())?;
    fs.unmount()?;
    Ok(())
}

fn copy_into_fat<T: fatfs::ReadWriteSeek>(from: &Path, to: &fatfs::Dir<T>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(from)
        .with_context(|| format!("listing {}", from.display()))?
        .collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        let name = name
            .to_str()
            .with_context(|| format!("{:?} is not a name FAT can hold", e.path()))?;
        let kind = e.file_type()?;
        if kind.is_dir() {
            copy_into_fat(&e.path(), &to.create_dir(name)?)?;
        } else if kind.is_file() {
            let mut src =
                File::open(e.path()).with_context(|| format!("reading {}", e.path().display()))?;
            let mut dst = to.create_file(name)?;
            dst.truncate()?;
            io::copy(&mut src, &mut dst)?;
        } else {
            bail!(
                "{} is neither a file nor a folder; FAT cannot hold it",
                e.path().display()
            );
        }
    }
    Ok(())
}

/// `len` bytes of a file from `start`.
struct Part {
    f: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
        self.f.seek(SeekFrom::Start(self.start + self.pos))?;
        let n = self.f.read(&mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for Part {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
        if n == 0 && !buf.is_empty() {
            return Err(io::Error::other("write past the end of the EFI partition"));
        }
        self.f.seek(SeekFrom::Start(self.start + self.pos))?;
        let n = self.f.write(&buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.f.flush()
    }
}

impl Seek for Part {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
        };
        if p < 0 || p > self.len as i128 {
            return Err(io::Error::other("seek outside the EFI partition"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_efi_partition_is_written_in_place() {
        let dir = std::env::temp_dir().join(format!("hitch-fat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("esp");
        std::fs::create_dir_all(tree.join("EFI/BOOT")).unwrap();
        std::fs::write(tree.join("EFI/BOOT/BOOTX64.EFI"), b"shim").unwrap();
        std::fs::write(tree.join("EFI/BOOT/grub.cfg"), esp_stub_cfg("u")).unwrap();
        let img = dir.join("os.img");
        let mib = 1 << 20;
        let f = File::create(&img).unwrap();
        f.set_len(40 * mib).unwrap();
        drop(f);
        write_fat(&img, mib, 34 * mib, "HITCH-ESP", &tree).unwrap();
        let bytes = std::fs::read(&img).unwrap();
        assert!(
            bytes[..mib as usize].iter().all(|b| *b == 0),
            "nothing before it"
        );
        assert!(
            bytes[35 * mib as usize..].iter().all(|b| *b == 0),
            "nothing after it"
        );
        let mut part = Part {
            f: File::open(&img).unwrap(),
            start: mib,
            len: 34 * mib,
            pos: 0,
        };
        let fs = fatfs::FileSystem::new(&mut part, fatfs::FsOptions::new()).unwrap();
        assert_eq!(fs.fat_type(), fatfs::FatType::Fat32);
        assert_eq!(fs.volume_label(), "HITCH-ESP");
        let mut s = String::new();
        fs.root_dir()
            .open_file("EFI/BOOT/grub.cfg")
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        assert_eq!(s, esp_stub_cfg("u"));
        drop(fs);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn subid_ranges_need_65535_ids() {
        let text = "# comment\nalice:100000:65536\nbob:200000:1000\n1002:300000:65535\n";
        assert!(has_subid_range(text, Some("alice"), "1000"));
        assert!(!has_subid_range(text, Some("bob"), "1001"));
        assert!(has_subid_range(text, Some("carol"), "1002"));
        assert!(!has_subid_range(text, Some("dave"), "1003"));
    }

    #[test]
    fn versions_from_tool_output() {
        assert_eq!(
            tool_version("unsquashfs version 4.6.1 (2023/03/25)"),
            Some((4, 6))
        );
        assert_eq!(
            tool_version("unshare from util-linux 2.39.3"),
            Some((2, 39))
        );
        assert_eq!(
            tool_version("unshare from util-linux 2.37.2\n"),
            Some((2, 37))
        );
        assert_eq!(tool_version("no numbers"), None);
    }

    #[test]
    fn whiteouts_and_devices_in_a_listing() {
        let l = "\
drwxr-xr-x 0/0                    54 2024-04-24 12:00 squashfs-root
drwxr-xr-x 0/0                    31 2024-04-24 12:00 squashfs-root/etc
crw-r--r-- 0/0                0,  0 2024-04-24 12:00 squashfs-root/etc/gone file
crw-rw-rw- 0/0                1,  3 2024-04-24 12:00 squashfs-root/dev/null
brw-rw---- 0/6                7,  0 2024-04-24 12:00 squashfs-root/dev/loop0
-rw-r--r-- 0/0                   12 2024-04-24 12:00 squashfs-root/etc/crw
lrwxrwxrwx 0/0                    7 2024-04-24 12:00 squashfs-root/bin -> usr/bin
";
        assert_eq!(
            special_files(l),
            vec![
                Special {
                    path: "etc/gone file".into(),
                    whiteout: true
                },
                Special {
                    path: "dev/null".into(),
                    whiteout: false
                },
                Special {
                    path: "dev/loop0".into(),
                    whiteout: false
                },
            ]
        );
    }

    #[test]
    fn only_plain_relative_paths_are_deleted() {
        assert!(safe_relative("etc/gone"));
        assert!(!safe_relative("../etc"));
        assert!(!safe_relative("etc/../../x"));
        assert!(!safe_relative("/etc"));
        assert!(!safe_relative(""));
        assert!(!safe_relative("etc//x"));
    }

    #[test]
    fn exclude_patterns_match_only_their_path() {
        assert_eq!(exclude_pattern("etc/a*b?[c]"), "etc/a\\*b\\?\\[c\\]");
        assert_eq!(exclude_pattern("usr/x y"), "usr/x y");
    }

    #[test]
    fn partition_from_sgdisk() {
        let info = "Partition GUID code: 4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709 (Linux x86-64 root (/))\n\
                    Partition unique GUID: 1C4D1B6A-0000-4000-8000-000000000000\n\
                    First sector: 1050624 (at 513.0 MiB)\n\
                    Last sector: 20971486 (at 10.0 GiB)\n\
                    Partition size: 19920863 sectors (9.5 GiB)\n";
        assert_eq!(partition_sectors(info), Some((1050624, 20971486)));
        assert_eq!(partition_sectors("nothing"), None);
        assert_eq!(ext4_size_kib(1050624, 20971486), 9960428);
        assert_eq!(ext4_size_kib(1050624, 20971486) % 4, 0);
    }

    #[test]
    fn uuids_are_checked() {
        assert_eq!(
            check_uuid("0B1C3A52-1f63-4a0f-9d3e-7f1b2c3d4e5f\n").unwrap(),
            "0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f"
        );
        assert!(check_uuid("0b1c3a52-1f63-4a0f-9d3e").is_err());
        assert!(check_uuid("0b1c3a52x1f63-4a0f-9d3e-7f1b2c3d4e5f").is_err());
    }

    #[test]
    fn the_stub_is_what_the_writer_rewrites() {
        // hitch-helper looks for `search.fs_uuid <uuid> root` in EFI/*/grub.cfg.
        let u = "0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f";
        assert!(esp_stub_cfg(u).starts_with(&format!("search.fs_uuid {u} root hd0,gpt2\n")));
        let signed = esp_install_script(true, u);
        assert!(signed.contains(&esp_stub_cfg(u)));
        assert!(signed.contains("$efi/BOOT/BOOTX64.EFI"));
        assert!(signed.contains("grubx64.efi.signed"));
        let plain = esp_install_script(false, u);
        assert!(plain.contains(&format!("search.fs_uuid {u} root hd0,gpt2\n")));
        assert!(!plain.contains("configfile"));
        assert!(plain.contains("grub-mkimage -O x86_64-efi"));
        assert!(!plain.contains("shim"));
        let debian = esp_install_script_for("debian", true, u);
        assert!(debian.contains("$efi/debian/shimx64.efi"));
        assert!(debian.contains("$efi/debian/grub.cfg"));
    }

    #[test]
    fn grub_probe_answers_with_the_new_uuid() {
        let s = grub_probe_stand_in("0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f");
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.contains("fs_uuid) echo 0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f ;;"));
        assert!(s.contains("${1#--target=}"));
    }

    /// Runs the stand-in and the EFI script through a real shell where there is one.
    #[cfg(unix)]
    #[test]
    fn stand_in_answers_in_a_shell() {
        let s = grub_probe_stand_in("0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f");
        let run = |args: &[&str]| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&s)
                .arg("grub-probe")
                .args(args)
                .output()
                .unwrap();
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
            )
        };
        assert_eq!(
            run(&["--device", "/dev/x", "--target=fs_uuid"]),
            (true, "0b1c3a52-1f63-4a0f-9d3e-7f1b2c3d4e5f\n".into())
        );
        assert_eq!(run(&["-t", "fs", "/"]), (true, "ext2\n".into()));
        assert_eq!(run(&["--target=abstraction", "/"]), (true, String::new()));
        assert!(!run(&["--target=partuuid"]).0);
        for signed in [true, false] {
            let out = std::process::Command::new("sh")
                .arg("-n")
                .arg("-c")
                .arg(esp_install_script(signed, "u"))
                .status()
                .unwrap();
            assert!(out.success(), "the EFI script parses (signed: {signed})");
        }
    }
}
