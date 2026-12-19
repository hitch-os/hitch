//! Making room on a drive for more systems: shrink the partition (NTFS: Windows, Windows To Go,
//! a data partition; on Linux also ext2/3/4 and single-device btrfs) that ends where the free
//! space would be, by what the systems need plus some room to grow, never below what its file
//! system holds plus a margin. Only the partition's end moves; its start and contents stay.
//!
//! Linux: on the partition itself (a loop device over exactly it, in a drive file):
//! `ntfsresize` (it moves data that lies past the new end, and refuses a hibernated or unclean
//! volume: never forced), `e2fsck -f -p` + `resize2fs`, or btrfs mounted and resized by the
//! kernel; then only that partition's end is moved in the table. Windows: the system's own
//! `Resize-Partition`, NTFS only.

use std::io::{Read, Seek, SeekFrom};

use anyhow::{Result, bail};
use hitch_core::gpt::{self, Partition, Table};

const MIB: u64 = 2048; // sectors
const GIB: u64 = 1024 * MIB;
/// A shrunk file system keeps at least this much free, or 15% of what it holds if more.
const MARGIN: u64 = 4 * GIB;
/// Room for each added system to grow into, when the NTFS partition can give it.
const GROW: u64 = 8 * GIB;

fn align_up(s: u64) -> u64 {
    s.div_ceil(MIB) * MIB
}

fn align_down(s: u64) -> u64 {
    s / MIB * MIB
}

/// A file system Hitch can shrink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fs {
    Ntfs,
    /// ext2, ext3 or ext4.
    Ext,
    /// btrfs on one device; its device id.
    Btrfs {
        devid: u64,
    },
}

impl Fs {
    pub fn name(self) -> &'static str {
        match self {
            Fs::Ntfs => "NTFS",
            Fs::Ext => "ext4",
            Fs::Btrfs { .. } => "btrfs",
        }
    }
}

fn sector_at<D: Read + Seek>(disk: &mut D, p: &Partition, at: u64) -> Result<[u8; 512]> {
    let mut b = [0u8; 512]; // a whole sector: raw Windows disks read nothing smaller
    if at + 512 > p.len_bytes() {
        return Ok(b);
    }
    disk.seek(SeekFrom::Start(p.offset_bytes() + at))?;
    disk.read_exact(&mut b)?;
    Ok(b)
}

/// The file system in `p`, when it is one Hitch can shrink. A btrfs spanning several devices
/// is not (`None`): its other parts may be elsewhere.
pub fn detect<D: Read + Seek>(disk: &mut D, p: &Partition) -> Result<Option<Fs>> {
    let boot = sector_at(disk, p, 0)?;
    if &boot[3..11] == b"NTFS    " {
        return Ok(Some(Fs::Ntfs));
    }
    // ext: the superblock at 1024, magic 0xEF53 at its byte 56.
    let sb = sector_at(disk, p, 1024)?;
    if sb[56..58] == [0x53, 0xEF] {
        return Ok(Some(Fs::Ext));
    }
    // btrfs: the superblock at 64 KiB, magic at 0x40, num_devices at 0x88, dev_item at 0xC9.
    let sb = sector_at(disk, p, 0x10000)?;
    if &sb[0x40..0x48] == b"_BHRfS_M" {
        let u64_at = |o: usize| u64::from_le_bytes(sb[o..o + 8].try_into().unwrap());
        if u64_at(0x88) != 1 {
            return Ok(None);
        }
        return Ok(Some(Fs::Btrfs {
            devid: u64_at(0xC9),
        }));
    }
    Ok(None)
}

/// A partition to shrink: its number and new last sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shrink {
    pub number: u32,
    pub offset_bytes: u64,
    pub new_last: u64,
    pub new_bytes: u64,
}

/// Where the space after `p` ends: the next partition's start or the end of the usable area.
fn gap_end(table: &Table, p: &Partition) -> u64 {
    table
        .partitions()
        .iter()
        .filter(|q| q.first_lba > p.last_lba)
        .map(|q| q.first_lba)
        .min()
        .unwrap_or(table.last_usable() + 1)
}

