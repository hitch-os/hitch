//! Hitch's builder: turns a distro's official sources into a portable `os.img`.
//!
//! - [`casper`]: reading Ubuntu-style live ISOs (which squashfs layers to unpack).
//! - [`togo`]: the files that make a system boot on any PC from a removable drive.
//! - [`ubuntu`]: the native Linux build for casper ISOs.
//! - [`host`]: commands and file access, faked in tests.
//! - [`vm`]: the builder VM (QEMU + Alpine), for Windows hosts and builds without root.

pub mod casper;
pub mod host;
pub mod iso;
pub mod rootless;
pub mod togo;
pub mod ubuntu;
pub mod vm;
