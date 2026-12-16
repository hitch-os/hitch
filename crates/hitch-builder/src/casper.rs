//! Reading a casper live ISO (Ubuntu, its flavours, Mint, Zorin, Pop!_OS): which system it
//! is, and which squashfs images make up the installed system.
//!
//! Two layouts exist:
//! - **Layered** (Ubuntu 23.10+): `install-sources.yaml` lists the installable sources, e.g.
//!   `minimal.squashfs` and `minimal.standard.squashfs`. A dotted name stacks on its
//!   prefixes (`minimal` under `minimal.standard`), and `<layer>.<lang>.squashfs` adds that
//!   layer's language packs. `*.live.squashfs` layers hold the live session and are skipped.
//! - **Single** (older Ubuntu, Mint, Zorin, Pop!_OS): one `filesystem.squashfs`, plus an
//!   optional `filesystem.manifest-remove` listing packages that only the live session needs.

use std::collections::BTreeSet;
use std::fmt;

/// What `.disk/info` says, e.g. `Ubuntu 24.04.1 LTS "Noble Numbat" - Release amd64 (20240827)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoInfo {
    /// Everything before the first quote or ` - `, e.g. `Ubuntu 24.04.1 LTS`.
    pub name: String,
    pub arch: Option<String>,
}

impl IsoInfo {
    pub fn parse(text: &str) -> Option<IsoInfo> {
        let line = text.lines().next()?.trim();
        if line.is_empty() {
            return None;
        }
        let cut = [line.find('"'), line.find(" - ")]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(line.len());
        let name = line[..cut].trim().to_string();
        let arch = ["amd64", "arm64", "i386"]
            .into_iter()
            .find(|a| line.split_whitespace().any(|w| w == *a))
            .map(str::to_string);
        (!name.is_empty()).then_some(IsoInfo { name, arch })
    }

    /// The system's name without its version, e.g. `Lubuntu` or `Ubuntu Studio`.
    pub fn product(&self) -> &str {
        let end = self
            .name
            .split_whitespace()
            .find(|w| w.starts_with(|c: char| c.is_ascii_digit()))
            .and_then(|w| self.name.find(w))
            .unwrap_or(self.name.len());
        self.name[..end].trim()
    }
}

/// One entry of `install-sources.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallSource {
    pub id: String,
    pub path: String,
    pub default: bool,
    pub kind: String,
    pub variant: String,
}

/// Parse the subset of `install-sources.yaml` Hitch needs: a top-level list of maps whose
/// scalar keys sit at the first indent. Nested maps (translated names) are ignored.
pub fn parse_install_sources(yaml: &str) -> Vec<InstallSource> {
    let mut out: Vec<InstallSource> = Vec::new();
    let mut key_indent: Option<usize> = None;
    for raw in yaml.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() || line.trim_start().starts_with('#') || line == "---" {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let mut body = line.trim_start();
        if indent == 0 {
            let Some(rest) = body.strip_prefix('-') else {
                continue;
            };
            out.push(InstallSource::default());
            let rest_trim = rest.trim_start();
            key_indent = Some(1 + rest.len() - rest_trim.len());
            body = rest_trim;
            if body.is_empty() {
                continue;
            }
        } else if Some(indent) != key_indent {
            continue; // nested value
        }
        let Some(cur) = out.last_mut() else { continue };
        let Some((k, v)) = body.split_once(':') else {
            continue;
        };
        let v = unquote(v.trim());
        match k.trim() {
            "id" => cur.id = v,
            "path" => cur.path = v,
            "default" => cur.default = v == "true",
            "type" => cur.kind = v,
            "variant" => cur.variant = v,
            _ => {}
        }
    }
    out.retain(|s| !s.path.is_empty());
    out
}

fn unquote(v: &str) -> String {
    let v = v
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(v);
    v.to_string()
}

/// The squashfs images that make up the installed system, bottom layer first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub layers: Vec<String>,
    /// Packages to purge after unpacking (single layout only).
    pub manifest_remove: Option<String>,
    /// Source id from `install-sources.yaml`, when the ISO is layered.
    pub source_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    NoSquashfs,
    UnknownSource { wanted: String, known: Vec<String> },
    MissingLayer(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::NoSquashfs => {
                write!(
                    f,
                    "no installable squashfs found in the ISO's casper folder"
                )
            }
            LayoutError::UnknownSource { wanted, known } => write!(
                f,
                "the ISO has no install source '{wanted}' (it has: {})",
                known.join(", ")
            ),
            LayoutError::MissingLayer(l) => write!(f, "the ISO is missing layer {l}"),
        }
    }
}

