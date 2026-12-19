//! The wizard's state and rules, without any UI: what may be picked, when "Next" is allowed,
//! and the plan plus per-drive firstboot.conf files it produces. The helper re-checks all of
//! it; these checks only keep the user from reaching a dead end.

use hitch_core::catalog::Family;
use hitch_core::firstboot::{self, Account, FirstbootConf};
use hitch_core::plan::{AccountRow, AccountsMode, InstallMode, InstallPlan};
use hitch_core::{Catalog, CatalogEntry, Drive, DriveId, MIN_TARGET_BYTES};
use std::path::PathBuf;

const GB: u64 = 1_000_000_000;
/// "Keep it": the system's size unless the user drags it elsewhere (or all the free space,
/// when that is less but enough).
const KEEP_DEFAULT: u64 = 25 * GB;
/// Windows keeps at least this beyond what it holds (the helper's margin: 4 GiB or 15%).
const WINDOWS_MARGIN: u64 = 4 << 30;

/// The space "Keep it" can give the new system on a drive, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepRoom {
    /// The drive's largest free stretch.
    pub free: u64,
    /// Its largest partition that can be made smaller (0: none) and what that holds, when known.
    pub ntfs: u64,
    pub ntfs_used: Option<u64>,
    /// That partition holds Linux (ext4, btrfs), not Windows (NTFS): its file system's name.
    pub linux_fs: Option<&'static str>,
    /// The least the system needs, and the most it can get (an estimate when Windows would
    /// shrink: the helper finds the exact amount and refuses in words past it).
    pub min: u64,
    pub max: u64,
    /// The chosen size.
    pub size: u64,
}

impl KeepRoom {
    /// The partition's owner, as the drive bar and Review name it.
    pub fn part_name(&self) -> String {
        match self.linux_fs {
            Some(fs) => format!("Linux ({fs})"),
            None => "Windows".into(),
        }
    }

    /// What the partition before the free space gives up for the chosen size.
    pub fn taken_from_ntfs(&self) -> u64 {
        self.size.saturating_sub(self.free)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    System,
    Drives,
    Options,
    Review,
    Progress,
    Done,
}

impl Screen {
    /// The four steps shown in the header; Progress and Done have none.
    pub const STEPS: [(Screen, &'static str); 4] = [
        (Screen::System, "System"),
        (Screen::Drives, "Drives"),
        (Screen::Options, "Options"),
        (Screen::Review, "Review"),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Linux,
    Windows,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Download,
    Iso(Option<PathBuf>),
}

/// The release offered first: the newest LTS, else the newest (entries come newest first).
pub fn lead<'a>(
    mut entries: impl Iterator<Item = &'a CatalogEntry> + Clone,
) -> Option<&'a CatalogEntry> {
    entries
        .clone()
        .find(|e| e.release.as_ref().is_some_and(|r| r.lts))
        .or_else(|| entries.next())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accounts {
    AskOnFirstBoot,
    SameForAll,
    PerDrive,
}

impl Accounts {
    pub const ALL: [(Accounts, &'static str); 3] = [
        (Accounts::AskOnFirstBoot, "Ask on first start"),
        (Accounts::SameForAll, "Same for all drives"),
        (Accounts::PerDrive, "One per drive"),
    ];
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowInput {
    pub username: String,
    pub password: String,
    /// From an imported CSV; wins over the "Computer names" pattern for this drive.
    pub hostname: Option<String>,
}

/// Why a drive can't be picked, or `None` if it can.
pub fn drive_blocker(d: &Drive) -> Option<&'static str> {
    if d.is_system_disk {
        Some("Running this PC's system — can't be selected")
    } else if d.size_bytes < MIN_TARGET_BYTES {
        Some("Too small — needs at least 16 GB")
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Wizard {
    pub catalog: Catalog,
    pub screen: Screen,
    pub tab: Tab,
    pub search: String,
    pub picked: Option<String>,
    pub source: Source,
    pub drives: Vec<Drive>,
    /// In the order the user picked them; computer names follow this order.
    pub selected: Vec<DriveId>,
    pub mode: InstallMode,
    pub accounts: Accounts,
    pub username: String,
    pub password: String,
    pub force_change: bool,
    pub admin: bool,
    pub rows: Vec<RowInput>,
    /// "lab" becomes lab-1, lab-2, ... (just "lab" for one drive). Empty: the distro's default.
    pub hostname_base: String,
    pub backed_up: bool,
    /// Typed model name confirming an internal drive on the Review screen.
    pub internal_confirm: String,
    /// Linux: the build tools found on this PC (see `hitch_core::tools`); `None` skips the
    /// check (Windows builds bring theirs; the demo).
    pub tools_found: Option<std::collections::BTreeSet<String>>,
    /// This PC's package manager, for the install command.
    pub package_manager: Option<hitch_core::tools::PackageManager>,
    /// Free bytes in the work folder, once known.
    pub work_free: Option<u64>,
    /// Write straight to the target drive without a temporary image (when supported).
    pub direct_to_drive: bool,
    /// Keep what is on the drive: add the system in its free space, with a start menu
    /// (`hitch-helper add`), instead of erasing it.
    pub keep_existing: bool,
    /// "Keep it": the size the user dragged the new system to, in bytes (`None`: the default).
    pub keep_size: Option<u64>,
    /// Editions read from the selected Windows ISO's `install.wim` / `install.esd`.
    pub windows_editions: Vec<hitch_core::wim::WimEdition>,
    /// Selected 1-based Windows WIM/ESD edition index.
    pub windows_edition: Option<u32>,
    /// Show per-drive passwords in the clear (after generating them, to hand them out).
    pub show_passwords: bool,
    /// The system's language and keyboard.
    pub language: hitch_core::lang::Language,
    /// A keyboard apart from the language's own; `None` follows the language.
    pub keyboard: Option<hitch_core::lang::Keyboard>,
    /// The drives' time zone (this PC's by default).
    pub timezone: &'static str,
    /// "Copy a disk image": an existing image copied as it is to every drive, in place of a
    /// system from the catalog.
    pub image: Option<DiskImage>,
}

/// A disk image to copy (`.img`/`.raw`, `.vhdx`, `.vhd`, `.qcow2`, `.vmdk`, `.vdi`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskImage {
    pub path: PathBuf,
    /// `qemu-img`'s name for the format (`raw` needs no conversion).
    pub format: &'static str,
    /// The size of the disk it holds (for raw files, the file's length).
    pub size_bytes: u64,
}

impl DiskImage {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

/// How big a virtual disk looks to the system inside it. Dynamic formats only take the space
/// that is used.
pub const VIRTUAL_DISK_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// A password that is easy to read out and type: three groups of four, e.g. `kvb7-m2qa-x9rt`.
/// No look-alikes (0/o, 1/l/i).
pub fn generate_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).expect("the OS random source works");
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect();
    chars
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// Rows from a CSV: `username,password[,computer name]`, one per drive in order. A first
/// line naming the columns is skipped. Errors name the line.
pub fn parse_accounts_csv(text: &str) -> Result<Vec<RowInput>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split([',', ';', '\t']).map(str::trim).collect();
        if out.is_empty() && f[0].eq_ignore_ascii_case("username") {
            continue;
        }
        if f.len() < 2 || f[0].is_empty() || f[1].is_empty() {
            return Err(format!("line {}: expected username,password", i + 1));
        }
        if !firstboot::valid_username(f[0]) {
            return Err(format!("line {}: \"{}\" can't be a username", i + 1, f[0]));
        }
        let host = f.get(2).filter(|h| !h.is_empty()).map(|h| h.to_string());
        if let Some(h) = &host
            && !firstboot::valid_hostname(h)
        {
            return Err(format!("line {}: \"{h}\" can't be a computer name", i + 1));
        }
        out.push(RowInput {
            username: f[0].to_string(),
            password: f[1].to_string(),
            hostname: host,
        });
    }
    if out.is_empty() {
        return Err("the file has no accounts".into());
    }
    Ok(out)
}

impl Wizard {
    /// Use this ISO; if its name is one a catalog entry downloads, pick that entry (a Kubuntu
    /// ISO picks Kubuntu, whatever was picked before).
    pub fn use_iso(&mut self, path: std::path::PathBuf) {
        // The name after the last separator of either kind (a Windows path seen elsewhere too).
        let full = path.to_string_lossy().into_owned();
        let name = full
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_string();
        if let Some(e) = self
            .catalog
            .entries
            .iter()
            .find(|e| e.download.as_ref().is_some_and(|d| d.names(&name)))
        {
            self.picked = Some(e.id.clone());
        }
        self.source = Source::Iso(Some(path));
    }