/// Choose the partition to shrink so that one free stretch of at least `need` sectors (and up to
/// `want`) follows it. `min_bytes(p)` is the smallest size its file system can take, or `None`
/// when it can't be shrunk. Partitions are tried from the end of the drive backwards.
pub fn choose(
    table: &Table,
    need: u64,
    want: u64,
    mut min_bytes: impl FnMut(&Partition) -> Result<Option<u64>>,
) -> Result<Shrink> {
    let mut parts = table.partitions();
    parts.sort_by_key(|p| std::cmp::Reverse(p.first_lba));
    let mut best_short: Option<u64> = None;
    let mut errors = Vec::new();
    for p in &parts {
        let min = match min_bytes(p) {
            Ok(Some(m)) => m.div_ceil(gpt::SECTOR),
            Ok(None) => continue,
            Err(e) => {
                errors.push(format!("partition {}: {e:#}", p.number));
                continue;
            }
        };
        let keep = min + MARGIN.max(min * 15 / 100);
        let end = gap_end(table, p);
        let lowest = align_up(p.first_lba + keep); // the new end, exclusive, at the earliest
        if lowest > p.last_lba {
            continue; // nothing to give
        }
        let available = end.saturating_sub(lowest);
        if available < need {
            best_short = Some(best_short.unwrap_or(0).max(available));
            continue;
        }
        let free = want.min(available);
        // The new end, exclusive, aligned so the free stretch starts on a MiB.
        let new_end = align_up(end - free).max(lowest);
        let new_end = if end - new_end < need {
            align_down(end - need)
        } else {
            new_end
        };
        if new_end < lowest || new_end > p.last_lba {
            continue;
        }
        return Ok(Shrink {
            number: p.number,
            offset_bytes: p.offset_bytes(),
            new_last: new_end - 1,
            new_bytes: (new_end - p.first_lba) * gpt::SECTOR,
        });
    }
    if !errors.is_empty() {
        bail!(
            "the partition to make smaller can't be shrunk: {}",
            errors.join("; ")
        );
    }
    match best_short {
        Some(s) => bail!(
            "not enough room even with a partition made smaller: the systems need {:.1} GiB, it can give {:.1} GiB (it keeps what it holds plus 15%, at least {} GiB)",
            need as f64 / GIB as f64,
            s as f64 / GIB as f64,
            MARGIN / GIB
        ),
        None => bail!(
            "not enough free space, and no partition on the drive Hitch can make smaller ({})",
            if cfg!(windows) {
                "on Windows: NTFS"
            } else {
                "NTFS, ext4 or btrfs"
            }
        ),
    }
}

/// Sectors to free: what the systems need (`need`), and with room to grow for each (`count`).
pub fn amounts(need: u64, count: usize) -> (u64, u64) {
    (need, need + GROW * count as u64)
}

