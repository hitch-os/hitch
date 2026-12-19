//! hitch: the desktop app. Six screens (System, Drives, Options, Review, Progress, Done) over
//! the wizard model; the builder and the privileged helper do the actual work.
//!
//!   hitch-os            normal use (Linux: native build; Windows: the builder VM)
//!   hitch-os --demo     made-up drives and a simulated job, safe on any PC

#![cfg_attr(windows, windows_subsystem = "windows")]

mod anim;
mod chrome;
#[cfg(any(windows, test))]
mod elevate;
mod jobs;
mod model;
mod motion;
mod picker;
mod progress;
mod reveal;
mod shots;
mod stray;
mod style;
mod update;
mod view;

use hitch_core::Catalog;
use iced::{Event as UiEvent, Size, Subscription, Task, event, window};
use model::{Accounts, Screen, Source, Tab, Wizard};
use progress::Progress;
use std::path::PathBuf;
use std::time::Duration;

pub struct App {
    pub wizard: Wizard,
    /// The catalog as shipped: templates, expanded into releases when the lists are read.
    pub base_catalog: Catalog,
    pub demo: bool,
    pub drives_error: Option<String>,
    /// Why the disk image picked on the System screen can't be used.
    pub image_error: Option<String>,
    /// Windows: whether the builder VM's offline copies are kept (see `jobs::offline_dir`).
    pub offline: Offline,
    /// A drive listing is under way (on Windows one takes seconds): don't start another.
    pub listing: bool,
    pub progress: Option<Progress>,
    /// The running job: dropping it stops the job (its stream is dropped, which kills its tools).
    pub job: Option<iced::task::Handle>,
    pub show_log: bool,
    pub keep_image: bool,
    pub work: PathBuf,
    pub shots: Option<PathBuf>,
    /// A short message on the Options screen (import / save results).
    pub notice: Option<String>,
    pub motion: motion::Motion,
    /// The window fills the screen (the title bar shows "restore"; no resize edges).
    pub maximized: bool,
    /// The window is narrower than the mockups (half a screen): screens stack their parts.
    pub narrow: bool,
    /// The window's width, in logical pixels.
    pub width: f32,
    pub update_kind: update::InstallKind,
    pub update_prefs: update::Prefs,
    pub update_state: update::State,
    /// An AppImage copy from install.sh that the app menu opens instead of this package.
    pub stray: Option<stray::StrayAppImage>,
    /// Removing it failed: why.
    pub stray_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tab(Tab),
    Search(String),
    Pick(String),
    UseDownload,
    OpenUrl(String),
    ChooseIso,
    IsoChosen(Option<PathBuf>),
    FileDropped(PathBuf),
    WindowsEditions(Vec<hitch_core::wim::WimEdition>),
    PickWindowsEdition(u32),
    RefreshDrives,
    Drives(Result<Vec<hitch_core::Drive>, String>),
    WorkFree(Option<u64>),
    DirectToDrive(bool),
    ChooseWork,
    WorkChosen(Option<PathBuf>),
    ToggleDrive(hitch_core::DriveId),
    SelectAllUsb,
    /// Look for the build tools again (after installing them).
    RecheckTools,
    /// Put text on the clipboard.
    CopyText(String),
    /// "Get ready for offline use" (Windows).
    PrepareOffline,
    OfflinePrepared(Result<PathBuf, String>),
    /// "Copy a disk image…" on the System screen.
    ChooseImage,
    ImageChosen(Option<PathBuf>),
    ImageRead(Result<model::DiskImage, String>),
    /// Back to a system from the catalog.
    ClearImage,
    /// "Virtual disk…" on the Drives screen: pick where to save one.
    AddVirtualDisk,
    VirtualDiskChosen(Option<PathBuf>),
    Mode(hitch_core::InstallMode),
    Accounts(Accounts),
    Username(String),
    Password(String),
    ForceChange(bool),
    Admin(bool),
    RowUsername(usize, String),
    RowPassword(usize, String),
    GeneratePasswords,
    ShowPasswords(bool),
    ImportCsv,
    CsvChosen(Option<Result<String, String>>),
    SaveAccounts,
    Saved(Option<Result<PathBuf, String>>),
    HostnameBase(String),
    Language(hitch_core::lang::Language),
    Timezone(&'static str),
    Keyboard(hitch_core::lang::Keyboard),
    BackedUp(bool),
    KeepExisting(bool),
    /// "Keep it": the drive bar's handle was dragged to this many GB from its left end.
    KeepSize(f64),
    InternalConfirm(String),
    Next,
    Back,
    Start,
    Job(progress::Event),
    ToggleLog,
    /// A new animation frame.
    Frame(std::time::Instant),
    Cancel,
    KeepImage(bool),
    MakeMore,
    /// `HITCH_SHOTS`: show scripted screen `n`, then save a screenshot of it.
    Shot(usize),
    Shotted(usize, window::Screenshot),
    /// The app's own title bar and window edges.
    Window(chrome::Chrome),
    Maximized(bool),
    /// The releases each catalog template offers now (read from the distros' lists).
    Releases(Releases),
    /// A newer signed catalog from Hitch's site: (catalog, its text, its signature).
    CatalogFetched(Option<(Catalog, String, String)>),
    Resized(Size),
    UpdateFound(Option<update::Available>),
    ApplyUpdate,
    UpdateEvent(update::Event),
    ToggleUpdateChannel,
    DisableUpdates,
    DismissUpdate,
    RestartApp(PathBuf),
    /// Remove the AppImage copy the app menu opens instead of this one.
    RemoveStray,
    DismissStray,
}

const CATALOG: &str = include_str!("../../../catalog/catalog.toml");
/// Hitch's release key (minisign 2, SLH-DSA): signs each release's SHA256SUMS and the
/// published catalog.
pub const RELEASE_KEY: &str = include_str!("../../../assets/keys/hitch-release.pub");

impl App {
    fn new() -> (App, Task<Message>) {
        let shots = std::env::var_os("HITCH_SHOTS").map(PathBuf::from);
        let demo = shots.is_some()
            || std::env::args().any(|a| a == "--demo")
            || std::env::var("HITCH_DEMO").is_ok_and(|v| v == "1");
        let bundled = Catalog::from_toml(CATALOG).expect("the bundled catalog parses");
        // The newest catalog this app has seen: one downloaded before (checked again), else
        // its own.
        let base_catalog = load_catalog(bundled.serial).unwrap_or(bundled);
        let work = std::env::var_os("HITCH_WORK")
            .map(PathBuf::from)
            .or_else(saved_work_folder)
            .unwrap_or_else(|| std::env::temp_dir().join("hitch"));
        // A finished update's download: the installer has run by the time the new version
        // starts (one still in use goes next time). Older versions downloaded into the work
        // folder: tidy those up too.
        for dir in [jobs::beside_app("updates"), work.clone()] {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                if e.file_name().to_string_lossy().starts_with("update-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let update_kind = update::InstallKind::detect();
        let update_prefs = updates_file()
            .map(|p| update::load_prefs(&p))
            .unwrap_or_default();
        let mut app = App {
            wizard: Wizard::new(base_catalog.clone()),
            demo,
            drives_error: None,
            image_error: None,
            offline: if cfg!(windows) && jobs::offline_ready(&jobs::offline_dir()) {
                Offline::Ready
            } else {
                Offline::NotReady
            },
            listing: true, // the first listing starts with the app
            progress: None,
            job: None,
            show_log: false,
            keep_image: true,
            work,
            shots,
            notice: None,
            motion: motion::Motion::new(),
            maximized: false,
            base_catalog,
            narrow: is_narrow(start_size()),
            width: start_size().width,
            update_kind: update_kind.clone(),
            update_prefs: update_prefs.clone(),
            update_state: update::State::Idle,
            stray: if demo || std::env::var_os("HITCH_SHOTS").is_some() {
                None
            } else {
                stray::find()
            },
            stray_error: None,
        };
        if !demo {
            app.wizard.tools_found = find_tools();
            app.wizard.package_manager = std::fs::read_to_string("/etc/os-release")
                .ok()
                .and_then(|t| hitch_core::tools::PackageManager::from_os_release(&t));
        }
        let first = if app.shots.is_some() {
            Task::done(Message::Shot(0))
        } else {
            Task::none()
        };
        // Releases: last time's answer at once, then the distros' lists (not for screenshots,
        // which must not depend on the network).
        let mut tasks = vec![refresh(demo), first];
        if app.shots.is_none() {
            // This PC's time zone, if it is one of the listed names.
            if let Some(z) = iana_time_zone::get_timezone()
                .ok()
                .and_then(|z| hitch_core::tz::find(&z))
            {
                app.wizard.timezone = z;
            }
            if let Some(known) = load_releases() {
                app.wizard.set_catalog(app.base_catalog.expand(&known));
            }
            tasks.push(Task::perform(
                jobs::discover_releases(app.base_catalog.clone()),
                Message::Releases,
            ));
            tasks.push(Task::perform(
                jobs::fetch_catalog(app.base_catalog.serial),
                Message::CatalogFetched,
            ));
            if update_kind.can_self_update() && update_prefs.enabled {
                tasks.push(Task::perform(
                    update::check(update_prefs.channel, update_kind),
                    Message::UpdateFound,
                ));
            }
        }
        (app, Task::batch(tasks))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        if let Message::Frame(now) = message {
            self.motion.frame(now, &self.wizard, self.progress.as_ref());
            return Task::none();
        }
        let before = motion::Snapshot::of(&self.wizard);
        let task = self.handle(message);
        self.motion.sync(&before, &self.wizard);
        task
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        let w = &mut self.wizard;
        match message {
            Message::Tab(t) => {
                w.tab = t;
                // A tab with one system (Windows To Go) picks it: there is nothing to choose.
                let ids: Vec<String> = w.entries().iter().map(|e| e.id.clone()).collect();
                let in_tab = w.picked.as_ref().is_some_and(|p| ids.contains(p));
                if let [only] = ids.as_slice()
                    && !in_tab
                    && w.search.is_empty()
                {
                    let id = only.clone();
                    return self.handle(Message::Pick(id));
                }
            }
            Message::Search(s) => w.search = s,
            Message::Pick(id) => {
                w.pick(&id);
                if w.picked_entry()
                    .is_some_and(|e| e.family == hitch_core::catalog::Family::Windows)
                    && let Source::Iso(Some(p)) = &w.source
                {
                    let p = PathBuf::from(p);
                    return Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                hitch_core::wim::list_iso_editions(&p)
                            })
                            .await
                            .unwrap_or_default()
                        },
                        Message::WindowsEditions,
                    );
                }
            }
            Message::UseDownload => {
                if w.can_download() {
                    w.source = Source::Download;
                }
            }
            Message::OpenUrl(url) => open_url(&url),
            Message::ChooseIso => {
                w.source = Source::Iso(match &w.source {
                    Source::Iso(p) => p.clone(),
                    Source::Download => None,
                });
                return dialog(
                    || {
                        rfd::FileDialog::new()
                            .set_title("Choose an ISO")
                            .add_filter("Disc image", &["iso"])
                            .pick_file()
                    },
                    Message::IsoChosen,
                );
            }
            Message::IsoChosen(Some(p)) | Message::FileDropped(p)
                if w.screen == Screen::System && is_iso(&p) =>
            {
                let iso_path = p.clone();
                // An ISO means installing a system, not copying an image.
                w.image = None;
                self.image_error = None;
                let windows = hitch_core::wim::looks_like_windows_iso(&p);
                w.take_iso(p, windows);
                w.windows_editions.clear();
                w.windows_edition = None;
                if w.picked_entry()
                    .is_some_and(|e| e.family == hitch_core::catalog::Family::Windows)
                {
                    return Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || {
                                hitch_core::wim::list_iso_editions(&iso_path)
                            })
                            .await
                            .unwrap_or_default()
                        },
                        Message::WindowsEditions,
                    );
                }
            }
            // A disk image dropped on the System screen: copy it as it is.
            Message::FileDropped(p)
                if w.screen == Screen::System
                    && hitch_core::drive::virtual_format(&p.display().to_string()).is_some() =>
            {
                self.image_error = None;
                return Task::perform(jobs::inspect_image(p), Message::ImageRead);
            }
            Message::FileDropped(p) if w.screen == Screen::System => {
                self.image_error = Some(format!(
                    "{} is not an ISO or a disk image (.img, .raw, .vhdx, .vhd, .qcow2, .vmdk, .vdi).",
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
            Message::IsoChosen(_) | Message::FileDropped(_) => {}
            Message::WindowsEditions(editions) => {
                w.windows_edition = hitch_core::wim::default_edition(&editions);
                w.windows_editions = editions;
            }
            Message::PickWindowsEdition(idx) => {
                w.windows_edition = Some(idx);
            }
            Message::RefreshDrives => {
                if !self.listing {
                    self.listing = true;
                    return refresh(self.demo);
                }
            }
            Message::Drives(Ok(d)) => {
                self.listing = false;
                self.drives_error = None;
                w.set_drives(d);
            }
            Message::Drives(Err(e)) => {
                self.listing = false;
                self.drives_error = Some(e);
            }
            Message::WorkFree(f) => w.work_free = f,
            Message::DirectToDrive(b) => w.direct_to_drive = b,
            Message::ChooseWork => {
                return dialog(
                    || {
                        rfd::FileDialog::new()
                            .set_title("Where should Hitch keep its work files?")
                            .pick_folder()
                    },
                    Message::WorkChosen,
                );
            }
            Message::WorkChosen(None) => {}
            Message::WorkChosen(Some(p)) => {
                // A whole drive (H:\) gets a folder of its own rather than files at its root.
                let p = if p.parent().is_none() {
                    p.join("hitch")
                } else {
                    p
                };
                save_work_folder(&p);
                self.work = p;
                w.work_free = None;
                return work_free(self.work.clone());
            }
            Message::ToggleDrive(id) => w.toggle(&id),
            Message::SelectAllUsb => w.select_all_usb(),
            Message::RecheckTools => {
                if !self.demo {
                    w.tools_found = find_tools();
                }
            }
            Message::CopyText(t) => return iced::clipboard::write(t),
            Message::PrepareOffline => {
                if !matches!(self.offline, Offline::Preparing) && !self.demo {
                    self.offline = Offline::Preparing;
                    return Task::perform(
                        jobs::prepare_offline(self.work.clone()),
                        Message::OfflinePrepared,
                    );
                }
            }
            Message::OfflinePrepared(Ok(_)) => self.offline = Offline::Ready,
            Message::OfflinePrepared(Err(e)) => self.offline = Offline::Failed(e),
            Message::ChooseImage => {
                return dialog(
                    || {
                        rfd::FileDialog::new()
                            .set_title("Copy a disk image to drives")
                            .add_filter(
                                "Disk images",
                                &["img", "raw", "vhdx", "vhd", "qcow2", "vmdk", "vdi"],
                            )
                            .pick_file()
                    },
                    Message::ImageChosen,
                );
            }
            Message::ImageChosen(None) => {}
            Message::ImageChosen(Some(p)) => {
                self.image_error = None;
                return Task::perform(jobs::inspect_image(p), Message::ImageRead);
            }
            Message::ImageRead(Ok(img)) => {
                self.image_error = None;
                w.image = Some(img);
                w.picked = None;
            }
            Message::ImageRead(Err(e)) => self.image_error = Some(e),
            Message::ClearImage => {
                w.image = None;
                self.image_error = None;
            }
            Message::AddVirtualDisk => {
                return dialog(
                    || {
                        rfd::FileDialog::new()
                            .set_title("Save the system as a virtual disk")
                            // Hitch systems boot with UEFI: Hyper-V runs those only from
                            // VHDX (Generation 2), VirtualBox can't write VHDX.
                            .add_filter("VMDK (VMware, VirtualBox, QEMU)", &["vmdk"])
                            .add_filter("VHDX (Hyper-V)", &["vhdx"])
                            .add_filter("VDI (VirtualBox)", &["vdi"])
                            .add_filter(
                                "QCOW2 (QEMU, Proxmox, virt-manager, GNOME Boxes)",
                                &["qcow2"],
                            )
                            .add_filter("VHD (VirtualBox, QEMU; not Hyper-V)", &["vhd"])
                            .add_filter("Raw disk image", &["img"])
                            .set_file_name("hitch.vmdk")
                            .save_file()
                    },
                    Message::VirtualDiskChosen,
                );
            }
            Message::VirtualDiskChosen(None) => {}
            Message::VirtualDiskChosen(Some(p)) => w.add_virtual_disk(&p.display().to_string()),
            Message::Mode(m) => w.mode = m,
            Message::Accounts(a) => w.set_accounts(a),
            Message::Username(s) => w.username = s,
            Message::Password(s) => w.password = s,
            Message::ForceChange(b) => w.force_change = b,
            Message::Admin(b) => w.admin = b,
            Message::RowUsername(i, s) => {
                if let Some(r) = w.rows.get_mut(i) {
                    r.username = s;
                }
            }
            Message::RowPassword(i, s) => {
                if let Some(r) = w.rows.get_mut(i) {
                    r.password = s;
                }
            }
            Message::HostnameBase(s) => w.hostname_base = s,
            Message::Language(l) => w.set_language(l),
            Message::Keyboard(k) => w.keyboard = Some(k),
            Message::Timezone(z) => w.timezone = z,
            Message::GeneratePasswords => w.generate_passwords(),
            Message::ShowPasswords(b) => w.show_passwords = b,
            Message::ImportCsv => {
                return dialog(
                    || {
                        let f = rfd::FileDialog::new()
                            .set_title("Import accounts")
                            .add_filter("CSV", &["csv", "txt"])
                            .pick_file()?;
                        Some(std::fs::read(&f).map_err(|e| e.to_string()).and_then(|b| {
                            String::from_utf8(b).map_err(|_| {
                                "The file isn't plain text (save it as CSV UTF-8).".to_string()
                            })
                        }))
                    },
                    Message::CsvChosen,
                );
            }
            Message::CsvChosen(None) => {}
            Message::CsvChosen(Some(text)) => {
                self.notice = Some(
                    text.and_then(|t| model::parse_accounts_csv(&t))
                        .and_then(|rows| w.import_accounts(rows))
                        .err()
                        .unwrap_or_else(|| "Accounts imported.".into()),
                );
            }
            Message::SaveAccounts => {
                let csv = w.accounts_csv();
                return dialog(
                    move || {
                        let f = rfd::FileDialog::new()
                            .set_title("Save the account list")
                            .set_file_name("hitch-accounts.csv")
                            .save_file()?;
                        Some(
                            std::fs::write(&f, csv)
                                .map(|_| f)
                                .map_err(|e| e.to_string()),
                        )
                    },
                    Message::Saved,
                );
            }
            Message::Saved(None) => {}
            Message::Saved(Some(r)) => {
                self.notice = Some(match r {
                    Ok(p) => format!(
                        "Saved to {}. Keep it safe: it has the passwords.",
                        p.display()
                    ),
                    Err(e) => format!("Couldn't save: {e}"),
                });
            }
            Message::BackedUp(b) => w.backed_up = b,
            Message::KeepExisting(b) => w.keep_existing = b,
            // The handle sits where the new system starts: its size is what lies right of it.
            Message::KeepSize(at) => {
                if let Some(r) = w.keep_room() {
                    let total = r.ntfs + r.free;
                    let gb = 1_000_000_000u64;
                    let size = total.saturating_sub((at.max(0.0) * gb as f64) as u64) / gb * gb;
                    w.keep_size = Some(size.clamp(r.min, r.max.max(r.min)));
                }
            }
            Message::InternalConfirm(s) => w.internal_confirm = s,
            Message::Next => {
                // Tools installed meanwhile count.
                if !self.demo {
                    w.tools_found = find_tools();
                }
                w.next();
                if w.screen == Screen::Options {
                    return work_free(self.work.clone());
                }
            }
            Message::Back => w.back(),
            Message::Start => return self.start(),
            Message::Job(ev) => {
                let done = matches!(ev, progress::Event::Finished);
                if let Some(p) = &mut self.progress {
                    p.apply(ev);
                    if done && p.finished {
                        self.wizard.screen = Screen::Done;
                    }
                }
            }
            Message::ToggleLog => self.show_log = !self.show_log,
            Message::Frame(_) => {} // handled in `update`
            Message::Cancel => {
                // Dropping the job's handle aborts its task, which kills its tools
                // (kill_on_drop); the helper leaves a half-written drive that simply has to be
                // written again.
                self.job = None;
                self.progress = None;
                self.wizard.screen = Screen::Review;
                self.wizard.backed_up = false;
                return Task::none();
            }
            Message::KeepImage(b) => self.keep_image = b,
            Message::Shot(n) => return shots::show(self, n),
            Message::Shotted(n, s) => return shots::save(self, n, s),
            Message::Window(c) => return chrome::act(c),
            Message::Maximized(m) => self.maximized = m,
            Message::Releases(found) => {
                save_releases(&found);
                self.wizard.set_catalog(self.base_catalog.expand(&found));
            }
            Message::CatalogFetched(None) => {}
            Message::CatalogFetched(Some((cat, text, sig))) => {
                save_catalog(&text, &sig);
                self.base_catalog = cat;
                let known = load_releases().unwrap_or_default();
                self.wizard.set_catalog(self.base_catalog.expand(&known));
                // New templates have releases of their own to find.
                return Task::perform(
                    jobs::discover_releases(self.base_catalog.clone()),
                    Message::Releases,
                );
            }
            Message::Resized(size) => {
                self.narrow = is_narrow(size);
                self.width = size.width;
                return chrome::act(chrome::Chrome::Resized);
            }
            Message::UpdateFound(found) => {
                if let Some(u) = found
                    && matches!(self.update_state, update::State::Idle)
                {
                    self.update_state = update::State::Available(u);
                }
            }
            Message::ApplyUpdate => {
                if let update::State::Available(u) = self.update_state.clone() {
                    self.update_state = update::State::Updating(update::Progress {
                        tag: u.tag.clone(),
                        stage: update::Stage::Checking,
                        done: 0,
                        total: None,
                    });
                    return Task::run(
                        update::apply_stream(
                            u,
                            self.update_kind.clone(),
                            jobs::beside_app("updates"),
                        ),
                        Message::UpdateEvent,
                    );
                }
            }
            Message::UpdateEvent(ev) => match ev {
                update::Event::Progress(p) => {
                    self.update_state = update::State::Updating(p);
                }
                update::Event::Finished(Ok(update::Applied::RestartReady(tag, path))) => {
                    self.update_state = update::State::RestartReady(tag, path);
                }
                update::Event::Finished(Ok(update::Applied::ExitNow)) => {
                    return iced::exit();
                }
                update::Event::Finished(Err(e)) => {
                    self.update_state = update::State::Error(e);
                }
            },
            Message::ToggleUpdateChannel => {
                if !self.update_prefs.enabled {
                    self.update_prefs.enabled = true;
                } else {
                    self.update_prefs.channel = self.update_prefs.channel.toggle();
                }
                if let Some(p) = updates_file() {
                    update::save_prefs(&p, &self.update_prefs);
                }
                self.update_state = update::State::Idle;
                if self.update_kind.can_self_update() && self.update_prefs.enabled {
                    return Task::perform(
                        update::check(self.update_prefs.channel, self.update_kind.clone()),
                        Message::UpdateFound,
                    );
                }
            }
            Message::DisableUpdates => {
                self.update_prefs.enabled = false;
                if let Some(p) = updates_file() {
                    update::save_prefs(&p, &self.update_prefs);
                }
                self.update_state = update::State::Idle;
            }
            Message::DismissUpdate => {
                self.update_state = update::State::Idle;
            }
            Message::RemoveStray => {
                if let Some(s) = &self.stray {
                    match stray::remove(s) {
                        Ok(()) => {
                            self.stray = None;
                            self.stray_error = None;
                        }
                        Err(e) => self.stray_error = Some(e),
                    }
                }
            }
            Message::DismissStray => {
                self.stray = None;
                self.stray_error = None;
            }
            Message::RestartApp(path) => {
                let _ = std::process::Command::new(path).spawn();
                return iced::exit();
            }
            Message::MakeMore => {
                if !self.keep_image {
                    let _ = std::fs::remove_file(self.work.join("os.img"));
                }
                self.job = None;
                self.progress = None;
                self.wizard.backed_up = false;
                self.wizard.selected.clear();
                self.wizard.screen = Screen::Drives;
                if self.listing {
                    return Task::none();
                }
                self.listing = true;
                return refresh(self.demo);
            }
        }
        Task::none()
    }

    fn start(&mut self) -> Task<Message> {
        if self.wizard.blocker().is_some() {
            return Task::none();
        }
        if let Some(img) = self.wizard.image.clone() {
            return self.start_copy(img);
        }
        let (plan, confs) = match self.wizard.build_plan() {
            Ok(p) => p,
            Err(e) => {
                self.drives_error = Some(e);
                return Task::none();
            }
        };
        let Some(entry) = self.wizard.picked_entry() else {
            return Task::none();
        };
        let mut targets = Vec::new();
        for (t, c) in plan.targets.iter().zip(&confs) {
            match c.render() {
                Ok(text) => targets.push((t.0.clone(), text)),
                Err(e) => {
                    self.drives_error = Some(e.to_string());
                    return Task::none();
                }
            }
        }
        let windows_account = if entry.family == hitch_core::catalog::Family::Windows {
            match self.wizard.accounts {
                model::Accounts::AskOnFirstBoot => None,
                model::Accounts::SameForAll => Some(jobs::WindowsAccount {
                    username: self.wizard.username.clone(),
                    password: self.wizard.password.clone(),
                    admin: self.wizard.admin,
                    force_password_change: self.wizard.force_change,
                }),
                model::Accounts::PerDrive => {
                    self.wizard.rows.first().map(|r| jobs::WindowsAccount {
                        username: r.username.clone(),
                        password: r.password.clone(),
                        admin: self.wizard.admin,
                        force_password_change: self.wizard.force_change,
                    })
                }
            }
        } else {
            None
        };
        let this_pc = self.wizard.mode == hitch_core::InstallMode::ThisPc;
        let boot_label = this_pc.then(|| format!("{} (Hitch)", entry.name));
        let job = jobs::Job {
            demo: self.demo,
            family: entry.family,
            entry_id: entry.edition_id().to_string(),
            iso: plan.iso_path.as_ref().map(PathBuf::from),
            download: entry.download.clone(),
            work: self.work.clone(),
            targets,
            language: self.wizard.language,
            keyboard: self.wizard.keyboard().layouts,
            direct_to_drive: self.wizard.direct_to_drive(),
            boot_label,
            this_pc,
            windows_edition_index: self.wizard.windows_edition,
            windows_hostname: self.wizard.hostname_for(1),
            windows_account,
            copy_image: None,
            add_name: self.wizard.keeps_existing().then(|| entry.name.clone()),
            make_room: self.wizard.keep_shrinks(),
            add_size: self.wizard.keep_room().map(|r| r.size),
        };
        let hostnames = (1..=plan.targets.len())
            .map(|n| self.wizard.hostname_for(n))
            .collect();
        let mut progress = Progress::new(&self.wizard.selected_drives(), hostnames);
        progress.direct = self.wizard.direct_to_drive();
        self.progress = Some(progress);
        self.show_log = false;
        self.wizard.screen = Screen::Progress;
        self.run_job(job)
    }

    /// "Copy a disk image": every picked drive gets an exact copy of `img`.
    fn start_copy(&mut self, img: model::DiskImage) -> Task<Message> {
        let drives = self.wizard.selected_drives();
        let job = jobs::Job {
            demo: self.demo,
            family: hitch_core::catalog::Family::Casper, // unused: nothing is built
            entry_id: String::new(),
            iso: None,
            download: None,
            work: self.work.clone(),
            targets: drives
                .iter()
                .map(|d| (d.id.0.clone(), String::new()))
                .collect(),
            language: self.wizard.language,
            keyboard: self.wizard.keyboard().layouts,
            direct_to_drive: false,
            boot_label: None,
            this_pc: false,
            windows_edition_index: None,
            windows_hostname: None,
            windows_account: None,
            copy_image: Some((img.path.clone(), img.format)),
            add_name: None,
            make_room: false,
            add_size: None,
        };
        let mut progress = Progress::new(&drives, vec![None; drives.len()]);
        progress.exact = true;
        progress.image_bytes = Some(img.size_bytes);
        self.progress = Some(progress);
        self.show_log = false;
        self.wizard.screen = Screen::Progress;
        self.run_job(job)
    }

    /// Start `job`; a job still running (cancelled, or left on a finished screen) is stopped
    /// first, so its events never reach this one's screen.
    fn run_job(&mut self, job: jobs::Job) -> Task<Message> {
        let (task, handle) = Task::run(jobs::run(job), Message::Job).abortable();
        self.job = Some(handle.abort_on_drop());
        task
    }

    fn subscription(&self) -> Subscription<Message> {
        let drops = event::listen_with(|e, _, _| match e {
            UiEvent::Window(window::Event::FileDropped(p)) => Some(Message::FileDropped(p)),
            UiEvent::Window(window::Event::Resized(size)) => Some(Message::Resized(size)),
            _ => None,
        });
        let mut subs = vec![drops];
        // "The list updates as you plug drives in."
        if self.wizard.screen == Screen::Drives {
            subs.push(iced::time::every(Duration::from_secs(2)).map(|_| Message::RefreshDrives));
        }
        // Frames only while something moves; an idle window costs nothing.
        if self.motion.busy(&self.wizard, self.progress.as_ref())
            || self.motion.progress.value < self.progress.as_ref().map_or(0.0, |p| p.fraction())
        {
            subs.push(window::frames().map(Message::Frame));
        }
        Subscription::batch(subs)
    }
}

