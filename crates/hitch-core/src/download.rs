//! Where a catalog entry's ISO comes from, and how it is checked. Data, not code: each entry
//! names the distro's own checksum list (or API), so a new point release needs no new app.
//!
//! Hitch downloads straight from the distro's servers and never hosts images. The checksum
//! list comes from the same server over HTTPS and, where the distro signs it (Ubuntu and its
//! flavours, Linux Mint), its OpenPGP signature is checked against the distro's key, which
//! Hitch carries (`assets/keys/`): a tampered mirror cannot pass off another ISO.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadSpec {
    /// URL of a SHA-256 checksum list; the ISOs sit in the same folder.
    #[serde(default)]
    pub sums: Option<String>,
    /// The ISO's name is `prefix` + an optional version (digits and dots) + `suffix`; the
    /// newest listed one wins. E.g. `ubuntu-26.04` + `.1` + `-desktop-amd64.iso`.
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
    /// Other endings the ISO had in some releases (Ubuntu Studio 24.04: `-dvd-amd64.iso`).
    #[serde(default)]
    pub other_suffixes: Vec<String>,
    /// Other addresses of the same checksum list (other servers of the distro, same files at
    /// the same paths), tried in order when `sums` can't be reached. The list from any of them
    /// must carry the same signature, and the ISO is fetched from the one that answered.
    #[serde(default)]
    pub mirrors: Vec<String>,
    /// Pop!_OS publishes builds through an API that answers with the URL and checksum.
    #[serde(default)]
    pub pop_api: Option<String>,
    /// Fedora publishes current releases (URL + SHA-256) in `https://fedoraproject.org/releases.json`.
    #[serde(default)]
    pub fedora_api: Option<String>,
    /// The key (see [`KEYS`]) whose detached signature, at `sums` + `sig_ext` (default `.gpg`),
    /// the checksum list must carry.
    #[serde(default)]
    pub signed_by: Option<String>,
    /// Extension appended to `sums` for the detached signature (defaults to `.gpg`; Debian
    /// uses `.sign`).
    #[serde(default)]
    pub sig_ext: Option<String>,
    /// The distro hands the ISO out only over BitTorrent (Kali's Live ISO): its `.torrent`
    /// sits next to the ISO and is named, with its SHA-256, in the same checksum list. Hitch
    /// checks the `.torrent` against the list before using it, and the ISO afterwards.
    #[serde(default)]
    pub torrent: bool,
}

/// The distros' signing keys, by the name catalog entries use.
pub const KEYS: &[(&str, &str)] = &[
    // Ubuntu CD Image Automatic Signing Key (2012), 8439 38DF 228D 22F7 B374 2BC0 D94A A3F0 EFE2 1092
    (
        "ubuntu-cdimage",
        include_str!("../../../assets/keys/ubuntu-cdimage.asc"),
    ),
    // Linux Mint ISO Signing Key, 27DE B156 44C6 B3CF 3BD7 D291 300F 846B A25B AE09
    (
        "linuxmint",
        include_str!("../../../assets/keys/linuxmint.asc"),
    ),
    // Debian CD signing key <debian-cd@lists.debian.org>, DF9B 9C49 EAA9 2984 3258 9D76 DA87 E80D 6294 BE9B
    (
        "debian-cd",
        include_str!("../../../assets/keys/debian-cd.asc"),
    ),
    // Kali Linux Archive Automatic Signing Key (2025) <devel@kali.org>,
    // 827C 8569 F251 8CC6 77FE CA1A ED65 462E C8D5 E4C5 (signs cdimage's SHA256SUMS too)
    (
        "kali",
        include_str!("../../../assets/keys/kali-archive.asc"),
    ),
];

