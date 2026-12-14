//! The distro catalog.
//!
//! The catalog is data, not code: new distro releases ship as a catalog update
//! without a new app release. In production the app downloads it from the repo
//! and verifies a minisign (ed25519) signature before trusting it.
//! TODO: signature verification.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    #[serde(rename = "entry", default)]
    pub entries: Vec<CatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Stable id, e.g. "ubuntu-26.04-desktop".
    pub id: String,
    /// Display name, e.g. "Ubuntu 26.04 LTS".
    pub name: String,
    /// Entries sharing a group (a distro and its flavours) show as one card; the first in
    /// the catalog leads it.
    #[serde(default)]
    pub group: Option<String>,
    /// Distro family, used to pick an adapter.
    pub family: Family,
    pub source: SourceKind,
    pub secure_boot: SecureBoot,
    pub support: Support,
    /// Estimated installed size, used by the free-space check before a build.
    #[serde(default)]
    pub estimated_install_gb: Option<u32>,
    /// Official download page (we link to it; we never host distro images).
    #[serde(default)]
    pub homepage: Option<String>,
    /// Where "Download for me" fetches the ISO from (the distro's own servers).
    #[serde(default)]
    pub download: Option<crate::download::DownloadSpec>,
    /// The system's own first-start setup can create the first account (GNOME Initial
    /// Setup can; Pop!_OS's cannot). When not, Hitch asks for the account up front.
    #[serde(default = "yes")]
    pub setup_creates_account: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Family {
    /// Ubuntu, its flavours, Mint, Zorin, Pop!_OS.
    Casper,
    /// Fedora spins.
    FedoraLive,
    /// Fedora Atomic desktops, Bazzite.
    Atomic,
    /// LMDE and other Debian Live images.
    DebianLive,
    /// CachyOS (pacstrap).
    Arch,
    NixOs,
    /// Windows To Go (user-supplied ISO only).
    Windows,
}

/// How the system gets built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    /// Unpack a user-supplied (or official) live ISO.
    Iso,
    /// Build from official package repositories.
    Packages,
    /// Deploy an ostree/bootc image.
    BootcImage,
    /// Declarative NixOS build.
    Declarative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecureBoot {
    /// Boots with Secure Boot on (distro's signed shim).
    Works,
    /// Needs a MOK key enrolled on each PC (or Secure Boot off).
    NeedsKeyEnrollment,
    /// Secure Boot must be turned off.
    MustBeOff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Support {
    Supported,
    Experimental,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("catalog parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("duplicate catalog id: {0}")]
    DuplicateId(String),
}

impl Catalog {
    pub fn from_toml(s: &str) -> Result<Self, CatalogError> {
        let cat: Catalog = toml::from_str(s)?;
        let mut seen = std::collections::HashSet::new();
        for e in &cat.entries {
            if !seen.insert(e.id.as_str()) {
                return Err(CatalogError::DuplicateId(e.id.clone()));
            }
        }
        Ok(cat)
    }

    pub fn get(&self, id: &str) -> Option<&CatalogEntry> {
        self.entries.iter().find(|e| e.id == id)
    }
}

impl SecureBoot {
    pub fn badge(self) -> &'static str {
        match self {
            SecureBoot::Works => "Works with Secure Boot",
            SecureBoot::NeedsKeyEnrollment => "Secure Boot: key enrollment on each PC",
            SecureBoot::MustBeOff => "Needs Secure Boot off",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bundled_sample_catalog() {
        let cat = Catalog::from_toml(include_str!("../../../catalog/catalog.toml")).unwrap();
        assert!(cat.get("ubuntu-26.04-desktop").is_some());
        assert!(cat.entries.len() >= 5);
    }

    #[test]
    fn rejects_duplicate_ids() {
        let s = r#"
version = 1
[[entry]]
id = "a"
name = "A"
family = "casper"
source = "iso"
secure_boot = "works"
support = "supported"
[[entry]]
id = "a"
name = "A again"
family = "casper"
source = "iso"
secure_boot = "works"
support = "supported"
"#;
        assert!(matches!(
            Catalog::from_toml(s),
            Err(CatalogError::DuplicateId(_))
        ));
    }
}
