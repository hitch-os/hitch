//! Shared types and logic for Hitch.
//!
//! Everything platform-neutral lives here so the GUI, the privileged helper,
//! the builder and a future CLI all agree on the same data.

pub mod alpine;
pub mod catalog;
pub mod download;
pub mod drive;
pub mod fedora_loader;
pub mod firstboot;
pub mod gpt;
pub mod lang;
pub mod plan;
pub mod protocol;
pub mod releases;
pub mod tools;
pub mod tz;
pub mod wim;

pub use catalog::{Catalog, CatalogEntry, SecureBoot, SourceKind, Support};
pub use drive::{Bus, Drive, DriveId, Layout, PartitionTable};
pub use plan::{AccountsMode, InstallMode, InstallPlan, MIN_TARGET_BYTES, PlanError};