/// Run a native file dialog on a worker thread (the blocking dialogs close reliably on
/// Windows; the async ones could stay on screen after a pick).
/// The builder VM's offline copies (Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offline {
    NotReady,
    Preparing,
    Ready,
    Failed(String),
}

/// Linux: which of the build tools this PC has, on the PATH or in the system folders.
fn find_tools() -> Option<std::collections::BTreeSet<String>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(hitch_core::tools::SBIN.iter().map(PathBuf::from));
    let mut found = std::collections::BTreeSet::new();
    for t in hitch_core::tools::ALL {
        for c in std::iter::once(&t.command).chain(t.alternatives) {
            if dirs.iter().any(|d| d.join(c).is_file()) {
                found.insert(c.to_string());
            }
        }
    }
    Some(found)
}

fn dialog<T: Send + 'static>(
    f: impl FnOnce() -> Option<T> + Send + 'static,
    to_msg: impl Fn(Option<T>) -> Message + Send + 'static,
) -> Task<Message> {
    Task::perform(
        async move { tokio::task::spawn_blocking(f).await.ok().flatten() },
        to_msg,
    )
}

fn is_iso(p: &std::path::Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso"))
}

/// Where the chosen work folder is remembered: `%APPDATA%\hitch\work-folder` on Windows,
/// `$XDG_CONFIG_HOME/hitch/work-folder` (or `~/.config/…`) elsewhere.
fn settings_file() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }?;
    Some(base.join("hitch").join("work-folder"))
}