    /// An ISO the user chose or dropped: a Windows install disc picks Windows To Go, others
    /// the system their file name belongs to (`use_iso`). The tab follows the system.
    pub fn take_iso(&mut self, path: std::path::PathBuf, windows: bool) {
        if windows {
            if let Some(id) = self
                .catalog
                .entries
                .iter()
                .find(|e| e.family == Family::Windows)
                .map(|e| e.id.clone())
            {
                self.picked = Some(id);
            }
            self.source = Source::Iso(Some(path));
        } else {
            self.use_iso(path);
        }
        if let Some(e) = self.picked_entry() {
            let tab = if e.family == Family::Windows {
                Tab::Windows
            } else {
                Tab::Linux
            };
            if tab != self.tab {
                self.tab = tab;
                self.search.clear();
            }
        }
    }

    pub fn new(catalog: Catalog) -> Self {
        // Templates offer their known releases until the online lists have been read.
        let catalog = if catalog.entries.iter().any(|e| e.releases.is_some()) {
            catalog.expand(&Default::default())
        } else {
            catalog
        };
        Wizard {
            catalog,
            screen: Screen::System,
            tab: Tab::Linux,
            search: String::new(),
            picked: None,
            source: Source::Download,
            drives: Vec::new(),
            selected: Vec::new(),
            mode: InstallMode::Portable,
            accounts: Accounts::AskOnFirstBoot,
            username: String::new(),
            password: String::new(),
            force_change: true,
            admin: true,
            rows: Vec::new(),
            hostname_base: String::new(),
            backed_up: false,
            internal_confirm: String::new(),
            tools_found: None,
            package_manager: None,
            work_free: None,
            direct_to_drive: true,
            keep_existing: false,
            keep_size: None,
            windows_editions: Vec::new(),
            windows_edition: None,
            show_passwords: false,
            language: hitch_core::lang::LANGUAGES[0],
            timezone: "UTC",
            image: None,
            keyboard: None,
        }
    }

    /// The cards to show. A group (a distro and its flavours) is one card, standing for the
    /// picked member if one is picked, else for the group's first entry. A search lists every
    /// matching entry on its own.
    pub fn entries(&self) -> Vec<&CatalogEntry> {
        let q = self.search.trim().to_lowercase();
        let picked = self.picked_entry();
        let mut seen = Vec::new();
        self.catalog
            .entries
            .iter()
            .filter(|e| (e.family == Family::Windows) == (self.tab == Tab::Windows))
            .filter(|e| q.is_empty() || e.name.to_lowercase().contains(&q))
            .filter_map(|e| {
                let Some(g) = e.group.as_deref().filter(|_| q.is_empty()) else {
                    return Some(e);
                };
                if seen.contains(&g) {
                    return None;
                }
                seen.push(g);
                Some(
                    picked
                        .filter(|p| p.group.as_deref() == Some(g))
                        .or_else(|| {
                            lead(
                                self.catalog
                                    .entries
                                    .iter()
                                    .filter(|x| x.group.as_deref() == Some(g)),
                            )
                        })
                        .unwrap_or(e),
                )
            })
            .collect()
    }

    /// Swap in a catalog with other releases (they were looked up online). A picked release
    /// that is gone gives way to its edition's default release.
    pub fn set_catalog(&mut self, catalog: Catalog) {
        let edition = self.picked_entry().map(|e| e.edition_id().to_string());
        self.catalog = catalog;
        if self.picked_entry().is_none()
            && let Some(ed) = edition
        {
            self.picked = lead(self.catalog.entries.iter().filter(|e| e.edition_id() == ed))
                .map(|e| e.id.clone());
        }
    }

    /// One entry per edition in `e`'s group (Ubuntu, Kubuntu, …): the release of that edition
    /// to switch to, the same version as `e` where it has one.
    pub fn editions_in_group<'a>(&'a self, e: &'a CatalogEntry) -> Vec<&'a CatalogEntry> {
        let version = e.release.as_ref().map(|r| r.version.as_str());
        let mut out: Vec<&CatalogEntry> = Vec::new();
        for x in self.group_of(e) {
            if out.iter().any(|o| o.edition_id() == x.edition_id()) {
                continue;
            }
            let releases = self.releases_of(x);
            let same = releases
                .iter()
                .find(|r| r.release.as_ref().map(|v| v.version.as_str()) == version)
                .copied();
            if let Some(pick) = same.or_else(|| lead(releases.into_iter())) {
                out.push(pick);
            }
        }
        out
    }

    /// Every release of `e`'s edition, newest first (just `e` when it has no releases).
    pub fn releases_of<'a>(&'a self, e: &'a CatalogEntry) -> Vec<&'a CatalogEntry> {
        if e.release.is_none() {
            return vec![e];
        }
        self.catalog
            .entries
            .iter()
            .filter(|x| x.edition_id() == e.edition_id())
            .collect()
    }

    /// Every entry in `e`'s group, in catalog order (just `e` when it has none).
    pub fn group_of<'a>(&'a self, e: &'a CatalogEntry) -> Vec<&'a CatalogEntry> {
        match e.group.as_deref() {
            Some(g) => self
                .catalog
                .entries
                .iter()
                .filter(|x| x.group.as_deref() == Some(g))
                .collect(),
            None => vec![e],
        }
    }

    /// What goes on the drives, in words: the image's file name, else the system's name.
    pub fn subject(&self) -> String {
        match &self.image {
            Some(img) => img.name(),
            None => self
                .picked_entry()
                .map(|e| e.name.clone())
                .unwrap_or_default(),
        }
    }

    pub fn picked_entry(&self) -> Option<&CatalogEntry> {
        self.picked.as_deref().and_then(|id| self.catalog.get(id))
    }

    /// Whether "Ask on first start" uses the system's own setup screens (else Hitch asks on
    /// screen before the login screen: the system's setup cannot create the first account).
    pub fn system_asks_for_account(&self) -> bool {
        self.picked_entry().is_none_or(|e| e.setup_creates_account)
    }

    /// The keyboard the drives get: the one picked, else the language's.
    pub fn keyboard(&self) -> hitch_core::lang::Keyboard {
        self.keyboard
            .or_else(|| hitch_core::lang::keyboard(self.language.keyboard))
            .unwrap_or(hitch_core::lang::KEYBOARDS[0])
    }

    /// A new language brings its own keyboard (pick another after it if needed).
    pub fn set_language(&mut self, l: hitch_core::lang::Language) {
        self.language = l;
        self.keyboard = None;
    }

    pub fn set_accounts(&mut self, a: Accounts) {
        self.accounts = a;
    }

