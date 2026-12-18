//! Making room on a drive for more systems: shrink the NTFS partition (Windows, Windows To Go, a
//! data partition) that ends where the free space would be, by what the systems need plus some
//! room to grow, never below what Windows itself needs plus a margin.
//!
//! Linux: `ntfsresize` on a loop device covering exactly that partition (it moves data that lies
//! past the new end, and refuses a hibernated or unclean volume: never forced), then only that
//! partition's end is moved in the table. Windows: the system's own `Resize-Partition`.

use std::io::{Read, Seek, SeekFrom};

use anyhow::{Result, bail};
use hitch_core::gpt::{self, Partition, Table};

const MIB: u64 = 2048; // sectors
const GIB: u64 = 1024 * MIB;
/// Windows keeps at least this much free after a shrink, or 15% of what it uses if more.
const MARGIN: u64 = 4 * GIB;
/// Room for each added system to grow into, when the NTFS partition can give it.
const GROW: u64 = 8 * GIB;

fn align_up(s: u64) -> u64 {
    s.div_ceil(MIB) * MIB
}

fn align_down(s: u64) -> u64 {
    s / MIB * MIB
}

/// Whether the partition starting at `offset` holds NTFS (its boot sector's OEM id).
pub fn is_ntfs<D: Read + Seek>(disk: &mut D, p: &Partition) -> Result<bool> {
    let mut b = [0u8; 512]; // a whole sector: raw Windows disks read nothing smaller
    disk.seek(SeekFrom::Start(p.offset_bytes()))?;
    disk.read_exact(&mut b)?;
    Ok(&b[3..11] == b"NTFS    ")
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

/// Choose the NTFS partition to shrink so that one free stretch of at least `need` sectors (and
/// up to `want`) follows it. `min_bytes(p)` is the smallest size its file system can take, or
/// `None` when `p` is not NTFS. Partitions are tried from the end of the drive backwards.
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
            "a Windows partition on the drive can't be shrunk: {}",
            errors.join("; ")
        );
    }
    match best_short {
        Some(s) => bail!(
            "not enough room even with a Windows partition shrunk: the systems need {:.1} GiB, it can give {:.1} GiB (Windows keeps what it uses plus {} GiB)",
            need as f64 / GIB as f64,
            s as f64 / GIB as f64,
            MARGIN / GIB
        ),
        None => bail!("not enough free space, and no NTFS partition on the drive to shrink"),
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

#[cfg(target_os = "linux")]
pub mod linux {
    //! ntfsresize through a loop device that covers exactly one partition of the drive (or of
    //! a drive file).
    use super::*;
    use std::path::Path;
    use std::process::{Command, Stdio};

    struct Loop(String);
    impl Drop for Loop {
        fn drop(&mut self) {
            let _ = Command::new("losetup").args(["-d", &self.0]).status();
        }
    }

    fn attach(path: &Path, offset: u64, len: u64, read_only: bool) -> Result<Loop> {
        let mut c = Command::new("losetup");
        c.args(["--find", "--show"])
            .arg(format!("--offset={offset}"))
            .arg(format!("--sizelimit={len}"));
        if read_only {
            c.arg("--read-only");
        }
        let out = c.arg(path).output()?;
        if !out.status.success() {
            bail!("losetup: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(Loop(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ))
    }

    fn ntfsresize(args: &[&str], dev: &str) -> Result<String> {
        let mut child = Command::new("ntfsresize")
            .args(args)
            .arg(dev)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| anyhow::anyhow!("ntfsresize (from ntfs-3g) is needed: {e}"))?;
        // It asks before it writes; this is the answer to that question only.
        if let Some(mut i) = child.stdin.take() {
            use std::io::Write;
            let _ = i.write_all(b"y\n");
        }
        let out = child.wait_with_output()?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !out.status.success() {
            let why = text
                .lines()
                .filter(|l| {
                    let l = l.to_ascii_lowercase();
                    l.contains("hibernat")
                        || l.contains("unclean")
                        || l.contains("chkdsk")
                        || l.contains("error")
                        || l.contains("fail")
                })
                .take(3)
                .collect::<Vec<_>>()
                .join(" ");
            let hint = if text.to_ascii_lowercase().contains("hibernat") {
                " Start that Windows, then shut it down fully (hold Shift while choosing Shut down) or turn off Fast Startup, and try again."
            } else if text.contains("chkdsk") || text.to_ascii_lowercase().contains("unclean") {
                " Start that Windows and let it check the disk (chkdsk /f), then try again."
            } else {
                ""
            };
            bail!("ntfsresize refused: {}{hint}", why.trim());
        }
        Ok(text)
    }

    /// The smallest size the NTFS in `p` can take, or `None` when it isn't NTFS.
    pub fn min_bytes(path: &Path, p: &Partition, ntfs: bool) -> Result<Option<u64>> {
        if !ntfs {
            return Ok(None);
        }
        let l = attach(path, p.offset_bytes(), p.len_bytes(), true)?;
        let out = ntfsresize(&["--info", "--no-progress-bar"], &l.0)?;
        Ok(Some(parse_min_size(&out).ok_or_else(|| {
            anyhow::anyhow!("ntfsresize gave no smallest size")
        })?))
    }

    /// Shrink the NTFS to `s.new_bytes` (a dry run first). The table is changed by the caller.
    pub fn shrink_fs(path: &Path, p: &Partition, s: &Shrink) -> Result<()> {
        let l = attach(path, p.offset_bytes(), p.len_bytes(), false)?;
        let size = s.new_bytes.to_string();
        ntfsresize(&["--no-action", "--no-progress-bar", "--size", &size], &l.0)?;
        ntfsresize(&["--no-progress-bar", "--size", &size], &l.0)?;
        Ok(())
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

    /// The smallest size Windows can shrink the NTFS in `p` to, or `None` when it isn't NTFS.
    pub fn min_bytes(disk: u32, p: &Partition, ntfs: bool) -> Result<Option<u64>> {
        if !ntfs {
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
        assert!(e.to_string().contains("no NTFS"), "{e}");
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
    fn ntfsresize_smallest_size_is_read() {
        let out = "ntfsresize v2022.10.3\nDevice name        : /dev/loop3\nNTFS volume version: 3.1\n\
            Space in use       : 5321 MB (21.6%)\nYou might resize at 5320148992 bytes or 5321 MB (freeing 18832 MB).\n";
        assert_eq!(parse_min_size(out), Some(5_320_148_992));
        assert_eq!(parse_min_size("nothing"), None);
    }
}