impl std::error::Error for LayoutError {}

/// Choose the layers to unpack.
///
/// `files` are the file names in the casper folder; `install_sources` is the text of
/// `install-sources.yaml`, if present; `source` picks an install source by id (default: the
/// one marked `default`, else the first desktop one); `lang` adds that language's layers.
pub fn select_layout(
    files: &[String],
    install_sources: Option<&str>,
    source: Option<&str>,
    lang: &str,
) -> Result<Layout, LayoutError> {
    let has = |f: &str| files.iter().any(|x| x == f);

    let sources = install_sources
        .map(parse_install_sources)
        .unwrap_or_default();
    let layered: Vec<&InstallSource> = sources
        .iter()
        .filter(|s| s.kind.is_empty() || s.kind.starts_with("fsimage"))
        .collect();

    if !layered.is_empty() {
        let chosen = match source {
            Some(id) => layered
                .iter()
                .find(|s| s.id == id)
                .copied()
                .ok_or_else(|| LayoutError::UnknownSource {
                    wanted: id.to_string(),
                    known: layered.iter().map(|s| s.id.clone()).collect(),
                })?,
            None => layered
                .iter()
                .find(|s| s.default)
                .or_else(|| layered.iter().find(|s| s.variant == "desktop"))
                .copied()
                .unwrap_or(layered[0]),
        };
        let stem = chosen
            .path
            .strip_suffix(".squashfs")
            .unwrap_or(&chosen.path);
        let parts: Vec<&str> = stem.split('.').collect();
        let mut layers = Vec::new();
        for i in 1..=parts.len() {
            let base = parts[..i].join(".");
            if base.ends_with(".live") || base == "live" {
                continue;
            }
            let file = format!("{base}.squashfs");
            if !has(&file) {
                return Err(LayoutError::MissingLayer(file));
            }
            layers.push(file);
            if let Some(l) = lang_layer(&has, &base, lang) {
                layers.push(l);
            }
        }
        return Ok(Layout {
            layers,
            manifest_remove: None,
            source_id: Some(chosen.id.clone()),
        });
    }

    if has("filesystem.squashfs") {
        let manifest_remove = [
            "filesystem.manifest-remove",
            "filesystem.manifest-minimal-remove",
        ]
        .into_iter()
        .find(|f| has(f))
        .map(str::to_string);
        return Ok(Layout {
            layers: vec!["filesystem.squashfs".into()],
            manifest_remove,
            source_id: None,
        });
    }

    // Layers without an install-sources.yaml (Lubuntu, whose installer needs none): the
    // longest chain of non-live layers, e.g. minimal + minimal.standard.
    let top = files
        .iter()
        .filter_map(|f| f.strip_suffix(".squashfs"))
        .filter(|stem| {
            let parts: Vec<&str> = stem.split('.').collect();
            !parts.contains(&"live")
                && !(parts.len() > 1 && is_language_code(parts[parts.len() - 1]))
                && (1..=parts.len()).all(|i| has(&format!("{}.squashfs", parts[..i].join("."))))
        })
        .max_by_key(|stem| stem.split('.').count());
    if let Some(top) = top {
        let parts: Vec<&str> = top.split('.').collect();
        let mut layers = Vec::new();
        for i in 1..=parts.len() {
            let base = parts[..i].join(".");
            layers.push(format!("{base}.squashfs"));
            if let Some(l) = lang_layer(&has, &base, lang) {
                layers.push(l);
            }
        }
        return Ok(Layout {
            layers,
            manifest_remove: None,
            source_id: None,
        });
    }
    Err(LayoutError::NoSquashfs)
}

/// The language layer on top of `base`: `minimal.de.squashfs`; for a code with a script
/// (`zh-hans`) the ISO may name it by the language alone (`minimal.zh.squashfs`).
fn lang_layer(has: &impl Fn(&str) -> bool, base: &str, lang: &str) -> Option<String> {
    if lang.is_empty() {
        return None;
    }
    let short = lang.split('-').next().unwrap_or(lang);
    [lang, short]
        .into_iter()
        .map(|l| format!("{base}.{l}.squashfs"))
        .find(|f| has(f))
}