/// Check `data` against a detached OpenPGP signature (binary or armored) by the named key.
pub fn verify_signature(key: &str, data: &[u8], sig: &[u8]) -> Result<(), DownloadError> {
    use pgp::composed::{Deserializable, DetachedSignature, SignedPublicKey};
    let bad = |e: &dyn std::fmt::Display| DownloadError::Signature(e.to_string());
    let armored = KEYS
        .iter()
        .find(|(n, _)| *n == key)
        .map(|(_, k)| *k)
        .ok_or_else(|| DownloadError::Signature(format!("Hitch has no key named {key}")))?;
    let (public, _) = SignedPublicKey::from_string(armored).map_err(|e| bad(&e))?;
    let signature = if sig.starts_with(b"-----BEGIN") {
        DetachedSignature::from_armor_single(sig)
            .map_err(|e| bad(&e))?
            .0
    } else {
        DetachedSignature::from_bytes(sig).map_err(|e| bad(&e))?
    };
    signature
        .verify(&public, data)
        .map_err(|_| DownloadError::Signature(format!("the checksum list is not signed by {key}")))
}

/// One ISO to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoFile {
    pub name: String,
    pub url: String,
    /// Lowercase hex.
    pub sha256: String,
    /// Fetch the ISO over BitTorrent with this `.torrent` instead of from `url`.
    pub torrent: Option<TorrentFile>,
}

/// A `.torrent` file and the SHA-256 the distro's (signed) checksum list gives for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFile {
    pub url: String,
    /// Lowercase hex.
    pub sha256: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    #[error("the checksum list names no ISO matching {0}")]
    NoMatch(String),
    #[error("the build information could not be read: {0}")]
    BadApi(String),
    #[error("the catalog entry says neither where its checksums are nor which API to ask")]
    NoSource,
    #[error("refusing a non-HTTPS download address: {0}")]
    NotHttps(String),
    #[error("signature check failed: {0}")]
    Signature(String),
}

impl DownloadSpec {
    /// The checksum list's signature, if the distro signs it.
    pub fn signature_url(&self) -> Option<String> {
        self.signed_by.as_ref()?;
        let ext = self.sig_ext.as_deref().unwrap_or(".gpg");
        Some(format!("{}{ext}", self.sums.as_deref()?))
    }

    /// This spec with its checksum list at one of its other addresses ([`Self::mirrors`]).
    pub fn at_mirrors(&self) -> Vec<DownloadSpec> {
        self.mirrors
            .iter()
            .map(|m| DownloadSpec {
                sums: Some(m.clone()),
                mirrors: Vec::new(),
                ..self.clone()
            })
            .collect()
    }

    /// The first URL to fetch: the checksum list, or the API.
    pub fn index_url(&self) -> Result<&str, DownloadError> {
        let url = self
            .pop_api
            .as_deref()
            .or(self.fedora_api.as_deref())
            .or(self.sums.as_deref())
            .ok_or(DownloadError::NoSource)?;
        https(url)?;
        Ok(url)
    }

    /// Turn what the index URL returned into the ISO to fetch.
    pub fn resolve(&self, index: &str) -> Result<IsoFile, DownloadError> {
        let iso = if self.pop_api.is_some() {
            pop_build(index)?
        } else if self.fedora_api.is_some() {
            fedora_build(index, &self.prefix, &self.suffixes())?
        } else {
            let sums = self.sums.as_deref().ok_or(DownloadError::NoSource)?;
            let (name, sha256) =
                pick_from_sums(index, &self.prefix, &self.suffixes()).ok_or_else(|| {
                    DownloadError::NoMatch(format!("{}*{}", self.prefix, self.suffix))
                })?;
            let dir = &sums[..sums.rfind('/').map_or(0, |i| i + 1)];
            let torrent = if self.torrent {
                let file = format!("{name}.torrent");
                let (_, sha256) = parse_sums(index)
                    .into_iter()
                    .find(|(n, _)| *n == file)
                    .ok_or_else(|| DownloadError::NoMatch(file.clone()))?;
                Some(TorrentFile {
                    url: format!("{dir}{file}"),
                    sha256,
                })
            } else {
                None
            };
            IsoFile {
                url: format!("{dir}{name}"),
                name,
                sha256,
                torrent,
            }
        };
        https(&iso.url)?;
        if let Some(t) = &iso.torrent {
            https(&t.url)?;
        }
        Ok(iso)
    }
}

