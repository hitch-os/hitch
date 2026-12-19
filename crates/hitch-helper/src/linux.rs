//! Drive discovery on Linux via `lsblk --json`.
//!
//! TODO: switch discovery and device opening to udisks2 over D-Bus (zbus) so the
//! helper no longer needs to run as root; polkit then asks the user per write.

use anyhow::{Context, Result, bail};
use hitch_core::{Bus, Drive, DriveId, Layout, PartitionTable};
use serde::Deserialize;
use std::process::Command;

/// Mount points that mark a disk as the running system's.
const SYSTEM_MOUNTS: [&str; 5] = ["/", "/boot", "/boot/efi", "/efi", "[SWAP]"];

#[derive(Debug, Deserialize)]
struct Lsblk {
    blockdevices: Vec<Dev>,
}

#[derive(Debug, Deserialize)]
struct Dev {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
    model: Option<String>,
    tran: Option<String>,
    #[serde(default, deserialize_with = "bool_or_int")]
    rm: bool,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    fstype: Option<String>,
    /// Bytes its file system holds; only while it is mounted.
    #[serde(default)]
    fsused: Option<u64>,
    /// The partition table type ("gpt", "dos"), on disks.
    #[serde(default)]
    pttype: Option<String>,
    /// A partition's first sector (512-byte units).
    #[serde(default)]
    start: Option<u64>,
    #[serde(default)]
    children: Vec<Dev>,
}

/// Older lsblk prints `rm` as "0"/"1", newer as true/false.
fn bool_or_int<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V {
        B(bool),
        S(String),
        N(u8),
    }
    Ok(match V::deserialize(d)? {
        V::B(b) => b,
        V::S(s) => s == "1",
        V::N(n) => n == 1,
    })
}

