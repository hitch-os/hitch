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
        !self.removable && self.bus != Bus::Usb
    }

    pub fn size_human(&self) -> String {
        human_bytes(self.size_bytes)
    }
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