/// Where to try again when the mirror a distro's redirector picked fails (it may not have
/// synced a file yet): the distro's own master server, same path. Only for redirectors known
/// to have one.
pub fn master_url(url: &str) -> Option<String> {
    const MASTERS: &[(&str, &str)] = &[(
        "https://download.fedoraproject.org/",
        "https://dl.fedoraproject.org/",
    )];
    MASTERS
        .iter()
        .find_map(|(r, m)| url.strip_prefix(r).map(|rest| format!("{m}{rest}")))
}

fn https(url: &str) -> Result<(), DownloadError> {
    if url.starts_with("https://") {
        Ok(())
    } else {
        Err(DownloadError::NotHttps(url.to_string()))
    }
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// `(name, sha256)` entries of a checksum list: `HASH  name`, `HASH *name` or
/// `SHA256 (name) = HASH`.
pub fn parse_sums(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if let Some(rest) = l.strip_prefix("SHA256 (") {
                let (name, hash) = rest.split_once(") = ")?;
                return is_sha256(hash).then(|| (name.to_string(), hash.to_lowercase()));
            }
            let (hash, name) = l.split_once(char::is_whitespace)?;
            let name = name.trim_start().trim_start_matches('*');
            (is_sha256(hash) && !name.is_empty() && !name.contains('/'))
                .then(|| (name.to_string(), hash.to_lowercase()))
        })
        .collect()
}

impl DownloadSpec {
    /// Whether an ISO of this name is one this entry downloads (any version).
    pub fn names(&self, file: &str) -> bool {
        if let Some(api) = &self.pop_api {
            // ".../builds/24.04/nvidia" names pop-os_24.04_amd64_nvidia_29.iso; the older
            // "intel" builds are the Intel/AMD ones that "generic" replaced.
            let mut parts = api.trim_end_matches('/').rsplit('/');
            let (Some(channel), Some(version)) = (parts.next(), parts.next()) else {
                return false;
            };
            let mut channels = vec![channel];
            if channel == "generic" {
                channels.push("intel");
            }
            return channels.into_iter().any(|c| {
                version_of(file, &format!("pop-os_{version}_amd64_{c}_"), ".iso")
                    .is_some_and(|b| !b.is_empty())
            });
        }
        (self.sums.is_some() || self.fedora_api.is_some())
            && !self.prefix.is_empty()
            && self
                .suffixes()
                .iter()
                .any(|s| version_of(file, &self.prefix, s).is_some())
    }

    fn suffixes(&self) -> Vec<&str> {
        std::iter::once(self.suffix.as_str())
            .chain(self.other_suffixes.iter().map(String::as_str))
            .collect()
    }
}

/// The version part between prefix and suffix: empty, or digits and dots.
fn version_of<'a>(name: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    let mid = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
    mid.chars()
        .all(|c| c.is_ascii_digit() || c == '.')
        .then_some(mid)
}

