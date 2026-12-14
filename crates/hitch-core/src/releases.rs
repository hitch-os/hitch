//! Which releases of a distro are supported right now, read from the distros' own lists (or,
//! where a distro publishes none, from endoflife.date), so new releases appear and old ones
//! go without a new app. A catalog entry with `[entry.releases]` is a template: `{version}` in
//! its name and download URLs is filled in for each release (see [`Catalog::expand`]).
//!
//! The lists only decide what is offered: every ISO is still checked against the distro's own
//! checksums (and signature, where it signs them).
//!
//! [`Catalog::expand`]: crate::catalog::Catalog::expand

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSource {
    /// Where the supported releases are listed. None: only `known`.
    #[serde(default)]
    pub list: Option<ListKind>,
    #[serde(default)]
    pub url: Option<String>,
    /// Offered when the list cannot be read (offline), newest first; "26.04 LTS" marks an LTS.
    pub known: Vec<String>,
    /// Releases Hitch has boot-tested; others show as untested.
    #[serde(default)]
    pub tested: Vec<String>,
    /// Only this release and newer (older ones are built differently, e.g. Pop!_OS before
    /// COSMIC).
    #[serde(default)]
    pub from: Option<String>,
    /// Years an LTS release is supported when shorter than the list says (Ubuntu's flavours:
    /// 3, where Ubuntu itself has 5).
    #[serde(default)]
    pub lts_years: Option<u32>,
    /// Keep only the newest point release of each major version (Mint: 22.3, not 22.2).
    #[serde(default)]
    pub one_per_major: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListKind {
    /// An endoflife.date product: releases in standard support. (Ubuntu's own meta-release
    /// file is no use here: it marks releases in paid extended maintenance as supported.)
    Endoflife,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// "26.04", "22.3", "18".
    pub version: String,
    pub lts: bool,
    /// Release date, "2026-04-23", where the list gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
}

impl Release {
    /// "26.04 LTS" or "26.10".
    pub fn label(&self) -> String {
        if self.lts {
            format!("{} LTS", self.version)
        } else {
            self.version.clone()
        }
    }

    /// From a `known` entry: "26.04 LTS" or "18".
    pub fn parse_known(s: &str) -> Release {
        match s.trim().strip_suffix(" LTS") {
            Some(v) => Release {
                version: v.trim().to_string(),
                lts: true,
                released: None,
            },
            None => Release {
                version: s.trim().to_string(),
                lts: false,
                released: None,
            },
        }
    }
}

impl ReleaseSource {
    /// The releases to offer: from the list when it was read, else `known`; `from` and
    /// `lts_years` applied (`today`: "2026-12-14"); newest first.
    pub fn offered(&self, listed: Option<&[Release]>, today: &str) -> Vec<Release> {
        let mut out: Vec<Release> = match listed {
            Some(l) if !l.is_empty() => l.to_vec(),
            _ => self.known.iter().map(|k| Release::parse_known(k)).collect(),
        };
        if let Some(from) = &self.from {
            out.retain(|r| version_key(&r.version) >= version_key(from));
        }
        if let Some(years) = self.lts_years {
            out.retain(|r| match (&r.released, r.lts) {
                (Some(d), true) => add_years(d, years).as_str() > today,
                _ => true,
            });
        }
        sort_newest_first(&mut out);
        out.dedup_by(|a, b| a.version == b.version);
        out
    }

    pub fn is_tested(&self, version: &str) -> bool {
        self.tested.iter().any(|t| t == version)
    }

    /// Read the list's text (`list` kind) into releases.
    pub fn parse(&self, text: &str) -> Vec<Release> {
        match self.list {
            Some(ListKind::Endoflife) => parse_endoflife(text, self.one_per_major),
            None => Vec::new(),
        }
    }
}

/// endoflife.date's `/api/v1/products/<name>/`: releases still in standard support (not
/// past their end of life; paid extended maintenance does not count), numbered ones only
/// (Mint's LMDE is its own entry). With `one_per_major`, only the newest point release of each
/// major (Mint 22.3, not 22.2).
pub fn parse_endoflife(json: &str, one_per_major: bool) -> Vec<Release> {
    #[derive(Deserialize)]
    struct Doc {
        result: Product,
    }
    #[derive(Deserialize)]
    struct Product {
        releases: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        name: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default, rename = "isMaintained")]
        maintained: bool,
        #[serde(default, rename = "isEol")]
        eol: Option<bool>,
        #[serde(default, rename = "releaseDate")]
        released: Option<String>,
    }
    let Ok(doc) = serde_json::from_str::<Doc>(json) else {
        return Vec::new();
    };
    let mut out: Vec<Release> = Vec::new();
    for e in doc.result.releases {
        // "Maintained" counts paid extended maintenance; end of life is the end of standard
        // support.
        let supported = match e.eol {
            Some(eol) => !eol,
            None => e.maintained,
        };
        if !supported || !e.name.split('.').all(is_number) {
            continue;
        }
        let major = e.name.split('.').next().unwrap_or_default().to_string();
        let r = Release {
            lts: e.label.as_deref().is_some_and(|l| l.contains("LTS")),
            version: e.name,
            released: e.released,
        };
        if !one_per_major {
            out.push(r);
            continue;
        }
        match out
            .iter_mut()
            .find(|o| o.version.split('.').next() == Some(major.as_str()))
        {
            Some(o) if version_key(&r.version) > version_key(&o.version) => *o = r,
            Some(_) => {}
            None => out.push(r),
        }
    }
    sort_newest_first(&mut out);
    out
}