    pub fn pick(&mut self, id: &str) {
        if self.catalog.get(id).is_some() {
            self.keep_size = None;
            self.picked = Some(id.to_string());
            self.image = None;
            // Windows To Go, and systems without a download source, need the user's ISO.
            if !self.can_download() && self.source == Source::Download {
                self.source = Source::Iso(None);
            }
        }
    }

    pub fn can_download(&self) -> bool {
        self.picked_entry().is_none_or(|e| {
            e.family != Family::Windows
                && (e.download.is_some()
                    || matches!(
                        e.source,
                        hitch_core::catalog::SourceKind::BootcImage
                            | hitch_core::catalog::SourceKind::Declarative
                    ))
        })
    }

    /// Replace the drive list (drives come and go); drop selections that are gone. Virtual
    /// disk files the user added stay: the helper never lists them.
    pub fn set_drives(&mut self, mut drives: Vec<Drive>) {
        drives.extend(self.drives.iter().filter(|d| d.is_virtual()).cloned());
        self.selected.retain(|id| {
            drives
                .iter()
                .any(|d| &d.id == id && drive_blocker(d).is_none())
        });
        self.drives = drives;
        self.sync_rows();
    }

    pub fn is_selected(&self, id: &DriveId) -> bool {
        self.selected.contains(id)
    }

    pub fn toggle(&mut self, id: &DriveId) {
        self.keep_size = None;
        if let Some(i) = self.selected.iter().position(|s| s == id) {
            self.selected.remove(i);
        } else if self
            .drives
            .iter()
            .any(|d| &d.id == id && drive_blocker(d).is_none())
        {
            self.selected.push(id.clone());
        }
        self.backed_up = false; // the set of drives to erase changed
        self.internal_confirm.clear();
        self.sync_rows();
    }

    pub fn usb_drives(&self) -> Vec<&Drive> {
        self.drives
            .iter()
            .filter(|d| !d.is_internal() && !d.is_virtual())
            .collect()
    }

    pub fn virtual_disks(&self) -> Vec<&Drive> {
        self.drives.iter().filter(|d| d.is_virtual()).collect()
    }

    /// Add a virtual disk file as a target and pick it. The file's extension says its format
    /// (an unknown one becomes `.vhdx`); the system sees a disk of `VIRTUAL_DISK_BYTES`.
    pub fn add_virtual_disk(&mut self, path: &str) {
        let path = if hitch_core::drive::virtual_format(path).is_some() {
            path.to_string()
        } else {
            format!("{path}.vhdx")
        };
        let d = Drive::virtual_disk(&path, VIRTUAL_DISK_BYTES);
        if !self.drives.iter().any(|x| x.id == d.id) {
            self.drives.push(d.clone());
        }
        if !self.selected.contains(&d.id) {
            self.selected.push(d.id);
        }
        self.sync_rows();
    }

    /// Whether any picked target is a virtual disk file.
    pub fn any_virtual(&self) -> bool {
        self.drives
            .iter()
            .any(|d| d.is_virtual() && self.selected.contains(&d.id))
    }

    pub fn internal_drives(&self) -> Vec<&Drive> {
        self.drives.iter().filter(|d| d.is_internal()).collect()
    }

    pub fn select_all_usb(&mut self) {
        let ids: Vec<DriveId> = self
            .usb_drives()
            .into_iter()
            .filter(|d| drive_blocker(d).is_none())
            .map(|d| d.id.clone())
            .collect();
        for id in ids {
            if !self.selected.contains(&id) {
                self.selected.push(id);
            }
        }
        self.backed_up = false;
        self.internal_confirm.clear();
        self.sync_rows();
    }

    pub fn selected_drives(&self) -> Vec<&Drive> {
        self.selected
            .iter()
            .filter_map(|id| self.drives.iter().find(|d| &d.id == id))
            .collect()
    }

    fn sync_rows(&mut self) {
        self.rows
            .resize_with(self.selected.len(), RowInput::default);
    }

    /// Fill empty per-drive passwords with generated ones, and show them.
    pub fn generate_passwords(&mut self) {
        for r in &mut self.rows {
            if r.password.is_empty() {
                r.password = generate_password();
            }
        }
        self.show_passwords = true;
    }

    /// Put imported rows on the selected drives, in order. More rows than drives is an error.
    pub fn import_accounts(&mut self, rows: Vec<RowInput>) -> Result<(), String> {
        if rows.len() > self.selected.len() {
            return Err(format!(
                "The file has {} accounts for {} drives. Pick more drives or shorten the file.",
                rows.len(),
                self.selected.len()
            ));
        }
        for (slot, row) in self.rows.iter_mut().zip(rows) {
            *slot = row;
        }
        Ok(())
    }

    /// `username,password,computer name` for every drive, to hand out or keep.
    pub fn accounts_csv(&self) -> String {
        let mut out = String::from("username,password,computer name\n");
        for (i, r) in self.rows.iter().enumerate() {
            out.push_str(&format!(
                "{},{},{}\n",
                r.username,
                r.password,
                self.hostname_for(i + 1).unwrap_or_default()
            ));
        }
        out
    }

    /// Computer name for the n-th selected drive (1-based).
    pub fn hostname_for(&self, n: usize) -> Option<String> {
        if self.accounts == Accounts::PerDrive
            && let Some(h) = self
                .rows
                .get(n.wrapping_sub(1))
                .and_then(|r| r.hostname.clone())
        {
            return Some(h);
        }
        let base = self.hostname_base.trim();
        if base.is_empty() {
            None
        } else if self.selected.len() == 1 {
            Some(base.to_string())
        } else {
            Some(format!("{base}-{n}"))
        }
    }

    /// Whether "Keep what's on the drive" makes sense to offer: one real drive that already
    /// holds partitions, and a system that is built (not an image copy, not Windows To Go).
    pub fn offer_keep_existing(&self) -> bool {
        let drives = self.selected_drives();
        let [d] = drives.as_slice() else {
            return false;
        };
        !d.is_virtual()
            && self.image.is_none()
            && self
                .picked_entry()
                .is_some_and(|e| e.family != Family::Windows)
            && d.layout
                .as_ref()
                .is_some_and(|l| l.table != hitch_core::PartitionTable::None)
    }

    /// Why the system can't be added next to what is on the drive, if it can't.
    pub fn keep_existing_blocker(&self) -> Option<String> {
        use hitch_core::drive::human_bytes;
        let e = self.picked_entry()?;
        // Boot-tested on one drive with others (2026-12-18): Ubuntu and its family, Fedora,
        // Debian. Their signed loaders are what the start menu starts.
        if !matches!(
            e.family,
            Family::Casper | Family::FedoraLive | Family::DebianLive
        ) || e.secure_boot != hitch_core::SecureBoot::Works
        {
            return Some(format!(
                "{} can't share a drive yet: so far Ubuntu (and its family), Fedora and Debian can.",
                e.name
            ));
        }
        let drives = self.selected_drives();
        let [d] = drives.as_slice() else {
            return Some("Keeping what's on a drive works with one drive at a time.".into());
        };
        let Some(layout) = &d.layout else {
            return Some(format!(
                "Hitch can't tell what's on {}; it can only be erased.",
                d.model.trim()
            ));
        };
        if layout.table == hitch_core::PartitionTable::Mbr {
            return Some(format!(
                "{} has an MBR partition table: Hitch adds systems only to GPT drives.",
                d.model.trim()
            ));
        }
        let room = Self::room_on(e, layout, self.keep_size);
        if room.max < room.min {
            return Some(format!(
                "{} has {} of unallocated space; {} needs about {}. Free some space on it first, or erase it.",
                d.model.trim(),
                human_bytes(layout.largest_free_bytes),
                e.name,
                human_bytes(room.min)
            ));
        }
        None
    }

