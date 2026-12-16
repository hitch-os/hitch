//! The builder VM's tools, as Alpine packages: which ones, and which files to fetch for them.
//!
//! The app downloads them itself (over the PC's own connection: QEMU's user network is slow
//! for many small downloads) into a local repository: Alpine's own signed `APKINDEX.tar.gz`
//! plus the package files it names. The VM installs from that with `apk`, which checks the
//! index's signature with Alpine's keys and every package against the index. Kept, the same
//! repository makes later builds work offline.

use std::collections::{BTreeSet, HashMap, VecDeque};

/// Packages the builder needs beyond Alpine's base.
pub const GUEST_PACKAGES: &[&str] = &[
    "coreutils",
    "util-linux",
    "e2fsprogs",
    // tune2fs
    "e2fsprogs-extra",
    "sgdisk",
    "dosfstools",
    "findutils",
    "zstd",
    "xz",
];

/// More for the builders that run a container (Fedora Atomic / Bazzite with `bootc`, NixOS
/// with the `nix` image): podman, partprobe, and udev (bootc runs `udevadm settle`).
pub const CONTAINER_PACKAGES: &[&str] = &["podman", "parted", "eudev"];

/// Whether `builder` (a `hitch-build` subcommand) runs a container in the VM: it then needs
/// [`CONTAINER_PACKAGES`], a scratch disk and no ISO.
pub fn uses_containers(builder: &str) -> bool {
    matches!(builder, "atomic" | "nixos")
}

/// The packages the VM installs for `builder`.
pub fn packages_for(builder: &str) -> Vec<&'static str> {
    let mut p = GUEST_PACKAGES.to_vec();
    if uses_containers(builder) {
        p.extend(CONTAINER_PACKAGES);
    }
    p
}

/// Alpine's repositories the tools come from, in the order `apk` searches them.
pub const REPOS: &[&str] = &["main", "community"];

/// Alpine's package server.
pub const MIRROR: &str = "https://dl-cdn.alpinelinux.org/alpine";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: String,
    /// Dependency names (versions and conflicts dropped), e.g. `so:libc.musl-x86_64.so.1`.
    pub depends: Vec<String>,
    /// What else it provides, e.g. `cmd:sgdisk` or `so:libuuid.so.1`.
    pub provides: Vec<String>,
    /// `install_if`: apk adds this package by itself once all of these are installed (how
    /// `util-linux` brings `lsblk`, `flock` and the rest). `!name`: only while name is not.
    pub install_if: Vec<String>,
    /// Which repository's index listed it.
    pub repo: String,
}

impl Package {
    /// Its file in the repository: `name-version.apk`.
    pub fn file_name(&self) -> String {
        format!("{}-{}.apk", self.name, self.version)
    }
}

/// `name>=1.2` / `so:libfoo.so.1=1.2` -> the name alone.
fn bare(token: &str) -> &str {
    token
        .split(['<', '>', '=', '~'])
        .next()
        .unwrap_or(token)
        .trim()
}

/// The packages in an `APKINDEX` text (records of `X:value` lines, blank-line separated).
pub fn parse_index(text: &str, repo: &str) -> Vec<Package> {
    let mut out = Vec::new();
    for record in text.split("\n\n") {
        let (mut name, mut version) = (None, None);
        let (mut depends, mut provides, mut install_if) = (Vec::new(), Vec::new(), Vec::new());
        for line in record.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            match key {
                "P" => name = Some(value.trim().to_string()),
                "V" => version = Some(value.trim().to_string()),
                "D" => depends.extend(
                    value
                        .split_whitespace()
                        .filter(|d| !d.starts_with('!'))
                        .map(|d| bare(d).to_string()),
                ),
                "p" => provides.extend(value.split_whitespace().map(|p| bare(p).to_string())),
                "i" => install_if.extend(value.split_whitespace().map(|p| bare(p).to_string())),
                _ => {}
            }
        }
        if let (Some(name), Some(version)) = (name, version) {
            // Names and versions become file names: keep them plain.
            let plain = |s: &str| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
            };
            if plain(&name) && plain(&version) {
                out.push(Package {
                    name,
                    version,
                    depends,
                    provides,
                    install_if,
                    repo: repo.to_string(),
                });
            }
        }
    }
    out
}