type Releases = std::collections::HashMap<String, Vec<hitch_core::releases::Release>>;

/// Last time's releases, next to the settings (used until the lists are read again).
fn releases_file() -> Option<PathBuf> {
    Some(settings_file()?.parent()?.join("releases.json"))
}

fn catalog_file() -> Option<PathBuf> {
    Some(settings_file()?.parent()?.join("catalog.toml"))
}

/// The catalog downloaded before, if it is still signed, readable and newer than `serial`.
fn load_catalog(serial: u64) -> Option<Catalog> {
    let f = catalog_file()?;
    let text = std::fs::read_to_string(&f).ok()?;
    let sig = std::fs::read_to_string(f.with_extension("toml.minisig")).ok()?;
    Catalog::newer_signed(&text, &sig, RELEASE_KEY, serial).ok()
}

fn save_catalog(text: &str, sig: &str) {
    if let Some(f) = catalog_file() {
        let _ = f.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(&f, text);
        let _ = std::fs::write(f.with_extension("toml.minisig"), sig);
    }
}

fn updates_file() -> Option<PathBuf> {
    Some(settings_file()?.parent()?.join("updates.json"))
}

fn load_releases() -> Option<Releases> {
    serde_json::from_str(&std::fs::read_to_string(releases_file()?).ok()?).ok()
}