    /// The space the system can get next to what is on the drive, and the chosen size.
    pub fn keep_room(&self) -> Option<KeepRoom> {
        if !self.keeps_existing() {
            return None;
        }
        let drives = self.selected_drives();
        let (Some(e), [d]) = (self.picked_entry(), drives.as_slice()) else {
            return None;
        };
        Some(Self::room_on(e, d.layout.as_ref()?, self.keep_size))
    }

    fn room_on(e: &CatalogEntry, l: &hitch_core::drive::Layout, chosen: Option<u64>) -> KeepRoom {
        let min = Self::keep_need(e);
        let free = l.largest_free_bytes;
        // What Windows can give: all but what it holds plus its margin. Unknown use (an
        // unmounted partition on Linux): half of it, for the helper to check.
        let give = match l.shrinkable_used_bytes {
            _ if l.shrinkable_bytes == 0 => 0,
            Some(used) => l
                .shrinkable_bytes
                .saturating_sub(used + WINDOWS_MARGIN.max(used * 15 / 100)),
            None => l.shrinkable_bytes / 2,
        };
        let max = (free + give) / GB * GB;
        let default = if free >= min {
            free.min(KEEP_DEFAULT).max(min)
        } else {
            KEEP_DEFAULT.max(min).min(max)
        };
        let size = chosen.unwrap_or(default).clamp(min, max.max(min));
        KeepRoom {
            free,
            ntfs: l.shrinkable_bytes,
            ntfs_used: l.shrinkable_used_bytes,
            linux_fs: match l.shrinkable_fs.as_deref() {
                Some("ext4") => Some("ext4"),
                Some("btrfs") => Some("btrfs"),
                _ => None,
            },
            min,
            max,
            size,
        }
    }

    /// Space a system needs next to what is on a drive: its size plus 2 GB.
    fn keep_need(e: &CatalogEntry) -> u64 {
        (u64::from(e.estimated_install_gb.unwrap_or(10)) + 2) * GB
    }

    /// True when keeping what is on the drive means making Windows' (NTFS) partition smaller:
    /// the chosen size is more than the free space. Said on Review; the helper gets `--make-room`.
    pub fn keep_shrinks(&self) -> bool {
        self.keep_room().is_some_and(|r| r.size > r.free)
    }

    /// True when the system is added next to what is on the drive.
    pub fn keeps_existing(&self) -> bool {
        self.keep_existing && self.offer_keep_existing()
    }

    /// What stops "Next" on the current screen, in words for the user.
    pub fn blocker(&self) -> Option<String> {
        match self.screen {
            Screen::System => {
                if self.image.is_some() {
                    return None;
                }
                if self.picked_entry().is_none() {
                    return Some("Pick a system first.".into());
                }
                if self.source == Source::Iso(None) {
                    return Some("Choose the ISO file to use.".into());
                }
                None
            }
            Screen::Drives => {
                if self.selected.is_empty() {
                    return Some("Pick at least one drive.".into());
                }
                if self.keeps_existing()
                    && let Some(why) = self.keep_existing_blocker()
                {
                    return Some(why);
                }
                let img = self.image.as_ref()?;
                if let Some(d) = self
                    .selected_drives()
                    .into_iter()
                    .find(|d| !d.is_virtual() && d.size_bytes < img.size_bytes)
                {
                    return Some(format!(
                        "{} is smaller than the image ({}).",
                        d.model.trim(),
                        hitch_core::drive::human_bytes(img.size_bytes)
                    ));
                }
                // The Options screen, which checks the work folder, is skipped for an image.
                match (self.work_needed(), self.work_free) {
                    (Some(need), Some(free)) if free < need => Some(format!(
                        "The work folder needs about {} free; it has {}.",
                        hitch_core::drive::human_bytes(need),
                        hitch_core::drive::human_bytes(free)
                    )),
                    _ => None,
                }
            }
            Screen::Options => self.options_blocker(),
            Screen::Review => {
                let missing = self.missing_tools();
                if !missing.is_empty() {
                    let names: Vec<String> = missing
                        .iter()
                        .map(|t| format!("{} ({})", t.command, t.purpose))
                        .collect();
                    Some(format!(
                        "This PC is missing tools the build needs: {}.",
                        names.join(", ")
                    ))
                } else if !self.backed_up {
                    Some("Confirm that you've backed up these drives.".into())
                } else if let Some(t) = self.internal_confirm_target()
                    && !self.internal_confirm.trim().eq_ignore_ascii_case(&t)
                {
                    Some(if self.keeps_existing() {
                        format!("Type \"{t}\" to confirm adding a system to this internal drive.")
                    } else {
                        format!("Type \"{t}\" to confirm erasing this internal drive.")
                    })
                } else {
                    None
                }
            }
            Screen::Progress | Screen::Done => None,
        }
    }

    /// Tools this build needs that this PC lacks.
    pub fn missing_tools(&self) -> Vec<&'static hitch_core::tools::Tool> {
        use hitch_core::tools;
        let Some(found) = &self.tools_found else {
            return Vec::new();
        };
        let mut needed = match (&self.image, self.picked_entry()) {
            (Some(_), _) => Vec::new(),
            (None, Some(e)) => tools::for_family(e.family),
            (None, None) => Vec::new(),
        };
        let converts = self.image.as_ref().is_some_and(|i| i.format != "raw")
            || self.selected_drives().iter().any(|d| {
                d.is_virtual()
                    && hitch_core::drive::virtual_format(
                        d.id.0.trim_start_matches(hitch_core::drive::VIRTUAL_PREFIX),
                    ) != Some("raw")
            });
        if converts {
            needed.push(&tools::QEMU_IMG);
        }
        tools::missing(&needed, |c| found.contains(c))
    }

    /// The command that installs what [`Self::missing_tools`] lists, when the distro is known.
    pub fn install_command(&self) -> Option<String> {
        let missing = self.missing_tools();
        (!missing.is_empty())
            .then(|| self.package_manager.map(|pm| pm.install_command(&missing)))
            .flatten()
    }

    /// Name the user must type on the Review screen when any selected drive is internal.
    pub fn internal_confirm_target(&self) -> Option<String> {
        self.selected_drives()
            .into_iter()
            // A virtual disk is a file: nothing on a drive is erased.
            .find(|d| d.bus != hitch_core::Bus::Usb && !d.is_virtual())
            .map(|d| {
                let m = d.model.trim();
                if m.is_empty() {
                    d.id.0.clone()
                } else {
                    m.to_string()
                }
            })
    }

    /// True when every Review confirmation (backup checkbox + typed internal drive name) is met.
    pub fn review_ready(&self) -> bool {
        self.backed_up
            && self.missing_tools().is_empty()
            && self
                .internal_confirm_target()
                .is_none_or(|t| self.internal_confirm.trim().eq_ignore_ascii_case(&t))
    }

    /// True when the current pick and drive count support writing directly to the target drive
    /// without building a temporary image first.
    /// Supported for single-drive Windows To Go on Windows, and for single-drive installs
    /// (Windows To Go and native Linux builders) on Linux.
    pub fn can_direct_to_drive(&self) -> bool {
        if self.selected.len() > 1
            || self.any_virtual()
            || self.image.is_some()
            || self.keep_existing
        {
            return false;
        }
        let Some(e) = self.picked_entry() else {
            return false;
        };
        if cfg!(windows) {
            e.family == Family::Windows
        } else {
            cfg!(target_os = "linux")
        }
    }