/// What the live system has installed before the tools come (its world is `alpine-base`; the
/// packages are on the Alpine ISO, which the VM keeps as a repository too).
pub const BASE: &[&str] = &["alpine-base"];

/// The packages to fetch for `wanted`: their dependencies, and the ones apk adds by
/// `install_if` once those are in, from `packages` (all repositories' indexes, searched in
/// order). `installed` (with its dependencies) counts for `install_if` conditions, but its
/// packages are fetched too when `wanted` needs them: the live system doesn't have all of
/// them, and apk wants the index's version. A dependency is met by the package of that name,
/// else by the first package providing it. Errors name what no index has.
pub fn resolve(
    packages: &[Package],
    wanted: &[&str],
    installed: &[&str],
) -> Result<Vec<Package>, String> {
    let mut by_name: HashMap<&str, &Package> = HashMap::new();
    let mut by_provide: HashMap<&str, &Package> = HashMap::new();
    for p in packages {
        by_name.entry(p.name.as_str()).or_insert(p);
        for x in &p.provides {
            by_provide.entry(x.as_str()).or_insert(p);
        }
    }
    let mut missing = Vec::new();
    // What the system has: `installed` and everything it depends on.
    let mut have: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<&str> = installed.iter().copied().collect();
    while let Some(dep) = queue.pop_front() {
        if let Some(p) = by_name.get(dep).or_else(|| by_provide.get(dep))
            && have.insert(p.name.as_str())
        {
            queue.extend(p.depends.iter().map(String::as_str));
        }
    }
    let mut chosen: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<&str> = wanted.iter().copied().collect();
    loop {
        while let Some(dep) = queue.pop_front() {
            let Some(p) = by_name.get(dep).or_else(|| by_provide.get(dep)) else {
                missing.push(dep.to_string());
                continue;
            };
            if chosen.insert(p.name.as_str()) {
                queue.extend(p.depends.iter().map(String::as_str));
            }
        }
        // `install_if`: a package comes once all its conditions hold.
        let in_set = |set: &BTreeSet<&str>, c: &str| {
            set.contains(c)
                || set
                    .iter()
                    .any(|n| by_name[n].provides.iter().any(|x| x == c))
        };
        let has = |c: &str| in_set(&chosen, c) || in_set(&have, c);
        let triggered: Vec<&str> = packages
            .iter()
            .filter(|p| {
                !p.install_if.is_empty()
                    && !chosen.contains(p.name.as_str())
                    && !have.contains(p.name.as_str())
            })
            .filter(|p| {
                p.install_if.iter().all(|c| match c.strip_prefix('!') {
                    Some(not) => !has(not),
                    None => has(c),
                })
                // Brought by what we add, not by the base system alone (that has its own).
                && p.install_if
                    .iter()
                    .any(|c| !c.starts_with('!') && in_set(&chosen, c))
            })
            .map(|p| p.name.as_str())
            .collect();
        if triggered.is_empty() {
            break;
        }
        queue.extend(triggered);
    }
    if !missing.is_empty() {
        missing.sort();
        missing.dedup();
        return Err(format!(
            "Alpine's package list has nothing for {}",
            missing.join(", ")
        ));
    }
    Ok(chosen.into_iter().map(|n| by_name[n].clone()).collect())
}

/// "alpine-virt-3.25.0-x86_64.iso" -> "v3.25".
pub fn branch(iso_name: &str) -> Option<String> {
    let rest = iso_name.strip_prefix("alpine-virt-")?;
    let version = rest.split('-').next()?;
    let mut parts = version.split('.');
    let (major, minor) = (parts.next()?, parts.next()?);
    if major.parse::<u32>().is_err() || minor.parse::<u32>().is_err() {
        return None;
    }
    Some(format!("v{major}.{minor}"))
}