/// `fr`, `pt`, `zh-hans`: the last part of a language layer's name.
fn is_language_code(s: &str) -> bool {
    let (lang, script) = s.split_once('-').unwrap_or((s, ""));
    (2..=3).contains(&lang.len())
        && lang.chars().all(|c| c.is_ascii_lowercase())
        && script.chars().all(|c| c.is_ascii_lowercase())
}

/// Package names from a `filesystem.manifest-remove` file (one per line; `name` or
/// `name version`).
/// The packages an `apt-get --simulate` run would remove ("Purg pkg [1.0]", "Remv pkg"),
/// without an architecture suffix.
pub fn removed_by_plan(plan: &str) -> Vec<String> {
    plan.lines()
        .filter_map(|l| {
            let rest = l
                .strip_prefix("Purg ")
                .or_else(|| l.strip_prefix("Remv "))?;
            let name = rest.split_whitespace().next()?;
            Some(name.split(':').next().unwrap_or(name).to_string())
        })
        .collect()
}

pub fn parse_manifest_remove(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|p| !p.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Whether a package from a remove list may go. The bootloader, shim and kernels stay even
/// when the ISO's list names them: its installer removes them only to reinstall the right
/// ones for the PC, and a Hitch drive needs them to boot anywhere. Language support for the
/// build's language stays too (the installer keeps the packs for the language you pick).
pub fn may_remove(pkg: &str, lang: &str) -> bool {
    const KEEP_PREFIXES: &[&str] = &["grub", "shim", "linux-", "efibootmgr", "mokutil"];
    !KEEP_PREFIXES.iter().any(|p| pkg.starts_with(p)) && !is_language_pack_for(pkg, lang)
}

/// Language packs to add for `locale` (`de_DE`), going by what the system has for English:
/// the base packs always, the desktop's, LibreOffice's, Firefox's, ... when those are there.
/// Packages already installed are left out; English needs none.
pub fn language_packs_wanted(locale: &str, installed: &BTreeSet<String>) -> Vec<String> {
    let code = hitch_core::lang::pack_code(locale);
    if code == "en" {
        return Vec::new();
    }
    let region = locale.to_lowercase().replace('_', "-"); // pt-br, zh-cn
    let has = |prefix: &str| installed.iter().any(|p| p.starts_with(prefix));
    let mut v = vec![
        format!("language-pack-{code}"),
        format!("language-pack-{code}-base"),
    ];
    if has("language-pack-gnome-") {
        v.push(format!("language-pack-gnome-{code}"));
        v.push(format!("language-pack-gnome-{code}-base"));
    }
    // Plasma's own translations (Ubuntu Studio has Plasma but no KDE pack installed, and
    // check-language-support does not name one).
    if has("language-pack-kde-") || has("plasma-workspace") {
        v.push(format!("language-pack-kde-{code}"));
    }
    if has("firefox") {
        v.push(format!("firefox-locale-{code}"));
    }
    if has("thunderbird") {
        v.push(format!("thunderbird-locale-{code}"));
    }
    if has("libreoffice-core") {
        for f in ["libreoffice-l10n-", "libreoffice-help-"] {
            v.push(format!("{f}{code}"));
            v.push(format!("{f}{region}"));
        }
    }
    if has("gnome-user-docs") {
        v.push(format!("gnome-user-docs-{code}"));
    }
    v.dedup();
    v.retain(|p| !installed.contains(p));
    v
}

/// `language-pack-en`, `libreoffice-l10n-en-gb`, `hunspell-en-us`, `firefox-locale-en`, ...
fn is_language_pack_for(pkg: &str, lang: &str) -> bool {
    const FAMILIES: &[&str] = &[
        "language-pack-gnome-",
        "language-pack-kde-",
        "language-pack-",
        "libreoffice-l10n-",
        "libreoffice-help-",
        "firefox-locale-",
        "thunderbird-locale-",
        "gnome-user-docs-",
        "hunspell-",
        "hyphen-",
        "mythes-",
    ];
    let Some(rest) = FAMILIES.iter().find_map(|f| pkg.strip_prefix(f)) else {
        return false;
    };
    rest == lang || rest.strip_prefix(lang).is_some_and(|r| r.starts_with('-'))
}

/// Packages that belong to the live session or its installer, removed when present.
pub const LIVE_ONLY_PACKAGES: &[&str] = &[
    "casper",
    "lupin-casper",
    "live-boot",
    "live-boot-initramfs-tools",
    "live-config",
    "live-config-systemd",
    "ubiquity",
    "ubiquity-casper",
    "ubiquity-frontend-gtk",
    "ubiquity-frontend-kde",
    "ubiquity-slideshow-ubuntu",
    "ubiquity-slideshow-mint",
    "ubiquity-ubuntu-artwork",
    "calamares",
    "calamares-settings-ubuntu",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_removals_are_read() {
        let plan = "NOTE: This is only a simulation!\nRemv libfoo:amd64 [1.0] [x]\n\
                    Purg casper [1.2]\nInst something [2]\n";
        assert_eq!(removed_by_plan(plan), ["libfoo", "casper"]);
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const NOBLE_SOURCES: &str = r#"- default: true
  description:
    en: A minimal but usable Ubuntu Desktop.
  id: ubuntu-desktop-minimal
  locale_support: langpack
  name:
    en: Default selection
  path: minimal.squashfs
  size: 5920000000
  type: fsimage-layered
  variant: desktop
- default: false
  description:
    en: A full featured Ubuntu Desktop.
  id: ubuntu-desktop
  locale_support: langpack
  name:
    en: Extended selection
  path: minimal.standard.squashfs
  size: 6890000000
  type: fsimage-layered
  variant: desktop
"#;

    fn noble_files() -> Vec<String> {
        names(&[
            "minimal.squashfs",
            "minimal.en.squashfs",
            "minimal.de.squashfs",
            "minimal.standard.squashfs",
            "minimal.standard.en.squashfs",
            "minimal.standard.live.squashfs",
            "install-sources.yaml",
            "vmlinuz",
            "initrd",
        ])
    }

    #[test]
    fn parses_disk_info() {
        let i = IsoInfo::parse("Ubuntu 24.04.1 LTS \"Noble Numbat\" - Release amd64 (20240827)\n")
            .unwrap();
        assert_eq!(i.name, "Ubuntu 24.04.1 LTS");
        assert_eq!(i.arch.as_deref(), Some("amd64"));
        let m = IsoInfo::parse("Linux Mint 22 \"Wilma\" - Release amd64 20240722").unwrap();
        assert_eq!(m.name, "Linux Mint 22");
        assert_eq!(m.product(), "Linux Mint");
        let s =
            IsoInfo::parse("Ubuntu Studio 26.04 LTS \"Resolute Raccoon\" - Release amd64").unwrap();
        assert_eq!(s.product(), "Ubuntu Studio");
        assert!(IsoInfo::parse("").is_none());
    }

    #[test]
    fn parses_install_sources() {
        let s = parse_install_sources(NOBLE_SOURCES);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].id, "ubuntu-desktop-minimal");
        assert!(s[0].default);
        assert_eq!(s[1].path, "minimal.standard.squashfs");
        assert_eq!(s[1].kind, "fsimage-layered");
        assert_eq!(s[1].variant, "desktop");
    }

    #[test]
    fn stacks_default_source_with_language() {
        let l = select_layout(&noble_files(), Some(NOBLE_SOURCES), None, "en").unwrap();
        assert_eq!(
            l.layers,
            names(&["minimal.squashfs", "minimal.en.squashfs"])
        );
        assert_eq!(l.source_id.as_deref(), Some("ubuntu-desktop-minimal"));
    }

    #[test]
    fn stacks_chosen_source_and_skips_live_layer() {
        let l = select_layout(
            &noble_files(),
            Some(NOBLE_SOURCES),
            Some("ubuntu-desktop"),
            "en",
        )
        .unwrap();
        assert_eq!(
            l.layers,
            names(&[
                "minimal.squashfs",
                "minimal.en.squashfs",
                "minimal.standard.squashfs",
                "minimal.standard.en.squashfs",
            ])
        );
        assert!(!l.layers.iter().any(|x| x.contains("live")));
    }

    #[test]
    fn unknown_source_and_missing_layer_are_errors() {
        assert!(matches!(
            select_layout(&noble_files(), Some(NOBLE_SOURCES), Some("nope"), "en"),
            Err(LayoutError::UnknownSource { .. })
        ));
        let files = names(&["minimal.standard.squashfs"]);
        assert_eq!(
            select_layout(&files, Some(NOBLE_SOURCES), Some("ubuntu-desktop"), "en"),
            Err(LayoutError::MissingLayer("minimal.squashfs".into()))
        );
    }

    #[test]
    fn single_squashfs_layout() {
        let files = names(&[
            "filesystem.squashfs",
            "filesystem.manifest",
            "filesystem.manifest-remove",
        ]);
        let l = select_layout(&files, None, None, "en").unwrap();
        assert_eq!(l.layers, names(&["filesystem.squashfs"]));
        assert_eq!(
            l.manifest_remove.as_deref(),
            Some("filesystem.manifest-remove")
        );
        assert_eq!(
            select_layout(&names(&["vmlinuz"]), None, None, "en"),
            Err(LayoutError::NoSquashfs)
        );
    }

    #[test]
    fn boot_packages_are_never_removed() {
        for p in [
            "shim-signed",
            "grub-efi-amd64-signed",
            "grub-efi-amd64-bin",
            "linux-generic",
            "language-pack-en",
            "language-pack-gnome-en-base",
            "libreoffice-help-en-us",
            "hunspell-en-gb",
            "firefox-locale-en",
        ] {
            assert!(!may_remove(p, "en"), "{p}");
        }
        for p in [
            "casper",
            "ubiquity",
            "language-pack-de",
            "libreoffice-l10n-es",
            "hunspell-eo",
            "gparted",
        ] {
            assert!(may_remove(p, "en"), "{p}");
        }
    }

    #[test]
    fn parses_manifest_remove() {
        assert_eq!(
            parse_manifest_remove("casper\nubiquity 24.04.1\n\nlupin-casper\n"),
            names(&["casper", "ubiquity", "lupin-casper"])
        );
    }

    #[test]
    fn language_packs_follow_what_english_has() {
        let installed: BTreeSet<String> = [
            "language-pack-en",
            "language-pack-kde-en",
            "firefox",
            "libreoffice-core",
            "language-pack-pt-base",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(
            language_packs_wanted("pt_BR", &installed),
            [
                "language-pack-pt",
                "language-pack-kde-pt",
                "firefox-locale-pt",
                "libreoffice-l10n-pt",
                "libreoffice-l10n-pt-br",
                "libreoffice-help-pt",
                "libreoffice-help-pt-br",
            ]
        );
        assert!(language_packs_wanted("en_GB", &installed).is_empty());
        assert_eq!(
            language_packs_wanted("zh_CN", &BTreeSet::new()),
            ["language-pack-zh-hans", "language-pack-zh-hans-base"]
        );
        // Plasma without a KDE pack (Ubuntu Studio) still gets Plasma's translations.
        let plasma: BTreeSet<String> = ["plasma-workspace".to_string()].into();
        assert!(language_packs_wanted("ja_JP", &plasma).contains(&"language-pack-kde-ja".into()));
    }

    #[test]
    fn layers_without_install_sources_are_found_by_name() {
        let files: Vec<String> = [
            "initrd",
            "minimal.squashfs",
            "minimal.standard.squashfs",
            "minimal.standard.live.squashfs",
            "minimal.standard.fr.squashfs",
            "minimal.manifest",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let l = select_layout(&files, None, None, "fr").unwrap();
        assert_eq!(
            l.layers,
            [
                "minimal.squashfs",
                "minimal.standard.squashfs",
                "minimal.standard.fr.squashfs"
            ]
        );
        let l = select_layout(&files, None, None, "en").unwrap();
        assert_eq!(l.layers, ["minimal.squashfs", "minimal.standard.squashfs"]);
        // Chinese layers are named by the language alone.
        let mut zh = files.clone();
        zh.push("minimal.zh.squashfs".into());
        let l = select_layout(&zh, None, None, "zh-hans").unwrap();
        assert_eq!(
            l.layers,
            [
                "minimal.squashfs",
                "minimal.zh.squashfs",
                "minimal.standard.squashfs"
            ]
        );
        assert!(matches!(
            select_layout(&["vmlinuz".to_string()], None, None, "en"),
            Err(LayoutError::NoSquashfs)
        ));
    }
}