    /// True when the build will write straight to the target drive without a temporary image.
    pub fn direct_to_drive(&self) -> bool {
        self.can_direct_to_drive() && self.direct_to_drive
    }

    /// Space the work folder needs: the ISO when downloading, plus the built image.
    pub fn work_needed(&self) -> Option<u64> {
        const GB: u64 = 1_000_000_000;
        // A raw image is written as it is; others are made raw in the work folder first.
        if let Some(img) = &self.image {
            return (img.format != "raw").then_some(img.size_bytes);
        }
        let e = self.picked_entry()?;
        let iso = if self.source == Source::Download
            && !matches!(e.family, Family::Atomic | Family::NixOs)
        {
            7 * GB
        } else {
            0
        };
        if self.direct_to_drive() {
            return (iso > 0).then_some(iso);
        }
        let image = u64::from(e.estimated_install_gb?) * GB * 3 / 2 + 2 * GB;
        Some(image + iso)
    }

    fn options_blocker(&self) -> Option<String> {
        if let (Some(need), Some(free)) = (self.work_needed(), self.work_free)
            && free < need
        {
            return Some(format!(
                "The work folder needs about {} free; it has {}.",
                hitch_core::drive::human_bytes(need),
                hitch_core::drive::human_bytes(free)
            ));
        }
        if let Some(n) = self.hostname_for(self.selected.len().max(1))
            && !firstboot::valid_hostname(&n)
        {
            return Some("Computer names may use letters, digits and '-'.".into());
        }
        let user = |u: &str, p: &str| -> Option<String> {
            if !firstboot::valid_username(u) {
                Some(format!(
                    "\"{u}\" can't be a username: use lowercase letters, digits, '-' or '_'."
                ))
            } else if p.is_empty() {
                Some(format!("Set a password for {u}."))
            } else {
                None
            }
        };
        match self.accounts {
            Accounts::AskOnFirstBoot => None,
            Accounts::SameForAll => user(&self.username, &self.password),
            Accounts::PerDrive => self
                .rows
                .iter()
                .find_map(|r| user(&r.username, &r.password)),
        }
    }

    pub fn next(&mut self) {
        if self.blocker().is_some() {
            return;
        }
        self.screen = match self.screen {
            Screen::System => Screen::Drives,
            // An exact copy keeps the image's own accounts and settings: no options.
            Screen::Drives if self.image.is_some() => Screen::Review,
            Screen::Drives => Screen::Options,
            Screen::Options => Screen::Review,
            Screen::Review => Screen::Progress,
            s => s,
        };
    }

    pub fn back(&mut self) {
        self.screen = match self.screen {
            Screen::Drives => Screen::System,
            Screen::Options => Screen::Drives,
            Screen::Review if self.image.is_some() => Screen::Drives,
            Screen::Review => Screen::Options,
            s => s,
        };
    }