pub fn list_drives() -> Result<Vec<Drive>> {
    const COLUMNS: &str = "PATH,TYPE,SIZE,MODEL,TRAN,RM,MOUNTPOINTS,FSTYPE,PTTYPE,START";
    let run = |columns: &str| {
        Command::new("lsblk")
            .args(["--json", "--bytes", "--tree", "--output", columns])
            .output()
            .context("running lsblk")
    };
    // FSUSED needs util-linux 2.33 (2019); without it, listing goes on without.
    let mut out = run(&format!("{COLUMNS},FSUSED"))?;
    if !out.status.success() {
        out = run(COLUMNS)?;
    }
    if !out.status.success() {
        bail!(
            "lsblk failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_lsblk(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_lsblk(json: &str) -> Result<Vec<Drive>> {
    let parsed: Lsblk = serde_json::from_str(json).context("parsing lsblk output")?;
    Ok(parsed
        .blockdevices
        .into_iter()
        .filter(|d| d.kind == "disk")
        .filter(|d| !d.path.starts_with("/dev/loop") && !d.path.starts_with("/dev/zram"))
        .map(to_drive)
        .collect())
}

fn mounts_of(d: &Dev, out: &mut Vec<String>) {
    out.extend(d.mountpoints.iter().flatten().cloned());
    for c in &d.children {
        mounts_of(c, out);
    }
}

fn to_drive(d: Dev) -> Drive {
    let layout = layout_of(&d);
    let mut mountpoints = Vec::new();
    mounts_of(&d, &mut mountpoints);
    let is_system_disk = mountpoints
        .iter()
        .any(|m| SYSTEM_MOUNTS.contains(&m.as_str()));

    let bus = match d.tran.as_deref() {
        Some("usb") => Bus::Usb,
        Some("sata") | Some("ata") => Bus::Sata,
        Some("nvme") => Bus::Nvme,
        _ if d.path.starts_with("/dev/nvme") => Bus::Nvme,
        _ => Bus::Other,
    };

    let mut warnings = Vec::new();
    if !d.children.is_empty() {
        warnings.push(format!("{} partitions", d.children.len()));
    }
    if d.children
        .iter()
        .any(|c| c.fstype.as_deref() == Some("ntfs") || c.fstype.as_deref() == Some("BitLocker"))
    {
        warnings.push("Contains Windows or NTFS data".into());
    }
    let user_mounts: Vec<&String> = mountpoints
        .iter()
        .filter(|m| !SYSTEM_MOUNTS.contains(&m.as_str()))
        .collect();
    if !is_system_disk && !user_mounts.is_empty() {
        warnings.push("Mounted".into());
    }

    Drive {
        id: DriveId(d.path),
        model: d
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "Unknown drive".into()),
        size_bytes: d.size.unwrap_or(0),
        bus,
        removable: d.rm || bus == Bus::Usb,
        is_system_disk,
        mountpoints,
        warnings,
        layout,
    }
}

/// The partition table and the largest free stretch, from what lsblk says.
fn layout_of(d: &Dev) -> Option<Layout> {
    let size = d.size?;
    let table = match d.pttype.as_deref() {
        Some("gpt") => PartitionTable::Gpt,
        Some("dos") => PartitionTable::Mbr,
        Some(_) => return None,
        None if d.children.is_empty() => PartitionTable::None,
        None => return None,
    };
    let mut parts = Vec::new();
    for c in &d.children {
        parts.push((c.start? * 512, c.size?));
    }
    // What `add --make-room` can shrink here (room.rs): NTFS, ext2/3/4, btrfs.
    let shrinkable = |c: &&Dev| -> Option<&'static str> {
        match c.fstype.as_deref()? {
            "ntfs" => Some("ntfs"),
            "ext2" | "ext3" | "ext4" => Some("ext4"),
            "btrfs" => Some("btrfs"),
            _ => None,
        }
    };
    let ntfs = d
        .children
        .iter()
        .filter(|c| shrinkable(c).is_some() && c.size.is_some())
        .max_by_key(|c| c.size);
    Some(Layout {
        table,
        largest_free_bytes: hitch_core::drive::largest_free(size, &parts),
        shrinkable_bytes: ntfs.and_then(|c| c.size).unwrap_or(0),
        shrinkable_used_bytes: ntfs.and_then(|c| c.fsused),
        shrinkable_fs: ntfs.as_ref().and_then(shrinkable).map(String::from),
    })
}

/// Hitch's images use 512-byte sectors; a drive that reports another logical sector size
/// would not read the image's partition table. Checked before anything is written.
pub fn check_sector_size(drive: &Drive) -> Result<()> {
    let name = drive
        .id
        .0
        .strip_prefix("/dev/")
        .ok_or_else(|| anyhow::anyhow!("{} is not a /dev path", drive.id.0))?;
    let path = format!("/sys/block/{name}/queue/logical_block_size");
    let size = std::fs::read_to_string(&path).with_context(|| format!("reading {path}"))?;
    match size.trim() {
        "512" => Ok(()),
        other => bail!(
            "{} uses {other}-byte sectors; Hitch can only write drives with 512-byte sectors",
            drive.id.0
        ),
    }
}

/// Whether this process has effective UID 0 (root).
pub fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|v| v.split_whitespace().nth(1))
                .map(|u| u == "0")
        })
        .unwrap_or(false)
}