/// Where a package or index is on Alpine's server: `{MIRROR}/{branch}/{repo}/x86_64/{file}`.
pub fn url(branch: &str, repo: &str, file: &str) -> String {
    format!("{MIRROR}/{branch}/{repo}/x86_64/{file}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "C:Q1abc=\nP:musl\nV:1.2.5-r10\nA:x86_64\np:so:libc.musl-x86_64.so.1=1\n\n\
C:Q1def=\nP:sgdisk\nV:1.0.10-r1\nD:so:libc.musl-x86_64.so.1 so:libuuid.so.1 so:libstdc++.so.6 !gptfdisk-old\np:cmd:sgdisk=1.0.10-r1\n\n\
P:libuuid\nV:2.42.4-r3\nD:so:libc.musl-x86_64.so.1\np:so:libuuid.so.1=1.3.0\n\n\
P:libstdc++\nV:15.2.0-r9\nD:so:libc.musl-x86_64.so.1 libgcc>=15.2.0\np:so:libstdc++.so.6=6.0.34\n\n\
P:libgcc\nV:15.2.0-r9\nD:so:libc.musl-x86_64.so.1\n\n\
P:util-linux\nV:2.42.4-r3\n\n\
P:lsblk\nV:2.42.4-r3\nD:so:libc.musl-x86_64.so.1\ni:util-linux=2.42.4-r3\n\n\
P:util-linux-openrc\nV:2.42.4-r3\ni:util-linux=2.42.4-r3 openrc\n\n\
P:util-linux-doc\nV:2.42.4-r3\ni:util-linux=2.42.4-r3 docs\n\n\
P:openrc\nV:0.62-r0\n\n\
P:evil/../name\nV:1\n\n";
    const COMMUNITY: &str = "P:zstd\nV:1.5.7-r2\nD:so:libc.musl-x86_64.so.1\n";

    fn all() -> Vec<Package> {
        let mut v = parse_index(MAIN, "main");
        v.extend(parse_index(COMMUNITY, "community"));
        v
    }

    #[test]
    fn an_index_is_read_and_odd_names_are_left_out() {
        let p = all();
        assert_eq!(p.len(), 11);
        let s = p.iter().find(|p| p.name == "sgdisk").unwrap();
        assert_eq!(s.file_name(), "sgdisk-1.0.10-r1.apk");
        assert_eq!(
            s.depends,
            [
                "so:libc.musl-x86_64.so.1",
                "so:libuuid.so.1",
                "so:libstdc++.so.6"
            ]
        );
        assert_eq!(s.provides, ["cmd:sgdisk"]);
        assert!(!p.iter().any(|p| p.name.contains('/')));
    }

    #[test]
    fn dependencies_are_followed_through_provides_and_repos() {
        let got = resolve(&all(), &["sgdisk", "zstd"], &[]).unwrap();
        let names: Vec<&str> = got.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            ["libgcc", "libstdc++", "libuuid", "musl", "sgdisk", "zstd"]
        );
        assert_eq!(
            got.iter().find(|p| p.name == "zstd").unwrap().repo,
            "community"
        );
        assert_eq!(
            url("v3.25", "main", "musl-1.2.5-r10.apk"),
            "https://dl-cdn.alpinelinux.org/alpine/v3.25/main/x86_64/musl-1.2.5-r10.apk"
        );
    }

    #[test]
    fn install_if_brings_the_parts_once_their_conditions_hold() {
        let names = |w: &[&str]| -> Vec<String> {
            resolve(&all(), w, &[])
                .unwrap()
                .into_iter()
                .map(|p| p.name)
                .collect()
        };
        let got = names(&["util-linux"]);
        assert!(
            got.contains(&"lsblk".into()) && got.contains(&"musl".into()),
            "{got:?}"
        );
        assert!(!got.contains(&"util-linux-openrc".into()), "no openrc yet");
        let got = names(&["util-linux", "openrc"]);
        assert!(got.contains(&"util-linux-openrc".into()), "{got:?}");
        assert!(!got.contains(&"util-linux-doc".into()), "no docs");
        // openrc already installed: it counts for install_if but is not fetched.
        let got: Vec<String> = resolve(&all(), &["util-linux"], &["openrc"])
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert!(got.contains(&"util-linux-openrc".into()), "{got:?}");
        assert!(!got.contains(&"openrc".into()), "{got:?}");
        // What the tools need is fetched even when the base system depends on it too (the
        // live system lacks some of it, as readline for podman).
        let got: Vec<String> = resolve(&all(), &["sgdisk"], &["sgdisk"])
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert!(
            got.contains(&"sgdisk".into()) && got.contains(&"musl".into()),
            "{got:?}"
        );
    }

    #[test]
    fn a_missing_package_is_named() {
        let e = resolve(&all(), &["sgdisk", "nosuch"], &[]).unwrap_err();
        assert!(e.contains("nosuch"), "{e}");
    }
}
