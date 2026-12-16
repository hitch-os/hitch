//! The programs a build on a Linux host needs from the system, and how to install them.
//!
//! Linux builds run with the host's own tools (Windows builds bring theirs in the builder VM).
//! The `.deb`, `.rpm` and AUR packages depend on the common ones; an AppImage or the tarball
//! brings none, and Windows To Go, Fedora Atomic and NixOS need more. The app checks before a
//! build starts and shows the command that installs what is missing.

use crate::catalog::Family;

/// One program, and the package that has it on each kind of distro.
#[derive(Debug, PartialEq, Eq)]
pub struct Tool {
    /// The command looked for. Any of `alternatives` will do as well.
    pub command: &'static str,
    pub alternatives: &'static [&'static str],
    /// What it is for, in words.
    pub purpose: &'static str,
    pub apt: &'static str,
    pub dnf: &'static str,
    pub zypper: &'static str,
    pub pacman: &'static str,
}

const fn tool(
    command: &'static str,
    purpose: &'static str,
    [apt, dnf, zypper, pacman]: [&'static str; 4],
) -> Tool {
    Tool {
        command,
        alternatives: &[],
        purpose,
        apt,
        dnf,
        zypper,
        pacman,
    }
}

pub const SGDISK: Tool = tool(
    "sgdisk",
    "partitioning",
    ["gdisk", "gdisk", "gptfdisk", "gptfdisk"],
);
pub const MKFS_VFAT: Tool = tool(
    "mkfs.vfat",
    "the boot partition",
    ["dosfstools", "dosfstools", "dosfstools", "dosfstools"],
);
pub const MKFS_EXT4: Tool = tool(
    "mkfs.ext4",
    "the system partition",
    ["e2fsprogs", "e2fsprogs", "e2fsprogs", "e2fsprogs"],
);
pub const UNSQUASHFS: Tool = tool(
    "unsquashfs",
    "reading the ISO's system",
    [
        "squashfs-tools",
        "squashfs-tools",
        "squashfs",
        "squashfs-tools",
    ],
);
pub const FSCK_EROFS: Tool = tool(
    "fsck.erofs",
    "reading Fedora's system image",
    ["erofs-utils", "erofs-utils", "erofs-utils", "erofs-utils"],
);
pub const ZSTD: Tool = tool(
    "zstd",
    "unpacking Arch Linux",
    ["zstd", "zstd", "zstd", "zstd"],
);
pub const PODMAN: Tool = Tool {
    alternatives: &["docker"],
    ..tool(
        "podman",
        "fetching the system's container image",
        ["podman", "podman", "podman", "podman"],
    )
};
pub const WIMLIB: Tool = tool(
    "wimlib-imagex",
    "applying the Windows image",
    ["wimtools", "wimlib-utils", "wimtools", "wimlib"],
);
pub const MKFS_NTFS: Tool = tool(
    "mkfs.ntfs",
    "the Windows partition",
    ["ntfs-3g", "ntfsprogs", "ntfsprogs", "ntfs-3g"],
);
pub const NTFS_3G: Tool = tool(
    "ntfs-3g",
    "writing to the Windows partition",
    ["ntfs-3g", "ntfs-3g", "ntfs-3g", "ntfs-3g"],
);
pub const HIVEXREGEDIT: Tool = tool(
    "hivexregedit",
    "the Windows registry and boot store",
    ["libwin-hivex-perl", "perl-hivex", "perl-Win-Hivex", "hivex"],
);
pub const QEMU_IMG: Tool = tool(
    "qemu-img",
    "virtual disk formats",
    ["qemu-utils", "qemu-img", "qemu-tools", "qemu-img"],
);

/// Every tool above, for looking them all up at once.
pub const ALL: &[&Tool] = &[
    &SGDISK,
    &MKFS_VFAT,
    &MKFS_EXT4,
    &UNSQUASHFS,
    &FSCK_EROFS,
    &ZSTD,
    &PODMAN,
    &WIMLIB,
    &MKFS_NTFS,
    &NTFS_3G,
    &HIVEXREGEDIT,
    &QEMU_IMG,
];

/// What a native Linux build of `family` needs.
pub fn for_family(family: Family) -> Vec<&'static Tool> {
    use Family::*;
    match family {
        Casper | DebianLive | OpenSuse => vec![&SGDISK, &MKFS_VFAT, &MKFS_EXT4, &UNSQUASHFS],
        FedoraLive => vec![&SGDISK, &MKFS_VFAT, &MKFS_EXT4, &UNSQUASHFS, &FSCK_EROFS],
        Arch => vec![&SGDISK, &MKFS_VFAT, &MKFS_EXT4, &ZSTD],
        Atomic => vec![&SGDISK, &MKFS_EXT4, &PODMAN],
        NixOs => vec![&SGDISK, &MKFS_VFAT, &MKFS_EXT4, &PODMAN],
        Windows => vec![
            &SGDISK,
            &MKFS_VFAT,
            &WIMLIB,
            &MKFS_NTFS,
            &NTFS_3G,
            &HIVEXREGEDIT,
        ],
    }
}

