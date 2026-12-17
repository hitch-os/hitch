//! The distro catalog.
//!
//! The catalog is data, not code: new distro releases ship as a catalog update
//! without a new app release. Before trusting a fetched catalog, the app verifies its
//! minisign (ed25519) signature with [`Catalog::from_signed_toml`].

use crate::releases::{Release, ReleaseSource};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    /// The catalog's format; this app reads [`FORMAT_VERSION`].
    pub version: u32,
    /// Raised with every published change. A downloaded catalog is only used when its serial
    /// is higher than the one the app has, so an older signed catalog can't be replayed.
    #[serde(default)]
    pub serial: u64,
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
    /// openSUSE Tumbleweed / Leap.
    OpenSuse,
    /// Fedora Atomic desktops, Bazzite.
    Atomic,
    /// Debian, Kali, LMDE and other Debian Live images.
    DebianLive,
    /// Arch Linux, CachyOS (pacstrap).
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
    #[error("catalog signature error: {0}")]
    Signature(String),
    #[error("catalog format {0} is not one this app reads")]
    Format(u32),
    #[error("catalog serial {0} is not newer than {1}")]
    NotNewer(u64, u64),
}

/// The catalog format this app reads.
pub const FORMAT_VERSION: u32 = 1;

/// Verify a minisign signature (`sig`, the `.minisig` text) over `data` against `pubkey`
/// (either a base64 `RW...` key or a two-line `.pub` file).
pub fn verify_signature(data: &[u8], sig: &str, pubkey: &str) -> Result<(), CatalogError> {
    let key_line = pubkey
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
        .ok_or_else(|| CatalogError::Signature("empty public key".into()))?;
    let pk = minisign_verify::PublicKey::from_base64(key_line)
        .map_err(|e| CatalogError::Signature(e.to_string()))?;
    let signature = minisign_verify::Signature::decode(sig)
        .map_err(|e| CatalogError::Signature(e.to_string()))?;
    pk.verify(data, &signature, false)
        .map_err(|e| CatalogError::Signature(e.to_string()))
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

    /// Verify `toml` against its minisign signature `sig` and `pubkey`, then parse it.
    pub fn from_signed_toml(toml: &str, sig: &str, pubkey: &str) -> Result<Self, CatalogError> {
        verify_signature(toml.as_bytes(), sig, pubkey)?;
        Self::from_toml(toml)
    }

    /// A downloaded catalog, to be used in place of one with serial `current`: signed by
    /// `pubkey`, in this app's format, and newer.
    pub fn newer_signed(
        toml: &str,
        sig: &str,
        pubkey: &str,
        current: u64,
    ) -> Result<Self, CatalogError> {
        let cat = Self::from_signed_toml(toml, sig, pubkey)?;
        if cat.version != FORMAT_VERSION {
            return Err(CatalogError::Format(cat.version));
        }
        if cat.serial <= current {
            return Err(CatalogError::NotNewer(cat.serial, current));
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
                    d.mirrors = d.mirrors.iter().map(|x| fill(x)).collect();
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
            serial: self.serial,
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
            SecureBoot::NeedsKeyEnrollment => {
                "Secure Boot: boot once with Secure Boot off, then enroll the MOK key (e.g. ujust enroll-secure-boot-key, password: universalblue) to re-enable Secure Boot."
            }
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

    #[test]
    fn verifies_minisign_signatures_and_rejects_tampering() {
        // Official minisign-verify test vector ("test").
        let pubkey = "untrusted comment: minisign public key\n\
                      RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\n";
        let sig = "untrusted comment: signature from minisign secret key\n\
                   RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
                   trusted comment: timestamp:1556193335\tfile:test\n\
                   y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==\n";
        verify_signature(b"test", sig, pubkey).unwrap();
        // Raw base64 key without comment line works too.
        verify_signature(
            b"test",
            sig,
            "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3",
        )
        .unwrap();
        assert!(matches!(
            verify_signature(b"tampered", sig, pubkey),
            Err(CatalogError::Signature(_))
        ));
        assert!(matches!(
            verify_signature(b"test", "not a signature", pubkey),
            Err(CatalogError::Signature(_))
        ));
        assert!(matches!(
            Catalog::from_signed_toml("version = 1\n", sig, pubkey),
            Err(CatalogError::Signature(_))
        ));
    }

    /// A downloaded catalog is used only when signed, in this app's format, and newer.
    #[test]
    fn a_downloaded_catalog_must_be_signed_readable_and_newer() {
        let key = include_str!("../testdata/catalog-signed/test.pub");
        let good = include_str!("../testdata/catalog-signed/good.toml");
        let good_sig = include_str!("../testdata/catalog-signed/good.toml.minisig");
        let cat = Catalog::newer_signed(good, good_sig, key, 4).unwrap();
        assert_eq!((cat.serial, cat.entries.len()), (5, 1));
        assert!(matches!(
            Catalog::newer_signed(good, good_sig, key, 5),
            Err(CatalogError::NotNewer(5, 5))
        ));
        let changed = good.replace("Test OS", "Evil OS");
        assert!(matches!(
            Catalog::newer_signed(&changed, good_sig, key, 0),
            Err(CatalogError::Signature(_))
        ));
        let future = include_str!("../testdata/catalog-signed/future.toml");
        let future_sig = include_str!("../testdata/catalog-signed/future.toml.minisig");
        assert!(matches!(
            Catalog::newer_signed(future, future_sig, key, 0),
            Err(CatalogError::Format(2))
        ));
        // Hitch's own key did not sign these.
        let hitch = include_str!("../../../assets/keys/hitch-release.pub");
        assert!(Catalog::newer_signed(good, good_sig, hitch, 0).is_err());
    }

    /// minisign 2's default keys are post-quantum (SLH-DSA, `U0...`); Hitch's own key is one.
    /// The test key is a throwaway made for this test, without a password.
    #[test]
    fn verifies_post_quantum_minisign2_signatures() {
        let data = include_bytes!("../testdata/minisign2/data.txt");
        let sig = include_str!("../testdata/minisign2/data.txt.minisig");
        let pubkey = include_str!("../testdata/minisign2/test.pub");
        verify_signature(data, sig, pubkey).unwrap();
        assert!(matches!(
            verify_signature(b"hitch test data, changed\n", sig, pubkey),
            Err(CatalogError::Signature(_))
        ));
        // Signed by a different key: refused.
        let ed = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        assert!(verify_signature(data, sig, ed).is_err());
    }
}
