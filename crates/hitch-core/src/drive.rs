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
