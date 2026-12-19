//! Target drives as reported by the privileged helper.

use serde::{Deserialize, Serialize};

/// Platform path of a whole disk: `/dev/sdb` on Linux, `\\.\PhysicalDrive2` on Windows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DriveId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bus {
    Usb,
    Sata,
    Nvme,
    Other,
    /// A virtual disk file (`.vhdx`, `.qcow2`, `.vmdk`, `.img`) the app writes itself; the
    /// helper never lists one. Its id is `vdisk:<path>`.
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drive {
    pub id: DriveId,
    pub model: String,
    pub size_bytes: u64,
    pub bus: Bus,
    pub removable: bool,
    /// The disk the running OS lives on. Never a valid target.
    pub is_system_disk: bool,
    /// Mount points currently in use on this disk (must be unmounted before writing).
    pub mountpoints: Vec<String>,
    /// Hints such as "contains Windows" for the confirmation screen.
    pub warnings: Vec<String>,
    /// Its partition table and free space, for adding systems next to what is on it.
    /// Absent when the helper could not tell (older helpers, virtual disks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<Layout>,
}

/// What a drive's partition table says about room for more systems.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub table: PartitionTable,
    /// The largest unallocated stretch, in whole MiB (as bytes).
    pub largest_free_bytes: u64,
    /// The largest partition `hitch-helper add --make-room` may shrink (0: none): NTFS, and on
    /// Linux also ext2/3/4 and btrfs. How much it can give depends on what it holds; the helper
    /// finds out.
    #[serde(default, alias = "shrinkable_bytes")]
    pub shrinkable_bytes: u64,
    /// What its file system holds, when known (on Linux only while it is mounted): for
    /// estimating how much it can give. The helper finds the exact amount when writing.
    #[serde(default, alias = "shrinkable_used_bytes")]
    pub shrinkable_used_bytes: Option<u64>,
    /// Its file system: "ntfs", "ext4" (also ext2/3) or "btrfs".
    #[serde(default)]
    pub shrinkable_fs: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartitionTable {
    Gpt,
    Mbr,
    /// A blank drive.
    None,
}

const MIB: u64 = 1 << 20;

/// The largest unallocated stretch of a disk of `size` bytes holding partitions at
/// (start, length) in bytes: whole MiB, keeping the first MiB and the last MiB (the partition
/// tables) out.
pub fn largest_free(size: u64, parts: &[(u64, u64)]) -> u64 {
    let end = (size / MIB).saturating_sub(1) * MIB;
    let mut parts: Vec<(u64, u64)> = parts.to_vec();
    parts.sort();
    let mut at = MIB;
    let mut best = 0;
    for (start, len) in parts.into_iter().chain([(end, 0)]) {
        let from = at.div_ceil(MIB) * MIB;
        let to = start.min(end) / MIB * MIB;
        best = best.max(to.saturating_sub(from));
        at = at.max(start + len);
    }
    best
}

impl Drive {
    /// Whether the GUI may offer this drive at all.
    pub fn is_selectable(&self) -> bool {
        !self.is_system_disk
    }

    pub fn is_internal(&self) -> bool {
        !self.removable && self.bus != Bus::Usb && self.bus != Bus::File
    }

    /// A virtual disk file rather than a real drive.
    pub fn is_virtual(&self) -> bool {
        self.bus == Bus::File
    }

    /// A virtual disk file at `path`, `size_bytes` big (the size the system sees; the file
    /// itself only grows as it fills, except for raw `.img`).
    pub fn virtual_disk(path: &str, size_bytes: u64) -> Drive {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
        Drive {
            id: DriveId(format!("{VIRTUAL_PREFIX}{path}")),
            model: name,
            size_bytes,
            bus: Bus::File,
            removable: true,
            is_system_disk: false,
            mountpoints: Vec::new(),
            warnings: Vec::new(),
            layout: None,
        }
    }

    pub fn size_human(&self) -> String {
        human_bytes(self.size_bytes)
    }
}

/// Target ids of virtual disk files start with this; the rest is the file's path.
pub const VIRTUAL_PREFIX: &str = "vdisk:";

/// The formats a virtual disk file can have, by file extension, with `qemu-img`'s name for it.
pub fn virtual_format(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "vhdx" => "vhdx",
        "vhd" => "vpc",
        "qcow2" => "qcow2",
        "vmdk" => "vmdk",
        "vdi" => "vdi",
        "img" | "raw" => "raw",
        _ => return None,
    })
}

pub fn human_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_free_stretch() {
        const G: u64 = 1 << 30;
        // Blank: all but the first and last MiB.
        assert_eq!(largest_free(8 * G, &[]), 8 * G - 2 * MIB);
        // A partition from 1 MiB to 2 GiB, another from 5 to 6 GiB: 3 GiB between them.
        let parts = [(MIB, 2 * G - MIB), (5 * G, G)];
        assert_eq!(largest_free(8 * G, &parts), 3 * G);
        assert_eq!(largest_free(7 * G, &parts), 3 * G);
        // Full.
        assert_eq!(largest_free(2 * G, &[(MIB, 2 * G - 2 * MIB)]), 0);
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(64_000_000_000), "64.0 GB");
    }
}

#[cfg(test)]
mod virtual_tests {
    use super::*;

    #[test]
    fn virtual_disks_are_neither_usb_nor_internal_and_know_their_format() {
        let d = Drive::virtual_disk(r"C:\VMs\lab.vhdx", 64_000_000_000);
        assert!(d.is_virtual() && !d.is_internal() && d.is_selectable());
        assert_eq!(d.model, "lab.vhdx");
        assert_eq!(d.id.0, r"vdisk:C:\VMs\lab.vhdx");
        assert_eq!(virtual_format("/home/a/b.QCOW2"), Some("qcow2"));
        assert_eq!(virtual_format("x.vmdk"), Some("vmdk"));
        assert_eq!(virtual_format("x.vhd"), Some("vpc"));
        assert_eq!(virtual_format("x.img"), Some("raw"));
        assert_eq!(virtual_format("x.iso"), None);
        assert_eq!(virtual_format("noext"), None);
    }
}
