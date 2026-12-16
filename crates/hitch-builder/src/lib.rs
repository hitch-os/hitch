//! Hitch's builder: turns a distro's official sources into a portable `os.img`.
//!
//! - [`casper`]: reading Ubuntu-style live ISOs (which squashfs layers to unpack).
//! - [`debian`]: the native Linux build for Debian Live ISOs (Debian, Kali Linux, LMDE).
//! - [`fedora`]: the native Linux build for Fedora Live ISOs (Workstation and Spins).
//! - [`togo`]: the files that make a system boot on any PC from a removable drive.
//! - [`ubuntu`]: the native Linux build for casper ISOs.
//! - [`host`]: commands and file access, faked in tests.
//! - [`vm`]: the builder VM (QEMU + Alpine), for Windows hosts and builds without root.

pub mod arch;
pub mod atomic;
pub mod bcd;
pub mod casper;
pub mod debian;
pub mod fedora;
pub mod host;
pub mod iso;
pub mod nixos;
pub mod opensuse;
pub mod rootless;
pub mod togo;
pub mod ubuntu;
pub mod vm;
pub mod windows;