fn save_releases(r: &Releases) {
    if let (Some(f), Ok(text)) = (releases_file(), serde_json::to_string(r)) {
        let _ = f.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(f, text);
    }
}

fn saved_work_folder() -> Option<PathBuf> {
    let text = std::fs::read_to_string(settings_file()?).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.into())
}

fn save_work_folder(p: &std::path::Path) {
    if let Some(f) = settings_file() {
        let _ = f.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(f, format!("{}\n", p.display()));
    }
}

/// Free space where the work folder is (or will be), measured off the UI thread.
fn work_free(work: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                let mut p = work.as_path();
                while !p.exists() {
                    p = p.parent()?;
                }
                fs4::available_space(p).ok()
            })
            .await
            .ok()
            .flatten()
        },
        Message::WorkFree,
    )
}

fn refresh(demo: bool) -> Task<Message> {
    Task::perform(jobs::list_drives(demo), Message::Drives)
}

/// Below this width the screens use their narrow layout.
fn is_narrow(size: Size) -> bool {
    size.width < 900.0
}

/// 1100×640 like the mockups; `HITCH_SIZE=WxH` starts at another size (screenshots).
fn start_size() -> Size {
    std::env::var("HITCH_SIZE")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some(Size::new(w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or(Size::new(1100.0, 640.0))
}

fn main() -> iced::Result {
    // On Windows, wgpu's default probe loads the Vulkan and OpenGL backends together, which
    // crashes some drivers at startup (access violation). DirectX 12 with Vulkan as fallback
    // covers every supported PC; an explicit WGPU_BACKEND still wins.
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: first thing in main, before any other thread exists.
        unsafe { std::env::set_var("WGPU_BACKEND", "dx12,vulkan") };
    }
    let icon = window::icon::from_file_data(
        include_bytes!("../../../assets/brand/icon/png/hitch-256.png"),
        None,
    )
    .ok();
    iced::application(App::new, App::update, view::view)
        .theme(|_: &App| style::theme())
        .title(|app: &App| match app.wizard.screen {
            Screen::System => "Hitch – choose a system".to_string(),
            Screen::Drives => "Hitch – choose drives".into(),
            Screen::Options => "Hitch – options".into(),
            Screen::Review => "Hitch – review".into(),
            Screen::Progress => "Hitch – installing".into(),
            Screen::Done => "Hitch – done".into(),
        })
        .subscription(App::subscription)
        .window(window::Settings {
            size: start_size(),
            // Half of a 1366-wide screen still fits, for side-by-side tiling.
            min_size: Some(Size::new(660.0, 560.0)),
            icon,
            // The app draws its own title bar (`chrome.rs`), alike on Windows and Linux.
            decorations: false,
            #[cfg(windows)]
            platform_specific: window::settings::PlatformSpecific {
                undecorated_shadow: true,
                corner_preference: window::settings::platform::CornerPreference::Round,
                ..Default::default()
            },
            ..window::Settings::default()
        })
        .run()
}

fn open_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}