fn version_key(v: &str) -> Vec<u64> {
    v.split('.')
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// The newest ISO in a checksum list whose name fits `prefix` + version + one of `suffixes`.
pub fn pick_from_sums(text: &str, prefix: &str, suffixes: &[&str]) -> Option<(String, String)> {
    parse_sums(text)
        .into_iter()
        .filter_map(|(name, hash)| {
            let v = suffixes.iter().find_map(|s| version_of(&name, prefix, s))?;
            let key = version_key(v);
            Some((key, name, hash))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, name, hash)| (name, hash))
}

/// Pop!_OS's build API: `{"url": "...", "sha_sum": "..."}`.
pub fn pop_build(json: &str) -> Result<IsoFile, DownloadError> {
    #[derive(Deserialize)]
    struct Build {
        url: String,
        sha_sum: String,
    }
    let b: Build = serde_json::from_str(json).map_err(|e| DownloadError::BadApi(e.to_string()))?;
    if !is_sha256(&b.sha_sum) {
        return Err(DownloadError::BadApi("the checksum is not SHA-256".into()));
    }
    let name = b
        .url
        .rsplit('/')
        .next()
        .filter(|n| n.ends_with(".iso"))
        .ok_or_else(|| DownloadError::BadApi(format!("not an ISO address: {}", b.url)))?
        .to_string();
    Ok(IsoFile {
        name,
        url: b.url,
        sha256: b.sha_sum.to_lowercase(),
        torrent: None,
    })
}

fn fedora_build(json: &str, prefix: &str, suffixes: &[&str]) -> Result<IsoFile, DownloadError> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(default)]
        arch: String,
        #[serde(default)]
        link: String,
        #[serde(default)]
        sha256: String,
    }
    let entries: Vec<Entry> =
        serde_json::from_str(json).map_err(|e| DownloadError::BadApi(e.to_string()))?;
    // Rank: version, then a final release's link over a test one. Fedora keeps listing the
    // Beta entry after the release, with the same file name, under `releases/test/`, which is
    // removed (404) once the final is out.
    let mut best: Option<((Vec<u64>, bool), IsoFile)> = None;
    for e in entries {
        if e.arch != "x86_64" || !is_sha256(&e.sha256) {
            continue;
        }
        let Some(name) = e.link.rsplit('/').next().filter(|n| !n.is_empty()) else {
            continue;
        };
        let Some(ver) = suffixes.iter().find_map(|s| version_of(name, prefix, s)) else {
            continue;
        };
        let key: Vec<u64> = ver
            .split('.')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect();
        let key = (key, !e.link.contains("/releases/test/"));
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((
                key,
                IsoFile {
                    name: name.to_string(),
                    url: e.link,
                    sha256: e.sha256.to_lowercase(),
                    torrent: None,
                },
            ));
        }
    }
    best.map(|(_, iso)| iso).ok_or_else(|| {
        DownloadError::NoMatch(format!(
            "{prefix}*{}",
            suffixes.first().copied().unwrap_or("")
        ))
    })
}

/// Alpine's release list, for the builder VM's ISO (Windows hosts).
pub const ALPINE_RELEASES: &str =
    "https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64/latest-releases.yaml";