    /// The validated plan and one firstboot.conf per selected drive, in the same order.
    /// Passwords are hashed here and never kept in the plan.
    pub fn build_plan(&self) -> Result<(InstallPlan, Vec<FirstbootConf>), String> {
        let entry = self.picked_entry().ok_or("no system picked")?;
        let hash = |p: &str| firstboot::hash_password(p).map_err(|e| e.to_string());
        let n = self.selected.len();
        let mut confs = Vec::with_capacity(n);
        let mut rows = Vec::new();
        let hitch_asks = self.accounts == Accounts::AskOnFirstBoot && !entry.setup_creates_account;
        let same_hash = match self.accounts {
            Accounts::SameForAll => Some(hash(&self.password)?),
            _ => None,
        };
        for i in 0..n {
            let hostname = self.hostname_for(i + 1);
            let account = match self.accounts {
                Accounts::AskOnFirstBoot => None,
                Accounts::SameForAll => Some((self.username.clone(), same_hash.clone().unwrap())),
                Accounts::PerDrive => {
                    let r = &self.rows[i];
                    let h = hash(&r.password)?;
                    rows.push(AccountRow {
                        username: r.username.clone(),
                        password_hash: h.clone(),
                        hostname: hostname.clone(),
                    });
                    Some((r.username.clone(), h))
                }
            };
            // Next to what is on the drive the firmware starts the start menu (the helper adds
            // that entry), not this system directly.
            let boot_label = (self.mode == InstallMode::ThisPc && !self.keeps_existing())
                .then(|| firstboot::sanitize_boot_label(&format!("{} (Hitch)", entry.name)))
                .flatten();
            let conf = FirstbootConf {
                ask_account: hitch_asks,
                timezone: Some(self.timezone.to_string()),
                hostname,
                account: account.map(|(username, password_hash)| Account {
                    username,
                    full_name: None,
                    password_hash,
                    admin: self.admin,
                    force_password_change: self.force_change,
                }),
                boot_label,
            };
            conf.render().map_err(|e| e.to_string())?; // refuse anything the drive would reject
            confs.push(conf);
        }
        let accounts = match self.accounts {
            Accounts::AskOnFirstBoot => AccountsMode::AskOnFirstBoot,
            Accounts::SameForAll => AccountsMode::SameForAll {
                username: self.username.clone(),
                password_hash: same_hash.unwrap(),
                force_change: self.force_change,
            },
            Accounts::PerDrive => AccountsMode::PerDrive { rows },
        };
        let plan = InstallPlan {
            catalog_id: entry.id.clone(),
            iso_path: match &self.source {
                Source::Iso(p) => p.as_ref().map(|p| p.display().to_string()),
                Source::Download => None,
            },
            targets: self.selected.clone(),
            mode: self.mode,
            accounts,
            hostname_pattern: (!self.hostname_base.trim().is_empty()).then(|| {
                if n == 1 {
                    self.hostname_base.trim().to_string()
                } else {
                    format!("{}-{{n}}", self.hostname_base.trim())
                }
            }),
        };
        // Downloads are not wired up yet, so only the ISO requirement is waived for them.
        match plan.validate(&self.catalog, &self.drives) {
            Ok(()) => {}
            Err(hitch_core::plan::PlanError::IsoRequired) if self.source == Source::Download => {}
            Err(e) => return Err(e.to_string()),
        }
        Ok((plan, confs))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hitch_core::Bus;

    pub fn catalog() -> Catalog {
        Catalog::from_toml(include_str!("../../../catalog/catalog.toml")).unwrap()
    }

    pub fn drive(id: &str, gb: u64, bus: Bus, system: bool) -> Drive {
        Drive {
            id: DriveId(id.into()),
            model: format!("Drive {id}"),
            size_bytes: gb * 1_000_000_000,
            bus,
            removable: bus == Bus::Usb,
            is_system_disk: system,
            mountpoints: vec![],
            warnings: vec![],
            layout: None,
        }
    }

    fn with_layout(mut d: Drive, table: hitch_core::PartitionTable, free_gb: u64) -> Drive {
        d.layout = Some(hitch_core::Layout {
            table,
            largest_free_bytes: free_gb * 1_000_000_000,
            shrinkable_bytes: 0,
            shrinkable_used_bytes: None,
            shrinkable_fs: None,
        });
        d
    }

    #[test]
    fn keeping_what_is_on_a_drive() {
        use hitch_core::PartitionTable::{Gpt, Mbr};
        let blank = hitch_core::PartitionTable::None;
        let mut w = Wizard::new(catalog());
        w.set_drives(vec![
            with_layout(drive("/dev/sdb", 256, Bus::Usb, false), Gpt, 100),
            with_layout(drive("/dev/sdc", 64, Bus::Usb, false), Gpt, 5),
            with_layout(drive("/dev/sdd", 64, Bus::Usb, false), Mbr, 40),
            with_layout(drive("/dev/sde", 64, Bus::Usb, false), blank, 64),
        ]);
        w.pick("ubuntu-desktop@24.04");
        w.screen = Screen::Drives;
        w.toggle(&DriveId("/dev/sdb".into()));
        assert!(w.offer_keep_existing());
        assert!(!w.keeps_existing(), "erasing stays the default");
        w.keep_existing = true;
        assert!(w.keeps_existing());
        assert_eq!(w.blocker(), None);
        assert!(
            !w.direct_to_drive(),
            "the system is built first, then added"
        );

        assert!(!w.keep_shrinks(), "100 GB free: nothing to shrink");
        // The size: 25 GB unless dragged, never past the free space without NTFS to shrink.
        let r = w.keep_room().unwrap();
        assert_eq!((r.size, r.max), (25 * GB, 100 * GB));
        w.keep_size = Some(500 * GB);
        assert_eq!(w.keep_room().unwrap().size, 100 * GB);
        w.keep_size = Some(GB);
        assert_eq!(w.keep_room().unwrap().size, r.min);

        // Too little free space, an MBR drive: said in words.
        w.toggle(&DriveId("/dev/sdb".into()));
        w.toggle(&DriveId("/dev/sdc".into()));
        assert!(w.blocker().unwrap().contains("unallocated"));
        w.toggle(&DriveId("/dev/sdc".into()));
        w.toggle(&DriveId("/dev/sdd".into()));
        assert!(w.blocker().unwrap().contains("MBR"));
        // A blank drive: nothing to keep, so not offered (and not in effect).
        w.toggle(&DriveId("/dev/sdd".into()));
        w.toggle(&DriveId("/dev/sde".into()));
        assert!(!w.offer_keep_existing());
        assert!(!w.keeps_existing());
        // Two drives: one at a time.
        w.toggle(&DriveId("/dev/sdb".into()));
        assert!(!w.offer_keep_existing());

        // Little free space but a large NTFS partition: offered, and said to shrink it.
        let mut w3 = Wizard::new(catalog());
        let mut d = with_layout(drive("/dev/sdb", 256, Bus::Usb, false), Gpt, 0);
        d.layout.as_mut().unwrap().shrinkable_bytes = 200_000_000_000;
        let mut small = with_layout(drive("/dev/sdc", 64, Bus::Usb, false), Gpt, 0);
        small.layout.as_mut().unwrap().shrinkable_bytes = 20_000_000_000;
        w3.set_drives(vec![d, small]);
        w3.pick("ubuntu-desktop@24.04");
        w3.screen = Screen::Drives;
        w3.toggle(&DriveId("/dev/sdb".into()));
        w3.keep_existing = true;
        assert_eq!(w3.blocker(), None);
        assert!(w3.keep_shrinks());
        // Windows' use unknown: up to half of it, for the helper to check.
        assert_eq!(w3.keep_room().unwrap().max, 100 * GB);
        // Known: all but what it holds plus 4 GiB (or 15%).
        let mut w4 = w3.clone();
        let d = w4.drives.iter_mut().find(|d| d.id.0 == "/dev/sdb").unwrap();
        d.layout.as_mut().unwrap().shrinkable_used_bytes = Some(60 * GB);
        let r = w4.keep_room().unwrap();
        assert_eq!(r.max, 131 * GB, "200 - 60 - 9");
        assert_eq!(r.taken_from_ntfs(), 25 * GB);
        // An NTFS partition too small to give the room: refused in words.
        w3.toggle(&DriveId("/dev/sdb".into()));
        w3.toggle(&DriveId("/dev/sdc".into()));
        assert!(w3.blocker().unwrap().contains("Free some space"));

        // A system not boot-tested next to others yet.
        let mut w2 = Wizard::new(catalog());
        w2.set_drives(vec![with_layout(
            drive("/dev/sdb", 256, Bus::Usb, false),
            Gpt,
            100,
        )]);
        w2.pick("windows-to-go");
        w2.toggle(&DriveId("/dev/sdb".into()));
        assert!(!w2.offer_keep_existing());
        w2.pick("arch-linux");
        assert_eq!(w2.picked_entry().unwrap().id, "arch-linux");
        w2.keep_existing = true;
        w2.screen = Screen::Drives;
        assert!(w2.blocker().unwrap().contains("can't share a drive yet"));
    }

    fn wizard() -> Wizard {
        let mut w = Wizard::new(catalog());
        w.set_drives(vec![
            drive("/dev/sdb", 64, Bus::Usb, false),
            drive("/dev/sdc", 128, Bus::Usb, false),
            drive("/dev/sdd", 8, Bus::Usb, false),
            drive("/dev/nvme0n1", 1000, Bus::Nvme, true),
        ]);
        w
    }

    /// Windows To Go on CachyOS without wimlib and ntfs-3g (as one tester had it): the Review
    /// screen says what is missing and how to install it, and lets the build go once found.
    #[test]
    fn missing_build_tools_block_the_build_and_say_how_to_get_them() {
        use hitch_core::tools::PackageManager;
        let mut w = wizard();
        w.pick("windows-to-go");
        assert!(w.picked_entry().is_some(), "the catalog has Windows To Go");
        w.toggle(&DriveId("/dev/sdc".into()));
        w.backed_up = true;
        w.screen = Screen::Review;
        w.tools_found = Some(["sgdisk", "mkfs.vfat"].map(String::from).into());
        w.package_manager = PackageManager::from_os_release("ID=cachyos\nID_LIKE=arch\n");
        let b = w.blocker().unwrap();
        assert!(b.contains("wimlib-imagex") && b.contains("ntfs-3g"), "{b}");
        assert!(!w.review_ready(), "Erase and install stays off");
        assert_eq!(
            w.install_command().as_deref(),
            Some("sudo pacman -S --needed wimlib ntfs-3g hivex")
        );
        w.tools_found = Some(
            [
                "sgdisk",
                "mkfs.vfat",
                "wimlib-imagex",
                "mkfs.ntfs",
                "ntfs-3g",
                "hivexregedit",
            ]
            .map(String::from)
            .into(),
        );
        assert_eq!(w.blocker(), None);
        assert!(w.review_ready());
        // No check where the builds bring their own tools.
        w.tools_found = None;
        assert!(w.missing_tools().is_empty());
    }

    #[test]
    fn a_virtual_disk_needs_no_typed_confirmation() {
        let mut w = wizard();
        w.pick("ubuntu-desktop@24.04");
        w.add_virtual_disk("H:/hitch/hitch.vhdx");
        assert!(w.selected_drives().iter().any(|d| d.is_virtual()));
        assert_eq!(w.internal_confirm_target(), None);
    }

    #[test]
    fn a_disk_image_is_copied_as_it_is_without_options() {
        let mut w = wizard();
        w.pick("ubuntu-desktop@24.04");
        w.image = Some(DiskImage {
            path: "/vm/lab.qcow2".into(),
            format: "qcow2",
            size_bytes: 100 * 1_000_000_000,
        });
        assert_eq!(w.subject(), "lab.qcow2");
        assert_eq!(w.blocker(), None, "an image needs no system");
        w.next();
        assert_eq!(w.screen, Screen::Drives);
        // The 64 GB drive is smaller than the 100 GB image; the 128 GB one is not.
        w.toggle(&DriveId("/dev/sdb".into()));
        assert!(w.blocker().unwrap().contains("smaller than the image"));
        w.toggle(&DriveId("/dev/sdb".into()));
        w.toggle(&DriveId("/dev/sdc".into()));
        assert_eq!(w.blocker(), None);
        assert!(!w.can_direct_to_drive());
        // A qcow2 is made raw in the work folder first.
        assert_eq!(w.work_needed(), Some(100 * 1_000_000_000));
        w.work_free = Some(10 * 1_000_000_000);
        assert!(w.blocker().unwrap().contains("work folder"));
        w.work_free = None;
        // No Options screen: accounts and settings are the image's own.
        w.next();
        assert_eq!(w.screen, Screen::Review);
        w.back();
        assert_eq!(w.screen, Screen::Drives);
        // Picking a system again leaves the image.
        w.pick("ubuntu-desktop@24.04");
        assert!(w.image.is_none());
    }

    #[test]
    fn a_virtual_disk_is_picked_kept_and_written_through_an_image() {
        let mut w = wizard();
        w.pick("ubuntu-desktop@24.04");
        w.add_virtual_disk("/home/me/VMs/lab");
        let id = DriveId("vdisk:/home/me/VMs/lab.vhdx".into());
        assert!(
            w.is_selected(&id),
            "an unknown extension becomes .vhdx and is picked"
        );
        assert!(w.any_virtual());
        assert!(!w.can_direct_to_drive(), "a file needs the built image");
        // Drives coming and going don't drop it; it's not a USB drive.
        w.set_drives(vec![drive("/dev/sdb", 64, Bus::Usb, false)]);
        assert!(w.is_selected(&id));
        assert_eq!(w.virtual_disks().len(), 1);
        assert!(w.usb_drives().iter().all(|d| !d.is_virtual()));
        w.select_all_usb();
        assert_eq!(w.selected.len(), 2);
        // Adding the same file again changes nothing.
        w.add_virtual_disk("/home/me/VMs/lab.vhdx");
        assert_eq!(w.virtual_disks().len(), 1);
        assert_eq!(w.selected.len(), 2);
    }

    #[test]
    fn an_iso_picks_the_entry_that_names_it() {
        let mut w = wizard();
        w.picked = Some("ubuntu-desktop@26.04".into());
        w.use_iso("H:\\kubuntu-26.04.1-desktop-amd64.iso".into());
        assert_eq!(w.picked.as_deref(), Some("kubuntu-desktop@26.04"));
        w.use_iso("/isos/ubuntu-26.04.1-desktop-amd64.iso".into());
        assert_eq!(w.picked.as_deref(), Some("ubuntu-desktop@26.04"));
        w.use_iso("/isos/ubuntu-mate-24.04.5-desktop-amd64.iso".into());
        assert_eq!(w.picked.as_deref(), Some("ubuntu-mate-desktop@24.04"));
        w.use_iso("/isos/linuxmint-22.3-cinnamon-64bit.iso".into());
        assert_eq!(w.picked.as_deref(), Some("linuxmint-cinnamon@22.3"));
        // Unknown names leave the choice alone.
        w.use_iso("/isos/my-own-respin.iso".into());
        assert_eq!(w.picked.as_deref(), Some("linuxmint-cinnamon@22.3"));
        assert!(matches!(w.source, Source::Iso(Some(_))));
    }

    #[test]
    fn the_keyboard_follows_the_language_until_another_is_picked() {
        use hitch_core::lang::{LANGUAGES, keyboard};
        let mut w = wizard();
        let de = *LANGUAGES.iter().find(|l| l.locale == "de_DE").unwrap();
        w.set_language(de);
        assert_eq!(w.keyboard().layouts, "de");
        w.keyboard = keyboard("ch");
        assert_eq!(w.keyboard().layouts, "ch");
        // A new language brings its own keyboard again.
        w.set_language(LANGUAGES[0]);
        assert_eq!(w.keyboard().layouts, "us");
    }

    #[test]
    fn hitch_asks_for_the_account_where_the_system_cannot() {
        let mut w = wizard();
        assert_eq!(w.accounts, Accounts::AskOnFirstBoot);
        w.pick("popos@26.04");
        assert!(!w.system_asks_for_account());
        assert_eq!(w.accounts, Accounts::AskOnFirstBoot, "the choice stays");
        w.select_all_usb();
        let (_, confs) = w.build_plan().unwrap();
        assert!(confs[0].ask_account && confs[0].account.is_none());
        assert!(confs[0].render().unwrap().contains("account=ask"));
        // Every drive gets the time zone (UTC unless changed).
        assert_eq!(confs[0].timezone.as_deref(), Some("UTC"));
        w.timezone = hitch_core::tz::find("Asia/Dhaka").unwrap();
        let (_, confs) = w.build_plan().unwrap();
        assert!(confs[0].render().unwrap().contains("timezone=Asia/Dhaka\n"));
        // Ubuntu's own setup makes the account: nothing for Hitch to ask.
        w.pick("ubuntu-desktop@26.04");
        assert!(w.system_asks_for_account());
        let (_, confs) = w.build_plan().unwrap();
        assert!(!confs[0].ask_account);
    }

    #[test]
    fn ubuntu_and_its_flavours_are_one_card() {
        let mut w = wizard();
        let ids = |w: &Wizard| w.entries().iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        let cards = ids(&w);
        // Without a pick the card stands for the newest LTS.
        assert!(cards.contains(&"ubuntu-desktop@26.04".to_string()));
        assert!(!cards.iter().any(|id| id.starts_with("kubuntu")));
        let ubuntu = w.catalog.get("ubuntu-desktop@26.04").unwrap();
        let editions = w.editions_in_group(ubuntu);
        assert_eq!(editions.len(), 12);
        assert_eq!(editions[0].id, "ubuntu-desktop@26.04");
        // MATE has no 26.04: its newest release stands in.
        assert!(editions.iter().any(|e| e.id == "ubuntu-mate-desktop@24.04"));
        let releases: Vec<&str> = w
            .releases_of(ubuntu)
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(releases, ["ubuntu-desktop@26.04", "ubuntu-desktop@24.04"]);
        // The card stands for the picked flavour and release, in the same place.
        let at = cards.iter().position(|id| id == "ubuntu-desktop@26.04");
        w.pick("kubuntu-desktop@24.04");
        let now = ids(&w);
        assert_eq!(now.len(), cards.len());
        assert_eq!(now.iter().position(|id| id == "kubuntu-desktop@24.04"), at);
        // Switching flavour keeps the release where the flavour has it.
        let k = w.catalog.get("kubuntu-desktop@24.04").unwrap();
        assert!(
            w.editions_in_group(k)
                .iter()
                .any(|e| e.id == "xubuntu-desktop@24.04")
        );
        // A search finds flavours one by one.
        w.search = "kubuntu".into();
        assert_eq!(ids(&w), ["kubuntu-desktop@26.04", "kubuntu-desktop@24.04"]);
    }

    #[test]
    fn releases_read_online_replace_the_known_ones() {
        use hitch_core::releases::Release;
        let mut w = wizard();
        w.pick("ubuntu-desktop@24.04");
        let mut found = std::collections::HashMap::new();
        let rel = |v: &str, lts: bool| Release {
            version: v.into(),
            lts,
            released: None,
        };
        found.insert(
            "ubuntu-desktop".to_string(),
            vec![rel("27.10", false), rel("26.04", true)],
        );
        w.set_catalog(catalog().expand(&found));
        assert!(
            w.catalog
                .get("ubuntu-desktop@27.10")
                .is_some_and(|e| !e.tested)
        );
        // 24.04 is gone from the list: the pick moves to the edition's newest LTS.
        assert_eq!(w.picked.as_deref(), Some("ubuntu-desktop@26.04"));
        let e = w.picked_entry().unwrap();
        assert_eq!(e.download.as_ref().unwrap().prefix, "ubuntu-26.04");
        assert_eq!(e.name, "Ubuntu 26.04 LTS");
    }

    #[test]
    fn walks_the_steps_only_when_each_is_complete() {
        let mut w = wizard();
        w.next();
        assert_eq!(w.screen, Screen::System, "nothing picked yet");
        w.pick("ubuntu-desktop@26.04");
        w.next();
        assert_eq!(w.screen, Screen::Drives);
        w.next();
        assert_eq!(w.screen, Screen::Drives, "no drive yet");
        w.toggle(&DriveId("/dev/sdb".into()));
        w.next();
        w.next();
        assert_eq!(w.screen, Screen::Review);
        w.next();
        assert_eq!(w.screen, Screen::Review, "backup not confirmed");
        w.backed_up = true;
        w.next();
        assert_eq!(w.screen, Screen::Progress);
    }

    #[test]
    fn system_and_small_drives_can_never_be_selected() {
        let mut w = wizard();
        w.toggle(&DriveId("/dev/nvme0n1".into()));
        w.toggle(&DriveId("/dev/sdd".into()));
        w.toggle(&DriveId("/dev/sdz".into()));
        assert!(w.selected.is_empty());
        w.select_all_usb();
        assert_eq!(
            w.selected,
            vec![DriveId("/dev/sdb".into()), DriveId("/dev/sdc".into())]
        );
    }

    #[test]
    fn unplugged_drives_drop_out_of_the_selection() {
        let mut w = wizard();
        w.select_all_usb();
        w.backed_up = true;
        w.set_drives(vec![drive("/dev/sdc", 128, Bus::Usb, false)]);
        assert_eq!(w.selected, vec![DriveId("/dev/sdc".into())]);
        assert_eq!(w.rows.len(), 1);
    }

    #[test]
    fn changing_drives_asks_for_the_backup_again() {
        let mut w = wizard();
        w.toggle(&DriveId("/dev/sdb".into()));
        w.backed_up = true;
        w.toggle(&DriveId("/dev/sdc".into()));
        assert!(!w.backed_up);
    }

    #[test]
    fn computer_names_follow_the_pick_order() {
        let mut w = wizard();
        w.hostname_base = "lab".into();
        w.toggle(&DriveId("/dev/sdb".into()));
        assert_eq!(w.hostname_for(1).as_deref(), Some("lab"));
        w.toggle(&DriveId("/dev/sdc".into()));
        assert_eq!(w.hostname_for(2).as_deref(), Some("lab-2"));
        w.hostname_base = "bad name".into();
        w.screen = Screen::Options;
        assert!(w.blocker().is_some());
    }

    #[test]
    fn accounts_are_checked_before_review() {
        let mut w = wizard();
        w.select_all_usb();
        w.screen = Screen::Options;
        w.accounts = Accounts::SameForAll;
        w.username = "Student".into();
        assert!(w.blocker().unwrap().contains("can't be a username"));
        w.username = "student".into();
        assert!(w.blocker().unwrap().contains("password"));
        w.password = "pw".into();
        assert_eq!(w.blocker(), None);
        w.accounts = Accounts::PerDrive;
        assert!(w.blocker().is_some(), "rows are empty");
    }

    #[test]
    fn plan_hashes_passwords_and_gives_each_drive_its_config() {
        let mut w = wizard();
        w.pick("ubuntu-desktop@26.04");
        w.select_all_usb();
        w.hostname_base = "lab".into();
        w.accounts = Accounts::PerDrive;
        w.rows[0] = RowInput {
            username: "amina".into(),
            password: "one".into(),
            hostname: None,
        };
        w.rows[1] = RowInput {
            username: "rafi".into(),
            password: "two".into(),
            hostname: None,
        };
        let (plan, confs) = w.build_plan().unwrap();
        assert_eq!(plan.targets.len(), 2);
        assert_eq!(plan.hostname_pattern.as_deref(), Some("lab-{n}"));
        assert_eq!(confs[1].hostname.as_deref(), Some("lab-2"));
        let a = confs[0].account.as_ref().unwrap();
        assert_eq!(a.username, "amina");
        assert!(a.password_hash.starts_with("$6$"));
        let text = confs[0].render().unwrap();
        assert!(
            !text.contains("one\n"),
            "the plain password never reaches a drive"
        );
    }

    #[test]
    fn a_full_work_folder_blocks_options() {
        let mut w = wizard();
        w.pick("ubuntu-desktop@26.04");
        w.select_all_usb();
        w.screen = Screen::Options;
        let need = w.work_needed().unwrap();
        w.work_free = Some(need - 1);
        assert!(w.blocker().unwrap().contains("work folder"));
        w.work_free = Some(need);
        assert_eq!(w.blocker(), None);
        w.source = Source::Iso(Some("x.iso".into()));
        assert!(w.work_needed().unwrap() < need, "no download, less space");
    }

    #[test]
    fn generated_passwords_fill_only_empty_rows() {
        let mut w = wizard();
        w.select_all_usb();
        w.rows[0].password = "mine".into();
        w.generate_passwords();
        assert_eq!(w.rows[0].password, "mine");
        let p = &w.rows[1].password;
        assert_eq!(p.len(), 14);
        assert!(p.chars().all(|c| c == '-' || c.is_ascii_alphanumeric()));
        assert!(!p.contains(['0', 'o', '1', 'l', 'i']));
        assert_ne!(generate_password(), generate_password());
    }

    #[test]
    fn accounts_csv_round_trip() {
        let rows =
            parse_accounts_csv("\u{feff}username,password,computer\namina,one,lab-a\n\nrafi;two\n")
                .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].hostname.as_deref(), Some("lab-a"));
        assert_eq!(rows[1].username, "rafi");
        assert!(
            parse_accounts_csv("Amina,x\n")
                .unwrap_err()
                .contains("line 1")
        );
        assert!(parse_accounts_csv("amina\n").is_err());
        assert!(parse_accounts_csv("").is_err());