/// The distro's package manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
    Zypper,
    Pacman,
}

impl PackageManager {
    /// From `/etc/os-release` (`ID` and `ID_LIKE`).
    pub fn from_os_release(text: &str) -> Option<Self> {
        let mut ids = Vec::new();
        for line in text.lines() {
            if let Some(v) = line
                .strip_prefix("ID=")
                .or_else(|| line.strip_prefix("ID_LIKE="))
            {
                ids.extend(
                    v.trim_matches('"')
                        .split_whitespace()
                        .map(str::to_ascii_lowercase),
                );
            }
        }
        ids.iter().find_map(|id| match id.as_str() {
            "debian" | "ubuntu" | "linuxmint" | "pop" | "kali" | "zorin" | "elementary" => {
                Some(Self::Apt)
            }
            "fedora" | "rhel" | "centos" | "rocky" | "almalinux" | "nobara" => Some(Self::Dnf),
            "suse" | "opensuse" | "opensuse-tumbleweed" | "opensuse-leap" | "sles" => {
                Some(Self::Zypper)
            }
            "arch" | "manjaro" | "endeavouros" | "cachyos" | "garuda" => Some(Self::Pacman),
            _ => None,
        })
    }

    fn package(self, t: &Tool) -> &'static str {
        match self {
            Self::Apt => t.apt,
            Self::Dnf => t.dnf,
            Self::Zypper => t.zypper,
            Self::Pacman => t.pacman,
        }
    }

    /// The command that installs `tools`.
    pub fn install_command(self, tools: &[&Tool]) -> String {
        let mut pkgs: Vec<&str> = tools.iter().map(|t| self.package(t)).collect();
        pkgs.dedup();
        let mut seen = Vec::new();
        pkgs.retain(|p| {
            let new = !seen.contains(p);
            seen.push(*p);
            new
        });
        let head = match self {
            Self::Apt => "sudo apt install",
            Self::Dnf => "sudo dnf install",
            Self::Zypper => "sudo zypper install",
            Self::Pacman => "sudo pacman -S --needed",
        };
        format!("{head} {}", pkgs.join(" "))
    }
}

/// Folders searched besides `PATH`: system tools live in `sbin`, which a user's `PATH` may
/// leave out (the build itself runs as root).
pub const SBIN: &[&str] = &["/usr/local/sbin", "/usr/sbin", "/sbin", "/usr/bin", "/bin"];

/// The tools in `needed` that `present` (a command name -> found) says are missing.
pub fn missing<'a>(needed: &[&'a Tool], present: impl Fn(&str) -> bool) -> Vec<&'a Tool> {
    needed
        .iter()
        .copied()
        .filter(|t| !present(t.command) && !t.alternatives.iter().any(|a| present(a)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_manager_comes_from_os_release() {
        let mint = "NAME=\"Linux Mint\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";
        assert_eq!(
            PackageManager::from_os_release(mint),
            Some(PackageManager::Apt)
        );
        let bazzite = "ID=bazzite\nID_LIKE=\"fedora\"\n";
        assert_eq!(
            PackageManager::from_os_release(bazzite),
            Some(PackageManager::Dnf)
        );
        let tw = "ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n";
        assert_eq!(
            PackageManager::from_os_release(tw),
            Some(PackageManager::Zypper)
        );
        assert_eq!(
            PackageManager::from_os_release("ID=cachyos\nID_LIKE=arch\n"),
            Some(PackageManager::Pacman)
        );
        assert_eq!(PackageManager::from_os_release("ID=gentoo\n"), None);
    }

    #[test]
    fn windows_to_go_on_ubuntu_names_the_missing_packages_once() {
        let have = ["sgdisk", "mkfs.vfat"];
        let miss = missing(&for_family(Family::Windows), |c| have.contains(&c));
        let names: Vec<&str> = miss.iter().map(|t| t.command).collect();
        assert_eq!(
            names,
            ["wimlib-imagex", "mkfs.ntfs", "ntfs-3g", "hivexregedit"]
        );
        assert_eq!(
            PackageManager::Apt.install_command(&miss),
            "sudo apt install wimtools ntfs-3g libwin-hivex-perl"
        );
        assert_eq!(
            PackageManager::Dnf.install_command(&miss),
            "sudo dnf install wimlib-utils ntfsprogs ntfs-3g perl-hivex"
        );
    }

    #[test]
    fn docker_does_for_podman() {
        let miss = missing(&for_family(Family::Atomic), |c| {
            ["sgdisk", "mkfs.ext4", "docker"].contains(&c)
        });
        assert!(miss.is_empty());
    }
}