/// The virt ISO in Alpine's `latest-releases.yaml`: its file name and SHA-256 (the ISO sits
/// next to the list).
pub fn alpine_virt(yaml: &str) -> Option<IsoFile> {
    let base = ALPINE_RELEASES.rsplit_once('/')?.0;
    let mut in_virt = false;
    let mut file = None;
    for line in yaml.lines() {
        let line = line.trim().trim_start_matches("- ");
        if let Some(v) = line.strip_prefix("flavor:") {
            in_virt = v.trim() == "alpine-virt";
            file = None;
        } else if in_virt && let Some(v) = line.strip_prefix("file:") {
            let v = v.trim();
            if v.contains('/') || !v.ends_with(".iso") {
                return None;
            }
            file = Some(v.to_string());
        } else if in_virt && let Some(v) = line.strip_prefix("sha256:") {
            let sha = v.trim().to_lowercase();
            let name = file.take()?;
            return is_sha256(&sha).then(|| IsoFile {
                url: format!("{base}/{name}"),
                name,
                sha256: sha,
                torrent: None,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpine_virt_iso_from_the_release_list() {
        let yaml = "---\n-\n  title: \"Netboot\"\n  flavor: alpine-netboot\n  file: alpine-netboot-3.25.0-x86_64.tar.gz\n  sha256: 9ca4996d1626e902db1a842fe987daef68ffb4b88d3aecefe723e8072e479481\n-\n  flavor: alpine-virt\n  file: alpine-virt-3.25.0-x86_64.iso\n  iso: alpine-virt-3.25.0-x86_64.iso\n  sha256: 185C413AA9120A3A44CAA6A63F8591FD4780F20A551FD3F9A7C96851F3C83360\n";
        let iso = alpine_virt(yaml).unwrap();
        assert_eq!(iso.name, "alpine-virt-3.25.0-x86_64.iso");
        assert_eq!(
            iso.url,
            "https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64/alpine-virt-3.25.0-x86_64.iso"
        );
        assert!(iso.sha256.starts_with("185c41"));
        assert!(alpine_virt("flavor: alpine-virt\nfile: ../x.iso\nsha256: 00\n").is_none());
    }

    const H1: &str = "a081ab202cfda17f6924128dbd2de8b63518ac0531bcfe3f1a1b88097c459bd4";
    const H2: &str = "7609294da613b75eea89bb918292125e9f06418a368136fb190466e15bf8c373";
    const H3: &str = "45a835b5dddaf40e84d776549e0b19b3fbd49673b6cc6434ebddbfcd217df776";

    fn ubuntu() -> DownloadSpec {
        DownloadSpec {
            sums: Some("https://releases.ubuntu.com/26.04/SHA256SUMS".into()),
            prefix: "ubuntu-26.04".into(),
            suffix: "-desktop-amd64.iso".into(),
            pop_api: None,
            signed_by: Some("ubuntu-cdimage".into()),
            ..Default::default()
        }
    }

    #[test]
    fn picks_the_newest_point_release() {
        let sums = format!(
            "{H1} *ubuntu-26.04-desktop-amd64.iso\n{H2} *ubuntu-26.04.1-desktop-amd64.iso\n\
             {H3} *ubuntu-26.04.1-live-server-amd64.iso\n"
        );
        let iso = ubuntu().resolve(&sums).unwrap();
        assert_eq!(iso.name, "ubuntu-26.04.1-desktop-amd64.iso");
        assert_eq!(
            iso.url,
            "https://releases.ubuntu.com/26.04/ubuntu-26.04.1-desktop-amd64.iso"
        );
        assert_eq!(iso.sha256, H2);
    }

    #[test]
    fn versions_compare_as_numbers() {
        let sums = format!(
            "{H1}  Zorin-OS-18.9-Core-64-bit.iso\n{H2}  Zorin-OS-18.10-Core-64-bit.iso\n\
             {H3}  Zorin-OS-18-Core-Beta-64-bit.iso\n"
        );
        let (name, _) = pick_from_sums(&sums, "Zorin-OS-18", &["-Core-64-bit.iso"]).unwrap();
        assert_eq!(name, "Zorin-OS-18.10-Core-64-bit.iso");
    }

    #[test]
    fn reads_every_checksum_list_style() {
        let text = format!(
            "{H1} *a.iso\n{H2}  b.iso\nSHA256 (c.iso) = {H3}\n# comment\nnot a line\n\
             {H1}  ../escape.iso\n"
        );
        let names: Vec<String> = parse_sums(&text).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["a.iso", "b.iso", "c.iso"]);
    }

    #[test]
    fn pop_iso_names_pick_their_variant() {
        let spec = |c: &str| DownloadSpec {
            pop_api: Some(format!("https://api.pop-os.org/builds/24.04/{c}")),
            ..DownloadSpec::default()
        };
        assert!(spec("generic").names("pop-os_24.04_amd64_generic_22.iso"));
        assert!(spec("generic").names("pop-os_24.04_amd64_intel_20.iso"));
        assert!(!spec("generic").names("pop-os_24.04_amd64_nvidia_29.iso"));
        assert!(spec("nvidia").names("pop-os_24.04_amd64_nvidia_29.iso"));
        assert!(!spec("nvidia").names("pop-os_24.04_amd64_generic_29.iso"));
        assert!(!spec("generic").names("pop-os_22.04_amd64_generic_9.iso"));
        assert!(!spec("generic").names("pop-os_24.04_amd64_generic_.iso"));
    }

    #[test]
    fn pop_api_answer() {
        let spec = DownloadSpec {
            pop_api: Some("https://api.pop-os.org/builds/24.04/intel".into()),
            sums: None,
            prefix: String::new(),
            suffix: String::new(),
            signed_by: None,
            ..Default::default()
        };
        let json = format!(
            r#"{{"version":"24.04","url":"https://iso.pop-os.org/24.04/amd64/intel/20/pop-os_24.04_amd64_intel_20.iso","sha_sum":"{H1}","build":"20"}}"#
        );
        let iso = spec.resolve(&json).unwrap();
        assert_eq!(iso.name, "pop-os_24.04_amd64_intel_20.iso");
        assert!(
            spec.resolve(r#"{"url":"https://x/y.iso","sha_sum":"nope"}"#)
                .is_err()
        );
    }

    #[test]
    fn only_https_and_only_matching_names() {
        let mut s = ubuntu();
        s.sums = Some("http://releases.ubuntu.com/26.04/SHA256SUMS".into());
        assert!(matches!(s.index_url(), Err(DownloadError::NotHttps(_))));
        let sums = format!("{H1} *ubuntu-26.04-beta-desktop-amd64.iso\n");
        assert!(matches!(
            ubuntu().resolve(&sums),
            Err(DownloadError::NoMatch(_))
        ));
    }

    #[test]
    fn other_suffixes_find_older_names() {
        let spec = DownloadSpec {
            sums: Some(
                "https://cdimage.ubuntu.com/ubuntustudio/releases/24.04/release/SHA256SUMS".into(),
            ),
            prefix: "ubuntustudio-24.04".into(),
            suffix: "-desktop-amd64.iso".into(),
            other_suffixes: vec!["-dvd-amd64.iso".into()],
            ..Default::default()
        };
        let sums = format!(
            "{H1} *ubuntustudio-24.04.4-dvd-amd64.iso\n{H2} *ubuntustudio-24.04.5-dvd-amd64.iso\n"
        );
        assert_eq!(
            spec.resolve(&sums).unwrap().name,
            "ubuntustudio-24.04.5-dvd-amd64.iso"
        );
        assert!(spec.names("ubuntustudio-24.04.5-dvd-amd64.iso"));
    }

    #[test]
    fn the_sample_catalog_downloads_resolve() {
        let cat = crate::Catalog::from_toml(include_str!("../../../catalog/catalog.toml"))
            .unwrap()
            .expand(&Default::default());
        for e in &cat.entries {
            if let Some(d) = &e.download {
                d.index_url()
                    .unwrap_or_else(|err| panic!("{}: {err}", e.id));
            }
        }
        assert!(cat.get("ubuntu-desktop@26.04").unwrap().download.is_some());
    }

    #[test]
    fn a_mirror_serves_the_same_list_and_the_iso_beside_it() {
        let spec = DownloadSpec {
            sums: Some("https://a.example/mint/22.3/sha256sum.txt".into()),
            mirrors: vec!["https://b.example/stable/22.3/sha256sum.txt".into()],
            prefix: "linuxmint-22.3-cinnamon-64bit.iso".into(),
            signed_by: Some("linuxmint".into()),
            ..Default::default()
        };
        let m = &spec.at_mirrors()[0];
        assert_eq!(
            m.signature_url().as_deref(),
            Some("https://b.example/stable/22.3/sha256sum.txt.gpg")
        );
        let list = format!("{}  linuxmint-22.3-cinnamon-64bit.iso\n", "c".repeat(64));
        assert_eq!(
            m.resolve(&list).unwrap().url,
            "https://b.example/stable/22.3/linuxmint-22.3-cinnamon-64bit.iso"
        );
    }

    #[test]
    fn fedora_redirector_falls_back_to_the_master_server() {
        assert_eq!(
            master_url("https://download.fedoraproject.org/pub/alt/releases/44/Labs/x.iso")
                .as_deref(),
            Some("https://dl.fedoraproject.org/pub/alt/releases/44/Labs/x.iso")
        );
        assert_eq!(master_url("https://cdimage.ubuntu.com/x.iso"), None);
    }

    #[test]
    fn fedora_final_link_wins_over_the_left_over_beta_one() {
        let h = "a".repeat(64);
        let json = format!(
            r#"[
            {{"version":"45 Beta","arch":"x86_64","sha256":"{h}",
              "link":"https://download.fedoraproject.org/pub/fedora/linux/releases/test/45_Beta/Workstation/x86_64/iso/Fedora-Workstation-Live-45-1.4.x86_64.iso"}},
            {{"version":"45","arch":"x86_64","sha256":"{h}",
              "link":"https://download.fedoraproject.org/pub/fedora/linux/releases/45/Workstation/x86_64/iso/Fedora-Workstation-Live-45-1.4.x86_64.iso"}}
        ]"#
        );
        let iso = fedora_build(&json, "Fedora-Workstation-Live-45-", &[".x86_64.iso"]).unwrap();
        assert!(iso.url.contains("/releases/45/"), "{}", iso.url);
        // Before the release only the Beta is listed: it is used.
        let beta_only = json.replace("releases/45/", "releases/test/45_Beta/");
        let iso =
            fedora_build(&beta_only, "Fedora-Workstation-Live-45-", &[".x86_64.iso"]).unwrap();
        assert!(iso.url.contains("/test/45_Beta/"));
    }

    #[test]
    fn kali_live_comes_by_torrent_named_in_the_signed_list() {
        let spec = DownloadSpec {
            sums: Some("https://cdimage.kali.org/current/SHA256SUMS".into()),
            prefix: "kali-linux-".into(),
            suffix: "-live-amd64.iso".into(),
            signed_by: Some("kali".into()),
            torrent: true,
            ..Default::default()
        };
        let list = include_str!("../testdata/kali-2026.3-SHA256SUMS");
        let iso = spec.resolve(list).unwrap();
        // Not the "everything" ISO, not arm64, not the .torrent itself.
        assert_eq!(iso.name, "kali-linux-2026.3-live-amd64.iso");
        assert_eq!(
            iso.sha256,
            "93a40ef53936719119824c3f0f0742ab50a045e2e082b95e382cf9f2f1f8acbb"
        );
        let t = iso.torrent.unwrap();
        assert_eq!(
            t.url,
            "https://cdimage.kali.org/current/kali-linux-2026.3-live-amd64.iso.torrent"
        );
        assert_eq!(
            t.sha256,
            "6afcd708b7f1c56fa1d2a751f2868295fc9bcc1b141efc8e5c97e5b76849be6d"
        );
        // A list without the .torrent line is refused rather than falling back to HTTP.
        let without: String = list
            .lines()
            .filter(|l| !l.ends_with("live-amd64.iso.torrent"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(matches!(
            spec.resolve(&without),
            Err(DownloadError::NoMatch(_))
        ));
    }

    #[test]
    fn real_signed_lists_verify_and_tampered_ones_do_not() {
        let ubuntu = include_bytes!("../testdata/ubuntu-26.04-SHA256SUMS");
        let ubuntu_sig = include_bytes!("../testdata/ubuntu-26.04-SHA256SUMS.gpg");
        let mint = include_bytes!("../testdata/mint-22.3-sha256sum.txt");
        let mint_sig = include_bytes!("../testdata/mint-22.3-sha256sum.txt.gpg");
        verify_signature("ubuntu-cdimage", ubuntu, ubuntu_sig).unwrap();
        verify_signature("linuxmint", mint, mint_sig).unwrap();
        let kali = include_bytes!("../testdata/kali-2026.3-SHA256SUMS");
        let kali_sig = include_bytes!("../testdata/kali-2026.3-SHA256SUMS.gpg");
        verify_signature("kali", kali, kali_sig).unwrap();
        assert!(verify_signature("kali", ubuntu, ubuntu_sig).is_err());

        // One changed byte, the wrong key, an unknown key: all refused.
        let mut tampered = ubuntu.to_vec();
        tampered[0] ^= 1;
        assert!(verify_signature("ubuntu-cdimage", &tampered, ubuntu_sig).is_err());
        assert!(verify_signature("linuxmint", ubuntu, ubuntu_sig).is_err());
        assert!(verify_signature("nobody", ubuntu, ubuntu_sig).is_err());
    }

    #[test]
    fn signed_entries_name_a_known_key() {
        let cat = crate::Catalog::from_toml(include_str!("../../../catalog/catalog.toml")).unwrap();
        for e in &cat.entries {
            if let Some(d) = &e.download
                && let Some(k) = &d.signed_by
            {
                assert!(
                    KEYS.iter().any(|(n, _)| n == k),
                    "{}: unknown key {k}",
                    e.id
                );
                assert!(d.signature_url().is_some(), "{}", e.id);
            }
        }
    }
}