        let mut w = wizard();
        w.select_all_usb();
        w.import_accounts(rows.clone()).unwrap();
        assert_eq!(w.rows[1].password, "two");
        let mut three = rows.clone();
        three.push(rows[0].clone());
        assert!(w.import_accounts(three).is_err());
        w.hostname_base = "lab".into();
        w.accounts = Accounts::PerDrive;
        assert_eq!(
            w.hostname_for(1).as_deref(),
            Some("lab-a"),
            "the file's name wins"
        );
        assert!(w.accounts_csv().contains("rafi,two,lab-2\n"));
    }

    #[test]
    fn a_windows_iso_switches_to_windows_to_go() {
        let mut w = Wizard::new(catalog());
        w.take_iso(
            "C:/Users/me/Downloads/Win11_25H2_English_x64.iso".into(),
            true,
        );
        assert_eq!(w.tab, Tab::Windows);
        assert_eq!(w.picked_entry().map(|e| e.family), Some(Family::Windows));
        assert!(matches!(w.source, Source::Iso(Some(_))));
        // And a Linux ISO back to Linux.
        w.take_iso("/home/me/ubuntu-24.04.3-desktop-amd64.iso".into(), false);
        assert_eq!(w.tab, Tab::Linux);
        assert_ne!(w.picked_entry().map(|e| e.family), Some(Family::Windows));
    }

    #[test]
    fn windows_needs_an_iso() {
        let mut w = Wizard::new(catalog());
        w.tab = Tab::Windows;
        let id = w.entries().first().map(|e| e.id.clone());
        if let Some(id) = id {
            w.pick(&id);
            assert!(!w.can_download());
            assert_eq!(w.source, Source::Iso(None));
            assert!(w.blocker().unwrap().contains("ISO"));
        }
    }
}
