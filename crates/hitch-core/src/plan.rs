//! An install plan: what the user chose, validated before anything touches a disk.

use crate::{Catalog, Drive, DriveId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallMode {
    /// Generic drivers, fallback bootloader path; boots on any PC.
    Portable,
    /// Portable setup plus a firmware boot entry for this PC.
    ThisPc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "mode")]
pub enum AccountsMode {
    /// The distro's own first-run wizard asks.
    AskOnFirstBoot,
    /// One account for every drive. The password is stored as a crypt(3) hash only.
    SameForAll {
        username: String,
        password_hash: String,
        force_change: bool,
    },
    /// One row per drive (e.g. imported from CSV).
    PerDrive { rows: Vec<AccountRow> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRow {
    pub username: String,
    pub password_hash: String,
    pub hostname: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallPlan {
    pub catalog_id: String,
    /// Path to a user-supplied ISO, when the source is an ISO.
    pub iso_path: Option<String>,
    pub targets: Vec<DriveId>,
    pub mode: InstallMode,
    pub accounts: AccountsMode,
    /// e.g. "lab-{n}" -> lab-1, lab-2, ...
    pub hostname_pattern: Option<String>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("unknown catalog entry: {0}")]
    UnknownEntry(String),
    #[error("no target drives selected")]
    NoTargets,
    #[error("{0} is the system disk and can never be a target")]
    SystemDisk(String),
    #[error("{0} is not a known drive (was it unplugged?)")]
    UnknownDrive(String),
    #[error("{0} is too small: needs at least {1} bytes")]
    TooSmall(String, u64),
    #[error("per-drive accounts: {rows} rows for {drives} drives")]
    AccountRowsMismatch { rows: usize, drives: usize },
    #[error("this source needs an ISO file")]
    IsoRequired,
}

/// Minimum target size for any build. Real per-distro minimums come from the catalog later.
pub const MIN_TARGET_BYTES: u64 = 16_000_000_000;

impl InstallPlan {
    /// Validate against the catalog and the drives the helper currently reports.
    pub fn validate(&self, catalog: &Catalog, drives: &[Drive]) -> Result<(), PlanError> {
        let entry = catalog
            .get(&self.catalog_id)
            .ok_or_else(|| PlanError::UnknownEntry(self.catalog_id.clone()))?;

        if entry.source == crate::SourceKind::Iso && self.iso_path.is_none() {
            return Err(PlanError::IsoRequired);
        }
        if self.targets.is_empty() {
            return Err(PlanError::NoTargets);
        }
        for t in &self.targets {
            let d = drives
                .iter()
                .find(|d| &d.id == t)
                .ok_or_else(|| PlanError::UnknownDrive(t.0.clone()))?;
            if d.is_system_disk {
                return Err(PlanError::SystemDisk(t.0.clone()));
            }
            if d.size_bytes < MIN_TARGET_BYTES {
                return Err(PlanError::TooSmall(t.0.clone(), MIN_TARGET_BYTES));
            }
        }
        if let AccountsMode::PerDrive { rows } = &self.accounts
            && rows.len() != self.targets.len()
        {
            return Err(PlanError::AccountRowsMismatch {
                rows: rows.len(),
                drives: self.targets.len(),
            });
        }
        Ok(())
    }

    /// Hostname for the n-th target (1-based), from the pattern.
    pub fn hostname_for(&self, n: usize) -> Option<String> {
        self.hostname_pattern
            .as_ref()
            .map(|p| p.replace("{n}", &n.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Bus, Catalog};

    fn catalog() -> Catalog {
        Catalog::from_toml(include_str!("../../../catalog/catalog.toml"))
            .unwrap()
            .expand(&Default::default())
    }

    fn drive(id: &str, system: bool, size: u64) -> Drive {
        Drive {
            id: DriveId(id.into()),
            model: "Test".into(),
            size_bytes: size,
            bus: Bus::Usb,
            removable: true,
            is_system_disk: system,
            mountpoints: vec![],
            warnings: vec![],
            layout: None,
        }
    }

    fn plan(targets: &[&str]) -> InstallPlan {
        InstallPlan {
            catalog_id: "ubuntu-desktop@26.04".into(),
            iso_path: Some("ubuntu.iso".into()),
            targets: targets.iter().map(|t| DriveId((*t).into())).collect(),
            mode: InstallMode::Portable,
            accounts: AccountsMode::AskOnFirstBoot,
            hostname_pattern: Some("lab-{n}".into()),
        }
    }

    #[test]
    fn refuses_system_disk() {
        let drives = [drive("/dev/sda", true, 500_000_000_000)];
        assert_eq!(
            plan(&["/dev/sda"]).validate(&catalog(), &drives),
            Err(PlanError::SystemDisk("/dev/sda".into()))
        );
    }

    #[test]
    fn refuses_small_drive() {
        let drives = [drive("/dev/sdb", false, 8_000_000_000)];
        assert!(matches!(
            plan(&["/dev/sdb"]).validate(&catalog(), &drives),
            Err(PlanError::TooSmall(..))
        ));
    }

    #[test]
    fn accepts_good_plan_and_numbers_hostnames() {
        let drives = [drive("/dev/sdb", false, 64_000_000_000)];
        let p = plan(&["/dev/sdb"]);
        assert_eq!(p.validate(&catalog(), &drives), Ok(()));
        assert_eq!(p.hostname_for(3).as_deref(), Some("lab-3"));
    }
}