/// Unmount every mounted partition of `disk` before writing.
pub fn unmount_all(drive: &Drive) -> Result<()> {
    for m in &drive.mountpoints {
        if m == "[SWAP]" {
            continue;
        }
        let status = Command::new("umount")
            .arg(m)
            .status()
            .with_context(|| format!("umount {m}"))?;
        if !status.success() {
            bail!("could not unmount {m}; close any files open on it and try again");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "blockdevices": [
        {"path":"/dev/nvme0n1","type":"disk","size":512110190592,"model":"Samsung SSD 990 PRO","tran":"nvme","rm":false,"mountpoints":[null],"fstype":null,
         "children":[
           {"path":"/dev/nvme0n1p1","type":"part","size":536870912,"model":null,"tran":"nvme","rm":false,"mountpoints":["/boot/efi"],"fstype":"vfat"},
           {"path":"/dev/nvme0n1p2","type":"part","size":511571771392,"model":null,"tran":"nvme","rm":false,"mountpoints":["/"],"fstype":"ext4"}
         ]},
        {"path":"/dev/sdb","type":"disk","size":64023257088,"model":"SanDisk Extreme  ","tran":"usb","rm":"1","mountpoints":[null],"fstype":null,
         "children":[
           {"path":"/dev/sdb1","type":"part","size":64022208512,"model":null,"tran":"usb","rm":"1","mountpoints":["/media/me/STICK"],"fstype":"exfat"}
         ]},
        {"path":"/dev/loop0","type":"loop","size":4096,"model":null,"tran":null,"rm":false,"mountpoints":["/snap/core"],"fstype":"squashfs"}
      ]
    }"#;

    #[test]
    fn parses_disks_and_flags_system_disk() {
        let drives = parse_lsblk(SAMPLE).unwrap();
        assert_eq!(drives.len(), 2);

        let sys = &drives[0];
        assert!(sys.is_system_disk);
        assert_eq!(sys.bus, Bus::Nvme);
        assert!(!sys.is_selectable());

        let usb = &drives[1];
        assert!(!usb.is_system_disk);
        assert!(usb.removable);
        assert_eq!(usb.bus, Bus::Usb);
        assert_eq!(usb.model, "SanDisk Extreme");
        assert!(usb.warnings.iter().any(|w| w == "Mounted"));
        // No PTTYPE/START in this (older lsblk) sample: the layout is unknown.
        assert!(usb.layout.is_none());
    }

    #[test]
    fn layout_from_partition_starts() {
        let json = r#"{"blockdevices":[
          {"path":"/dev/sdc","type":"disk","size":32212254720,"model":"Stick","tran":"usb","rm":true,"mountpoints":[null],"pttype":"gpt",
           "children":[
             {"path":"/dev/sdc1","type":"part","size":536870912,"start":2048,"mountpoints":[null],"fstype":"vfat"},
             {"path":"/dev/sdc2","type":"part","size":10737418240,"start":1050624,"mountpoints":[null],"fstype":"ext4"},
             {"path":"/dev/sdc3","type":"part","size":4294967296,"start":22022144,"mountpoints":["/media/x"],"fstype":"ntfs","fsused":1000000000}
           ]},
          {"path":"/dev/sdd","type":"disk","size":16106127360,"model":"Blank","tran":"usb","rm":true,"mountpoints":[null]},
          {"path":"/dev/sde","type":"disk","size":16106127360,"model":"Old","tran":"usb","rm":true,"mountpoints":[null],"pttype":"dos",
           "children":[{"path":"/dev/sde1","type":"part","size":16105078784,"start":2048,"mountpoints":[null],"fstype":"vfat"}]}
        ]}"#;
        let d = parse_lsblk(json).unwrap();
        let l = d[0].layout.as_ref().unwrap();
        assert_eq!(l.table, PartitionTable::Gpt);
        // 30 GiB disk; 0.5 + 10 GiB used from 1 MiB on; the last MiB kept.
        assert_eq!(
            l.largest_free_bytes,
            32212254720 - (1 << 20) - 536870912 - 10737418240 - 4294967296 - (1 << 20)
        );
        // The largest partition Hitch can shrink: the ext4 one (what it holds unknown: unmounted).
        assert_eq!(l.shrinkable_bytes, 10737418240);
        assert_eq!(l.shrinkable_used_bytes, None);
        assert_eq!(l.shrinkable_fs.as_deref(), Some("ext4"));
        assert_eq!(d[1].layout.as_ref().unwrap().table, PartitionTable::None);
        assert_eq!(d[2].layout.as_ref().unwrap().table, PartitionTable::Mbr);
        assert_eq!(d[2].layout.as_ref().unwrap().largest_free_bytes, 0);
    }
}
