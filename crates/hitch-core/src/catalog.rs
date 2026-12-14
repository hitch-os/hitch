//! The distro catalog.
//!
//! The catalog is data, not code: new distro releases ship as a catalog update
//! without a new app release. In production the app downloads it from the repo
//! and verifies a minisign (ed25519) signature before trusting it.
//! TODO: signature verification.

use crate::releases::{Release, ReleaseSource};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    #[serde(rename = "entry", default)]
    pub entries: Vec<CatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Stable id, e.g. "fedora-workstation"; a release of a template: "ubuntu-desktop@26.04".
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
    /// A template for each supported release: `{version}` in `name` and the download URLs
    /// is filled in by [`Catalog::expand`].
    #[serde(default)]
    pub releases: Option<ReleaseSource>,
    /// Set by [`Catalog::expand`]: which release this is.
    #[serde(skip)]
    pub release: Option<Release>,
    /// Set by [`Catalog::expand`]: the template's id and name without the version ("Kubuntu"),
    /// the same for every release of it.
    #[serde(skip)]
    pub edition: Option<(String, String)>,
    /// Hitch has boot-tested this release (always true for entries without releases).
    #[serde(skip, default = "yes")]
    pub tested: bool,
}

impl CatalogEntry {
    /// The template's id ("kubuntu-desktop"), or the entry's own id.
    pub fn edition_id(&self) -> &str {
        self.edition
            .as_ref()
            .map_or(self.id.as_str(), |e| e.0.as_str())
    }

    /// The name without the version ("Kubuntu"), or the whole name.
    pub fn edition_name(&self) -> &str {
        self.edition
            .as_ref()
            .map_or(self.name.as_str(), |e| e.1.as_str())
    }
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

    /// One entry per offered release of every template (`listed`: releases read from the
    /// distros' lists, by template id; missing ones fall back to the template's `known`).
    /// A release's id is "<template id>@<version>"; all releases of a template share a group
    /// (one card), the template's own group if it has one. Entries without releases stay.
    pub fn expand(&self, listed: &HashMap<String, Vec<Release>>) -> Catalog {
        let today = crate::releases::today();
        let mut entries = Vec::new();
        for e in &self.entries {
            let Some(src) = &e.releases else {
                entries.push(e.clone());
                continue;
            };
            let edition_name = strip_version(&e.name);
            for rel in src.offered(listed.get(&e.id).map(Vec::as_slice), &today) {
                let fill = |t: &str| t.replace("{version}", &rel.version);
                let mut x = e.clone();
                x.id = format!("{}@{}", e.id, rel.version);
                x.name = e.name.replace("{version}", &rel.label());
                x.group = Some(e.group.clone().unwrap_or_else(|| e.id.clone()));
                x.download = e.download.as_ref().map(|d| {
                    let mut d = d.clone();
                    d.sums = d.sums.as_deref().map(fill);
                    d.prefix = fill(&d.prefix);
                    d.suffix = fill(&d.suffix);
                    d.other_suffixes = d.other_suffixes.iter().map(|x| fill(x)).collect();
                    d.pop_api = d.pop_api.as_deref().map(fill);
                    d
                });
                x.homepage = e.homepage.as_deref().map(fill);
                x.tested = src.is_tested(&rel.version);
                x.edition = Some((e.id.clone(), edition_name.clone()));
                x.release = Some(rel);
                x.releases = None;
                entries.push(x);
            }
        }
        Catalog {
            version: self.version,
            entries,
        }
    }
}

/// "Pop!_OS {version} (NVIDIA graphics)" -> "Pop!_OS (NVIDIA graphics)".
fn strip_version(name: &str) -> String {
    name.replace(" {version}", "")
        .replace("{version} ", "")
        .replace("{version}", "")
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
        assert!(cat.entries.len() >= 5);
        let cat = cat.expand(&Default::default());
        let u = cat
            .get("ubuntu-desktop@26.04")
            .expect("known releases offered offline");
        assert_eq!(u.name, "Ubuntu 26.04 LTS");
        assert_eq!(u.edition_name(), "Ubuntu");
        let d = u.download.as_ref().unwrap();
        assert_eq!(
            d.sums.as_deref(),
            Some("https://releases.ubuntu.com/26.04/SHA256SUMS")
        );
        assert!(!cat.entries.iter().any(|e| e.name.contains('{')));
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