#[cfg(any(target_os = "linux", test))]
/// `ntfsresize --info`'s smallest size: "You might resize at 5123456789 bytes or ...".
pub fn parse_min_size(out: &str) -> Option<u64> {
    let rest = out.split("You might resize at ").nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

#[cfg(any(target_os = "linux", test))]
/// `resize2fs -P`'s smallest size in blocks, times `dumpe2fs -h`'s block size.
pub fn parse_ext_min(resize2fs_p: &str, dumpe2fs_h: &str) -> Option<u64> {
    let blocks: u64 = resize2fs_p
        .lines()
        .find_map(|l| l.split("Estimated minimum size of the filesystem:").nth(1))?
        .trim()
        .parse()
        .ok()?;
    let block: u64 = dumpe2fs_h
        .lines()
        .find_map(|l| l.strip_prefix("Block size:"))?
        .trim()
        .parse()
        .ok()?;
    blocks.checked_mul(block)
}

#[cfg(any(target_os = "linux", test))]
/// `btrfs inspect-internal min-dev-size`: "5678901248 bytes (5.29GiB)".
pub fn parse_btrfs_min(out: &str) -> Option<u64> {
    out.split_whitespace().next()?.parse().ok()
}

#[cfg(target_os = "linux")]
pub mod linux {
    //! The file system tools on the partition: its own device node on a drive (checked against
    //! the table), a loop device over exactly it in a drive file.
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// Where the partition is: a drive (its node, e.g. /dev/sdb4) or a drive file.
    pub enum At<'a> {
        Disk(&'a str),
        File(&'a Path),
    }

    /// A device for one partition; a loop device is detached when dropped.
    struct PartDev {
        path: String,
        is_loop: bool,
    }
    impl Drop for PartDev {
        fn drop(&mut self) {
            if self.is_loop {
                let _ = Command::new("losetup").args(["-d", &self.path]).status();
            }
        }
    }

    /// The kernel's node for partition `p` of `disk`, checked to start and end where the table
    /// says (so a stale view of the table is never written through).
    fn node(disk: &str, p: &Partition) -> Result<String> {
        let name = disk.trim_start_matches("/dev/");
        let part = if name.ends_with(|c: char| c.is_ascii_digit()) {
            format!("{name}p{}", p.number)
        } else {
            format!("{name}{}", p.number)
        };
        let sys = PathBuf::from("/sys/class/block").join(&part);
        let read = |f: &str| -> Option<u64> {
            std::fs::read_to_string(sys.join(f))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        // sysfs counts 512-byte units whatever the drive's sector size.
        if read("start") != Some(p.first_lba) || read("size") != Some(p.last_lba - p.first_lba + 1)
        {
            bail!(
                "/dev/{part} doesn't match partition {} in the table; unplug the drive and plug it in again",
                p.number
            );
        }
        Ok(format!("/dev/{part}"))
    }

    fn open(at: &At, p: &Partition, read_only: bool) -> Result<PartDev> {
        let path = match at {
            At::Disk(d) => {
                return Ok(PartDev {
                    path: node(d, p)?,
                    is_loop: false,
                });
            }
            At::File(f) => f,
        };
        let mut c = Command::new("losetup");
        c.args(["--find", "--show"])
            .arg(format!("--offset={}", p.offset_bytes()))
            .arg(format!("--sizelimit={}", p.len_bytes()));
        if read_only {
            c.arg("--read-only");
        }
        let out = c.arg(path).output()?;
        if !out.status.success() {
            bail!("losetup: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(PartDev {
            path: String::from_utf8_lossy(&out.stdout).trim().to_string(),
            is_loop: true,
        })
    }

    /// Run a tool; its output (stdout + stderr) and exit code.
    fn run(tool: &str, args: &[&str], answer: Option<&[u8]>) -> Result<(String, i32)> {
        let mut child = Command::new(tool)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                let pkg = match tool {
                    "ntfsresize" => "ntfs-3g",
                    "btrfs" => "btrfs-progs",
                    _ => "e2fsprogs",
                };
                anyhow::anyhow!("{tool} (from {pkg}) is needed: {e}")
            })?;
        if let (Some(a), Some(mut i)) = (answer, child.stdin.take()) {
            use std::io::Write;
            let _ = i.write_all(a);
        }
        let out = child.wait_with_output()?;
        Ok((
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            out.status.code().unwrap_or(-1),
        ))
    }

    /// The lines of a tool's output that say why it stopped.
    fn why(text: &str) -> String {
        text.lines()
            .filter(|l| {
                let l = l.to_ascii_lowercase();
                l.contains("hibernat")
                    || l.contains("unclean")
                    || l.contains("chkdsk")
                    || l.contains("error")
                    || l.contains("fail")
                    || l.contains("no space")
                    || l.contains("too small")
            })
            .take(3)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn ntfsresize(args: &[&str], dev: &str) -> Result<String> {
        let mut all = args.to_vec();
        all.push(dev);
        // It asks before it writes; this is the answer to that question only.
        let (text, code) = run("ntfsresize", &all, Some(b"y\n"))?;
        if code != 0 {
            let hint = if text.to_ascii_lowercase().contains("hibernat") {
                " Start that Windows, then shut it down fully (hold Shift while choosing Shut down) or turn off Fast Startup, and try again."
            } else if text.contains("chkdsk") || text.to_ascii_lowercase().contains("unclean") {
                " Start that Windows and let it check the disk (chkdsk /f), then try again."
            } else {
                ""
            };
            bail!("ntfsresize refused: {}{hint}", why(&text).trim());
        }
        Ok(text)
    }

    /// A btrfs mounted in a folder of its own while it lives; unmounted when dropped.
    struct Mounted(PathBuf);
    impl Mounted {
        fn new(dev: &str) -> Result<Self> {
            let dir = std::env::temp_dir().join(format!("hitch-shrink-{}", std::process::id()));
            std::fs::create_dir_all(&dir)?;
            let (text, code) = run(
                "mount",
                &["-t", "btrfs", dev, &dir.display().to_string()],
                None,
            )?;
            if code != 0 {
                let _ = std::fs::remove_dir(&dir);
                bail!("mounting the btrfs partition failed: {}", text.trim());
            }
            Ok(Mounted(dir))
        }
        fn dir(&self) -> String {
            self.0.display().to_string()
        }
    }
    impl Drop for Mounted {
        fn drop(&mut self) {
            let _ = Command::new("umount").arg(&self.0).status();
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn ext_min(dev: &str) -> Result<u64> {
        let (p, code) = run("resize2fs", &["-P", dev], None)?;
        if code != 0 {
            bail!("resize2fs gave no smallest size: {}", p.trim());
        }
        let (h, _) = run("dumpe2fs", &["-h", dev], None)?;
        parse_ext_min(&p, &h).ok_or_else(|| anyhow::anyhow!("resize2fs gave no smallest size"))
    }

    /// The smallest size the file system in `p` can take, or `None` when it can't be shrunk.
    pub fn min_bytes(at: &At, p: &Partition, fs: Option<Fs>) -> Result<Option<u64>> {
        let Some(fs) = fs else { return Ok(None) };
        let dev = open(at, p, !matches!(fs, Fs::Btrfs { .. }))?;
        Ok(Some(match fs {
            Fs::Ntfs => {
                let out = ntfsresize(&["--info", "--no-progress-bar"], &dev.path)?;
                parse_min_size(&out)
                    .ok_or_else(|| anyhow::anyhow!("ntfsresize gave no smallest size"))?
            }
            Fs::Ext => ext_min(&dev.path)?,
            Fs::Btrfs { .. } => {
                let m = Mounted::new(&dev.path)?;
                let (out, code) = run(
                    "btrfs",
                    &["inspect-internal", "min-dev-size", &m.dir()],
                    None,
                )?;
                if code != 0 {
                    bail!("btrfs gave no smallest size: {}", out.trim());
                }
                parse_btrfs_min(&out).ok_or_else(|| {
                    anyhow::anyhow!("btrfs gave no smallest size ({})", out.trim())
                })?
            }
        }))
    }

    /// Shrink the file system to `s.new_bytes`. The table is changed by the caller.
    pub fn shrink_fs(at: &At, p: &Partition, fs: Fs, s: &Shrink) -> Result<()> {
        let dev = open(at, p, false)?;
        let size = s.new_bytes.to_string();
        match fs {
            Fs::Ntfs => {
                ntfsresize(
                    &["--no-action", "--no-progress-bar", "--size", &size],
                    &dev.path,
                )?;
                ntfsresize(&["--no-progress-bar", "--size", &size], &dev.path)?;
            }
            Fs::Ext => {
                // resize2fs shrinks only a freshly checked file system. -p fixes only what is
                // safe without asking; anything else stops here, unchanged by resize2fs.
                let (text, code) = run("e2fsck", &["-f", "-p", &dev.path], None)?;
                if code >= 2 {
                    bail!(
                        "the ext4 file system has errors e2fsck won't fix on its own ({}). Start that Linux and let it check the disk, then try again.",
                        why(&text).trim()
                    );
                }
                let k = format!("{}K", s.new_bytes / 1024);
                let (text, code) = run("resize2fs", &[&dev.path, &k], None)?;
                if code != 0 {
                    bail!("resize2fs refused: {}", text.trim());
                }
            }
            Fs::Btrfs { devid } => {
                let m = Mounted::new(&dev.path)?;
                let to = format!("{devid}:{size}");
                let (text, code) = run("btrfs", &["filesystem", "resize", &to, &m.dir()], None)?;
                if code != 0 {
                    bail!("btrfs refused to shrink: {}", text.trim());
                }
                drop(m);
            }
        }
        // The file system must now end within the new partition.
        let fs_now = min_end(&dev.path, fs)?;
        if let Some(end) = fs_now
            && end > s.new_bytes
        {
            bail!(
                "the {} file system still ends past the new size; stopping",
                fs.name()
            );
        }
        Ok(())
    }

    /// Where the file system ends now, in bytes, when the tools say.
    fn min_end(dev: &str, fs: Fs) -> Result<Option<u64>> {
        Ok(match fs {
            Fs::Ext => {
                let (h, _) = run("dumpe2fs", &["-h", dev], None)?;
                let get = |k: &str| -> Option<u64> {
                    h.lines()
                        .find_map(|l| l.strip_prefix(k))?
                        .trim()
                        .parse()
                        .ok()
                };
                get("Block count:")
                    .zip(get("Block size:"))
                    .map(|(a, b)| a * b)
            }
            _ => None,
        })
    }
}

#[cfg(windows)]
pub mod windows {
    //! Windows' own Resize-Partition (it moves what it can and updates the table itself).
    use super::*;

    fn ps(script: &str) -> Result<String> {
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(text)
    }

    fn select(disk: u32, offset: u64) -> String {
        format!("Get-Partition -DiskNumber {disk} | Where-Object {{ $_.Offset -eq {offset} }}")
    }

    /// The smallest size Windows can shrink the NTFS in `p` to, or `None` when it isn't NTFS
    /// (Windows can't shrink other file systems).
    pub fn min_bytes(disk: u32, p: &Partition, fs: Option<Fs>) -> Result<Option<u64>> {
        if fs != Some(Fs::Ntfs) {
            return Ok(None);
        }
        let out = ps(&format!(
            "$ErrorActionPreference='Stop'; ({} | Get-PartitionSupportedSize).SizeMin",
            select(disk, p.offset_bytes())
        ))?;
        Ok(Some(out.parse().map_err(|_| {
            anyhow::anyhow!("Windows gave no smallest size ({out})")
        })?))
    }

    pub fn shrink(disk: u32, s: &Shrink) -> Result<()> {
        ps(&format!(
            "$ErrorActionPreference='Stop'; {} | Resize-Partition -Size {}",
            select(disk, s.offset_bytes),
            s.new_bytes
        ))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hitch_core::gpt::BASIC_DATA_TYPE;

    fn table(parts: &[(u64, u64)], sectors: u64) -> Table {
        let mut t = Table::new_empty(sectors, [7; 16]).unwrap();
        for (i, (f, l)) in parts.iter().enumerate() {
            t.add(BASIC_DATA_TYPE, [i as u8 + 1; 16], *f, *l, "p")
                .unwrap();
        }
        t
    }

    #[test]
    fn the_ntfs_partition_before_the_free_space_gives_what_is_needed() {
        // ESP, then a 60 GiB NTFS (Windows uses 10 GiB), filling the drive.
        let sectors = 2048 + 512 * MIB + 60 * GIB + 2048;
        let t = table(
            &[
                (2048, 2048 + 512 * MIB - 1),
                (2048 + 512 * MIB, sectors - 34),
            ],
            sectors,
        );
        let used = 10 * GIB * gpt::SECTOR;
        let min = |p: &Partition| Ok((p.number == 2).then_some(used));
        let (need, want) = amounts(12 * GIB, 1);
        let s = choose(&t, need, want, min).unwrap();
        assert_eq!(s.number, 2);
        // Room to grow given: 20 GiB freed.
        let end = t.last_usable() + 1;
        assert!(end - (s.new_last + 1) >= want - MIB && end - (s.new_last + 1) <= want);
        assert_eq!(
            (s.new_last + 1) % MIB,
            0,
            "the free stretch starts on a MiB"
        );
        assert_eq!(
            s.new_bytes,
            (s.new_last + 1 - (2048 + 512 * MIB)) * gpt::SECTOR
        );
        // Windows keeps what it uses plus the margin.
        assert!(s.new_bytes >= used + MARGIN * gpt::SECTOR);
    }

    #[test]
    fn only_what_is_needed_when_there_is_no_room_to_grow() {
        // 30 GiB NTFS using 10: it can give 30 - 10 - 4 = 16 GiB; 12 needed, 20 wanted.
        let sectors = 2048 + 30 * GIB + 2048;
        let t = table(&[(2048, sectors - 34)], sectors);
        let used = 10 * GIB * gpt::SECTOR;
        let (need, want) = amounts(12 * GIB, 1);
        let s = choose(&t, need, want, |_| Ok(Some(used))).unwrap();
        let freed = t.last_usable() + 1 - (s.new_last + 1);
        assert!(freed >= need, "{freed}");
        assert!(s.new_bytes >= used + MARGIN * gpt::SECTOR);
    }

    #[test]
    fn refusals_say_why() {
        let sectors = 2048 + 20 * GIB + 2048;
        let t = table(&[(2048, sectors - 34)], sectors);
        // Windows uses 10 of 20 GiB: 6 to give, 12 needed.
        let e = choose(&t, 12 * GIB, 20 * GIB, |_| Ok(Some(10 * GIB * gpt::SECTOR))).unwrap_err();
        assert!(e.to_string().contains("can give 6.0 GiB"), "{e}");
        // Not NTFS.
        let e = choose(&t, 12 * GIB, 20 * GIB, |_| Ok(None)).unwrap_err();
        assert!(e.to_string().contains("no partition"), "{e}");
        // Hibernated: the tool's reason comes through.
        let e = choose(&t, 12 * GIB, 20 * GIB, |_| {
            bail!("ntfsresize refused: hibernated")
        })
        .unwrap_err();
        assert!(e.to_string().contains("hibernated"), "{e}");
    }

    #[test]
    fn a_partition_followed_by_another_is_not_chosen_when_its_gap_is_too_small() {
        // NTFS, then an ext4 right after it: shrinking the NTFS frees space between them.
        let sectors = 2048 + 40 * GIB + 10 * GIB + 2048;
        let ntfs_end = 2048 + 40 * GIB;
        let t = table(&[(2048, ntfs_end - 1), (ntfs_end, sectors - 34)], sectors);
        let min = |p: &Partition| Ok((p.number == 1).then_some(5 * GIB * gpt::SECTOR));
        let s = choose(&t, 12 * GIB, 20 * GIB, min).unwrap();
        assert_eq!(s.number, 1);
        assert!(s.new_last < ntfs_end - 12 * GIB);
    }

    #[test]
    fn ext_and_btrfs_smallest_sizes_are_read() {
        let p =
            "resize2fs 1.47.0 (5-Feb-2023)\nEstimated minimum size of the filesystem: 1310720\n";
        let h = "Filesystem volume name:   hitch-root\nBlock count:              4980736\nBlock size:               4096\n";
        assert_eq!(parse_ext_min(p, h), Some(1310720 * 4096));
        assert_eq!(parse_ext_min("nothing", h), None);
        assert_eq!(
            parse_btrfs_min("5678901248 bytes (5.29GiB)\n"),
            Some(5678901248)
        );
        assert_eq!(parse_btrfs_min("ERROR: not a btrfs"), None);
    }

    #[test]
    fn file_systems_are_told_apart_by_their_superblocks() {
        let sectors = 2048 + 3 * 2048 * 4 + 2048;
        let t = table(
            &[
                (2048, 2048 + 2048 - 1),
                (4096, 4096 + 2048 - 1),
                (6144, 6144 + 2048 - 1),
                (8192, 8192 + 2048 - 1),
            ],
            sectors,
        );
        let mut disk = vec![0u8; sectors as usize * 512];
        let parts = t.partitions();
        let at = |n: usize| parts[n].offset_bytes() as usize;
        disk[at(0) + 3..at(0) + 11].copy_from_slice(b"NTFS    ");
        disk[at(1) + 1024 + 56..at(1) + 1024 + 58].copy_from_slice(&[0x53, 0xEF]);
        let sb = at(2) + 0x10000;
        disk[sb + 0x40..sb + 0x48].copy_from_slice(b"_BHRfS_M");
        disk[sb + 0x88..sb + 0x90].copy_from_slice(&1u64.to_le_bytes());
        disk[sb + 0xC9..sb + 0xD1].copy_from_slice(&3u64.to_le_bytes());
        let mut d = std::io::Cursor::new(disk);
        let found: Vec<_> = parts.iter().map(|p| detect(&mut d, p).unwrap()).collect();
        assert_eq!(
            found,
            [
                Some(Fs::Ntfs),
                Some(Fs::Ext),
                Some(Fs::Btrfs { devid: 3 }),
                None
            ]
        );
        // A btrfs over two devices is left alone.
        d.get_mut()[sb + 0x88..sb + 0x90].copy_from_slice(&2u64.to_le_bytes());
        assert_eq!(detect(&mut d, &parts[2]).unwrap(), None);
    }

    #[test]
    fn ntfsresize_smallest_size_is_read() {
        let out = "ntfsresize v2022.10.3\nDevice name        : /dev/loop3\nNTFS volume version: 3.1\n\
            Space in use       : 5321 MB (21.6%)\nYou might resize at 5320148992 bytes or 5321 MB (freeing 18832 MB).\n";
        assert_eq!(parse_min_size(out), Some(5_320_148_992));
        assert_eq!(parse_min_size("nothing"), None);
    }
}