/// "2024-04-25" + 3 years = "2027-04-25".
fn add_years(date: &str, years: u32) -> String {
    match date.split_once('-') {
        Some((y, rest)) => match y.parse::<u32>() {
            Ok(y) => format!("{}-{rest}", y + years),
            Err(_) => date.to_string(),
        },
        None => date.to_string(),
    }
}

/// Today's date, "2026-12-14" (UTC), from the system clock.
pub fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian (Howard Hinnant's method).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

pub fn version_key(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn sort_newest_first(r: &mut [Release]) {
    r.sort_by_key(|x| std::cmp::Reverse(version_key(&x.version)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(v: &str, lts: bool) -> Release {
        Release {
            version: v.into(),
            lts,
            released: None,
        }
    }

    #[test]
    fn flavours_drop_lts_releases_past_their_shorter_support() {
        let src = ReleaseSource {
            list: Some(ListKind::Endoflife),
            url: None,
            known: vec![],
            tested: vec![],
            from: None,
            lts_years: Some(3),
            one_per_major: false,
        };
        let dated = |v: &str, d: &str| Release {
            version: v.into(),
            lts: true,
            released: Some(d.into()),
        };
        let listed = [
            dated("26.04", "2026-04-23"),
            dated("24.04", "2024-04-25"),
            dated("22.04", "2022-04-21"),
        ];
        let v: Vec<String> = src
            .offered(Some(&listed), "2026-12-14")
            .into_iter()
            .map(|r| r.version)
            .collect();
        assert_eq!(v, ["26.04", "24.04"]);
    }

    #[test]
    fn today_is_a_date() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_436), (2025, 12, 14));
        assert_eq!(today().len(), 10);
    }

    #[test]
    fn endoflife_keeps_maintained_newest_points() {
        let json = r#"{"result":{"name":"linuxmint","releases":[
            {"name":"22.3","label":"22.3 'Zena' (LTS)","isMaintained":true},
            {"name":"lmde7","label":"LMDE 7","isMaintained":true},
            {"name":"22.2","label":"22.2 'Zara' (LTS)","isMaintained":true},
            {"name":"21.3","label":"21.3 'Virginia' (LTS)","isMaintained":true},
            {"name":"20.3","label":"20.3 (LTS)","isMaintained":false}]}}"#;
        let versions = |json: &str, one: bool| -> Vec<String> {
            parse_endoflife(json, one)
                .into_iter()
                .map(|r| r.version)
                .collect()
        };
        assert_eq!(versions(json, true), ["22.3", "21.3"]);
        assert!(versions("<html>not json</html>", true).is_empty());
        // Ubuntu: 26.10 and 26.04 both stay; past standard support goes, whatever
        // "maintained" says (paid extended maintenance).
        let ubuntu = r#"{"result":{"releases":[
            {"name":"26.10","label":"26.10","isMaintained":true,"isEol":false},
            {"name":"26.04","label":"26.04 (LTS)","isMaintained":true,"isEol":false},
            {"name":"25.10","label":"25.10","isMaintained":false,"isEol":true},
            {"name":"20.04","label":"20.04 (LTS)","isMaintained":true,"isEol":true}]}}"#;
        assert_eq!(versions(ubuntu, false), ["26.10", "26.04"]);
    }

    #[test]
    fn offline_falls_back_to_known_and_from_cuts_old_ones() {
        let src = ReleaseSource {
            list: Some(ListKind::Endoflife),
            url: None,
            known: vec!["24.04 LTS".into(), "26.04 LTS".into()],
            tested: vec!["24.04".into()],
            from: Some("24.04".into()),
            lts_years: None,
            one_per_major: false,
        };
        assert_eq!(
            src.offered(None, "2026-12-14"),
            [r("26.04", true), r("24.04", true)]
        );
        let listed = [r("26.04", true), r("24.04", true), r("22.04", true)];
        assert_eq!(
            src.offered(Some(&listed), "2026-12-14"),
            [r("26.04", true), r("24.04", true)]
        );
        assert!(src.is_tested("24.04") && !src.is_tested("26.04"));
        assert_eq!(r("26.04", true).label(), "26.04 LTS");
        assert_eq!(r("26.10", false).label(), "26.10");
    }
}
