//! Self-update against GitHub Releases (Windows installer, Windows portable, Linux AppImage).
//!
//! Package installs (`.deb`, `.rpm`, AUR) never self-update: on Linux, self-update is only
//! active when running as an AppImage (`APPIMAGE` environment variable set).

use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, Stream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

const UPDATES_CDN: &str = "https://hitch-os.github.io/hitch/updates.json";
const RELEASES_API: &str = "https://api.github.com/repos/hitch-os/hitch/releases?per_page=20";
const CURRENT_VERSION: &str = match option_env!("HITCH_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

pub fn current_version() -> &'static str {
    CURRENT_VERSION
}

/// Hitch's release key (minisign 2, SLH-DSA). Every release's `SHA256SUMS` is signed with it
/// (`ci/sign-sums.sh`), and every self-update requires a valid `SHA256SUMS.minisig`.
const RELEASE_PUBKEY: Option<&str> = Some(crate::RELEASE_KEY);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    pub fn default_for_build() -> Self {
        if CURRENT_VERSION.contains('-') {
            Channel::Beta
        } else {
            Channel::Stable
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Channel::Stable => "Stable",
            Channel::Beta => "Beta",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Channel::Stable => Channel::Beta,
            Channel::Beta => Channel::Stable,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prefs {
    pub enabled: bool,
    pub channel: Channel,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            enabled: true,
            channel: Channel::default_for_build(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    LinuxAppImage(PathBuf),
    WindowsInstaller,
    WindowsPortable(PathBuf),
    /// `.deb`, `.rpm`, AUR, or a local build: updates come from the package manager.
    PackageManaged,
}

impl InstallKind {
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            if let Some(p) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
                return InstallKind::LinuxAppImage(PathBuf::from(p));
            }
            InstallKind::PackageManaged
        }
        #[cfg(windows)]
        {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                if dir.join("unins000.exe").is_file() {
                    return InstallKind::WindowsInstaller;
                }
                return InstallKind::WindowsPortable(dir.to_path_buf());
            }
            InstallKind::PackageManaged
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            InstallKind::PackageManaged
        }
    }

    pub fn can_self_update(&self) -> bool {
        !matches!(self, InstallKind::PackageManaged)
    }

    fn matches_asset(&self, name: &str) -> bool {
        match self {
            InstallKind::LinuxAppImage(_) => name.ends_with(".AppImage"),
            InstallKind::WindowsInstaller => {
                name.starts_with("Hitch-") && name.ends_with("-Setup.exe")
            }
            InstallKind::WindowsPortable(_) => name == "hitch-windows-x64.zip",
            InstallKind::PackageManaged => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub tag: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sums_url: String,
    pub sig_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Checking,
    Downloading,
    Verifying,
    Installing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub tag: String,
    pub stage: Stage,
    pub done: u64,
    pub total: Option<u64>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        match self.stage {
            Stage::Checking => 0.05,
            Stage::Downloading => match self.total {
                Some(t) if t > 0 => {
                    0.05 + 0.85 * ((self.done as f64 / t as f64).clamp(0.0, 1.0) as f32)
                }
                _ => 0.2,
            },
            Stage::Verifying => 0.93,
            Stage::Installing => 0.98,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Progress(Progress),
    Finished(Result<Applied, String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Idle,
    Available(Available),
    Updating(Progress),
    RestartReady(String, PathBuf),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// New AppImage is in place; caller can restart into it.
    RestartReady(String, PathBuf),
    /// Windows installer or swapper started; app should exit so files can be replaced.
    ExitNow,
}

/// Simple semver (`major.minor.patch[-pre]`) for comparing tags like `v0.1.0-rc.1` and `0.1.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            _ => (s, None),
        };
        let mut nums = core.split('.');
        let major = nums.next()?.parse().ok()?;
        let minor = nums.next()?.parse().ok()?;
        let patch = nums.next()?.parse().ok()?;
        if nums.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater, // 0.1.0 > 0.1.0-rc.1
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => cmp_pre(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn cmp_pre(a: &str, b: &str) -> Ordering {
    for (x, y) in a.split('.').zip(b.split('.')) {
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(nx), Ok(ny)) => nx.cmp(&ny),
            _ => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

fn pick_update(
    releases: &[GhRelease],
    current: &Version,
    channel: Channel,
    kind: &InstallKind,
) -> Option<Available> {
    if !kind.can_self_update() {
        return None;
    }
    let mut best: Option<(Version, Available)> = None;
    for r in releases {
        if r.draft || (channel == Channel::Stable && r.prerelease) {
            continue;
        }
        let Some(ver) = Version::parse(&r.tag_name) else {
            continue;
        };
        if &ver <= current {
            continue;
        }
        let Some(asset) = r.assets.iter().find(|a| {
            kind.matches_asset(&a.name) && a.browser_download_url.starts_with("https://")
        }) else {
            continue;
        };
        let Some(sums) = r
            .assets
            .iter()
            .find(|a| a.name == "SHA256SUMS" && a.browser_download_url.starts_with("https://"))
        else {
            continue;
        };
        let sig_url = r
            .assets
            .iter()
            .find(|a| {
                a.name == "SHA256SUMS.minisig" && a.browser_download_url.starts_with("https://")
            })
            .map(|a| a.browser_download_url.clone());
        if best.as_ref().is_none_or(|(v, _)| &ver > v) {
            best = Some((
                ver,
                Available {
                    tag: r.tag_name.clone(),
                    asset_name: asset.name.clone(),
                    asset_url: asset.browser_download_url.clone(),
                    sums_url: sums.browser_download_url.clone(),
                    sig_url,
                },
            ));
        }
    }
    best.map(|(_, a)| a)
}

fn find_sha256(sums: &str, name: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        if file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("hitch-os/{CURRENT_VERSION}"))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())
}

/// Check GitHub Releases for a newer version on `channel`. Best-effort: returns `None` offline.
/// Checks Hitch's static GitHub Pages CDN mirror (`updates.json`) first to avoid GitHub API's
/// 60 req/hr unauthenticated IP rate limit, falling back to `api.github.com`.
pub async fn check(channel: Channel, kind: InstallKind) -> Option<Available> {
    if !kind.can_self_update() {
        return None;
    }
    let current = Version::parse(CURRENT_VERSION)?;
    let http = http_client().ok()?;
    for url in [UPDATES_CDN, RELEASES_API] {
        let Ok(resp) = http.get(url).send().await else {
            continue;
        };
        let Ok(resp) = resp.error_for_status() else {
            continue;
        };
        let Ok(text) = resp.text().await else {
            continue;
        };
        if let Ok(releases) = serde_json::from_str::<Vec<GhRelease>>(&text) {
            return pick_update(&releases, &current, channel, &kind);
        }
    }
    None
}

/// Files at least this big are fetched over `PARALLEL_PARTS` connections at once.
const PARALLEL_MIN_BYTES: u64 = 8 << 20;
const PARALLEL_PARTS: u64 = 4;

/// The file's size, if the server answers byte-range requests (asks for its first byte).
async fn range_total(http: &reqwest::Client, url: &str) -> Option<u64> {
    let resp = http
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
        .ok()?;
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return None;
    }
    // "bytes 0-0/12345"
    let cr = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    cr.rsplit_once('/')?.1.trim().parse().ok()
}

/// Fetch `url` (`total` bytes) into `dest` as `PARALLEL_PARTS` ranges at once, each written at
/// its own place in the file and resumed on its own if its connection drops.
async fn download_parts(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    total: u64,
    got: &AtomicU64,
) -> Result<(), String> {
    std::fs::File::create(dest)
        .and_then(|f| f.set_len(total))
        .map_err(|e| format!("creating {}: {e}", dest.display()))?;
    let part = total.div_ceil(PARALLEL_PARTS);
    let parts = (0..PARALLEL_PARTS)
        .map(|i| i * part)
        .filter(|&start| start < total)
        .map(|start| download_range(http, url, dest, start, (start + part).min(total) - 1, got));
    for r in iced::futures::future::join_all(parts).await {
        r?;
    }
    Ok(())
}

/// Bytes `start..=end` of `url` into the same place in `dest`, resuming up to 6 times.
async fn download_range(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    start: u64,
    end: u64,
    got: &AtomicU64,
) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};
    let mut pos = start;
    let mut last_err = String::from("no attempt made");
    for attempt in 1..=6 {
        if attempt > 1 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let resp = http
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={pos}-{end}"))
            .send()
            .await
            .and_then(|r| r.error_for_status());
        let mut resp = match resp {
            Ok(r) if r.status() == reqwest::StatusCode::PARTIAL_CONTENT => r,
            Ok(r) => {
                return Err(format!(
                    "the server ignored the byte range ({})",
                    r.status()
                ));
            }
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(dest)
            .map_err(|e| format!("opening {}: {e}", dest.display()))?;
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("saving update: {e}"))?;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    let take = (chunk.len() as u64).min(end + 1 - pos) as usize;
                    file.write_all(&chunk[..take])
                        .map_err(|e| format!("saving update: {e}"))?;
                    pos += take as u64;
                    got.fetch_add(take as u64, AtomicOrdering::Relaxed);
                    if pos > end {
                        return Ok(());
                    }
                }
                Ok(None) => {
                    last_err = format!("connection closed at byte {pos}");
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    break;
                }
            }
        }
    }
    Err(last_err)
}

/// Stream progress while downloading, verifying (`SHA256SUMS` + minisign signature when
/// configured), and applying `update`.
pub fn apply_stream(
    update: Available,
    kind: InstallKind,
    work: PathBuf,
) -> impl Stream<Item = Event> {
    iced::stream::channel(32, move |mut tx: mpsc::Sender<Event>| async move {
        let res = apply_inner(update, kind, work, &mut tx).await;
        let _ = tx.send(Event::Finished(res)).await;
    })
}

async fn apply_inner(
    update: Available,
    kind: InstallKind,
    work: PathBuf,
    tx: &mut mpsc::Sender<Event>,
) -> Result<Applied, String> {
    let mut send_progress = |stage: Stage, done: u64, total: Option<u64>| {
        let ev = Event::Progress(Progress {
            tag: update.tag.clone(),
            stage,
            done,
            total,
        });
        let _ = tx.try_send(ev);
    };

    send_progress(Stage::Checking, 0, None);
    let http = reqwest::Client::builder()
        .user_agent(format!("hitch-os/{CURRENT_VERSION}"))
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30))
        .http1_only()
        .build()
        .map_err(|e| e.to_string())?;
    let sums = http
        .get(&update.sums_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("could not fetch SHA256SUMS: {e}"))?
        .text()
        .await
        .map_err(|e| format!("reading SHA256SUMS: {e}"))?;
    if let Some(pubkey) = RELEASE_PUBKEY {
        let sig_url = update
            .sig_url
            .as_deref()
            .ok_or_else(|| "this release has no signature for SHA256SUMS".to_string())?;
        let sig = http
            .get(sig_url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("could not fetch SHA256SUMS.minisig: {e}"))?
            .text()
            .await
            .map_err(|e| format!("reading SHA256SUMS.minisig: {e}"))?;
        hitch_core::catalog::verify_signature(sums.as_bytes(), &sig, pubkey)
            .map_err(|e| format!("release signature check failed: {e}"))?;
    }
    let expected = find_sha256(&sums, &update.asset_name)
        .ok_or_else(|| format!("SHA256SUMS has no entry for {}", update.asset_name))?;

    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let dest = work.join(format!("update-{}", update.asset_name));
    // `work` is the updates folder: a download stays only while its update is under way.
    for e in std::fs::read_dir(&work).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("update-") {
            let _ = std::fs::remove_file(e.path());
        }
    }

    let mut done: u64 = 0;
    let mut total: Option<u64> = None;
    let mut last_err = String::new();

    // Several connections at once when the server takes byte ranges (GitHub's does): one
    // connection to its file servers is often much slower than the line.
    let mut fetched = false;
    if let Some(n) = range_total(&http, &update.asset_url).await
        && n >= PARALLEL_MIN_BYTES
    {
        total = Some(n);
        let got = AtomicU64::new(0);
        let finished = AtomicBool::new(false);
        let work = async {
            let r = download_parts(&http, &update.asset_url, &dest, n, &got).await;
            finished.store(true, AtomicOrdering::Relaxed);
            r
        };
        let ticker = async {
            while !finished.load(AtomicOrdering::Relaxed) {
                send_progress(Stage::Downloading, got.load(AtomicOrdering::Relaxed), total);
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        };
        let (r, ()) = iced::futures::join!(work, ticker);
        match r {
            Ok(()) => {
                done = n;
                fetched = true;
            }
            // Start again over one connection, the way that always worked.
            Err(_) => {
                let _ = std::fs::remove_file(&dest);
                total = None;
            }
        }
    }

    // One connection, with automatic HTTP Range resume (up to 5 attempts) so transient CDN
    // connection drops on large installers (~90 MB) recover seamlessly.
    for attempt in 1..=5 {
        if fetched {
            break;
        }
        let mut req = http.get(&update.asset_url);
        if done > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={done}-"));
        }
        let resp = match req.send().await.and_then(|r| r.error_for_status()) {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("could not download {}: {e}", update.asset_name);
                if attempt < 5 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                continue;
            }
        };
        let resumed = done > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        if !resumed {
            done = 0;
            total = resp.content_length();
        } else if total.is_none() {
            total = resp.content_length().map(|rem| done + rem);
        }
        let mut file = if resumed {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&dest)
                .map_err(|e| format!("opening {}: {e}", dest.display()))?
        } else {
            std::fs::File::create(&dest).map_err(|e| format!("creating {}: {e}", dest.display()))?
        };
        send_progress(Stage::Downloading, done, total);

        let mut resp = resp;
        let mut last_tick = Instant::now();
        let mut stream_err = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    file.write_all(&chunk)
                        .map_err(|e| format!("saving update: {e}"))?;
                    done += chunk.len() as u64;
                    if last_tick.elapsed() >= Duration::from_millis(120) {
                        send_progress(Stage::Downloading, done, total);
                        last_tick = Instant::now();
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    stream_err = Some(e);
                    break;
                }
            }
        }
        file.flush().map_err(|e| format!("saving update: {e}"))?;
        drop(file);

        if let Some(e) = stream_err {
            last_err = format!("downloading {}: {e}", update.asset_name);
            if attempt < 5 {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            return Err(last_err);
        }
        if let Some(t) = total
            && done < t
        {
            last_err = format!(
                "download of {} ended early ({done} / {t} bytes)",
                update.asset_name
            );
            if attempt < 5 {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            return Err(last_err);
        }
        last_err.clear();
        break;
    }
    if !last_err.is_empty() {
        return Err(last_err);
    }

    send_progress(Stage::Verifying, done, total);
    let actual = {
        use std::io::Read;
        let mut f =
            std::fs::File::open(&dest).map_err(|e| format!("reading {}: {e}", dest.display()))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("hashing {}: {e}", dest.display()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        format!("{:x}", hasher.finalize())
    };
    if actual != expected {
        let _ = std::fs::remove_file(&dest);
        return Err(format!(
            "downloaded update did not match SHA256SUMS (expected {expected}, got {actual})"
        ));
    }

    send_progress(Stage::Installing, done, total);

    match kind {
        InstallKind::LinuxAppImage(target) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let staged = target.with_extension("AppImage.new");
                std::fs::copy(&dest, &staged).map_err(|e| format!("staging AppImage: {e}"))?;
                std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| format!("setting permissions: {e}"))?;
                std::fs::rename(&staged, &target)
                    .map_err(|e| format!("replacing {}: {e}", target.display()))?;
                let _ = std::fs::remove_file(&dest);
                Ok(Applied::RestartReady(update.tag, target))
            }
            #[cfg(not(unix))]
            {
                let _ = target;
                Err("AppImage updates only run on Linux".into())
            }
        }
        InstallKind::WindowsInstaller => {
            std::process::Command::new(&dest)
                .args(["/SILENT", "/RESTARTAPPLICATIONS", "/relaunch=1"])
                .spawn()
                .map_err(|e| format!("starting installer: {e}"))?;
            Ok(Applied::ExitNow)
        }
        InstallKind::WindowsPortable(dir) => {
            #[cfg(windows)]
            {
                let pid = std::process::id();
                let script = format!(
                    "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; \
                     $tmp = Join-Path $env:TEMP 'hitch-update-{pid}'; \
                     Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue; \
                     Expand-Archive -Path '{}' -DestinationPath $tmp -Force; \
                     Copy-Item -Path (Join-Path $tmp 'hitch-windows-x64\\*') -Destination '{}' -Recurse -Force; \
                     Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue; \
                     Remove-Item -Force -LiteralPath '{}' -ErrorAction SilentlyContinue; \
                     Start-Process -FilePath (Join-Path '{}' 'hitch-os.exe')",
                    dest.display().to_string().replace('\'', "''"),
                    dir.display().to_string().replace('\'', "''"),
                    dest.display().to_string().replace('\'', "''"),
                    dir.display().to_string().replace('\'', "''"),
                );
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
                    .spawn()
                    .map_err(|e| format!("starting updater: {e}"))?;
                Ok(Applied::ExitNow)
            }
            #[cfg(not(windows))]
            {
                let _ = dir;
                Err("Windows portable updates only run on Windows".into())
            }
        }
        InstallKind::PackageManaged => Err("Package installs update through the system".into()),
    }
}

pub fn load_prefs(path: &Path) -> Prefs {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_prefs(path: &Path, prefs: &Prefs) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(prefs) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real update path against the live releases: build with `HITCH_VERSION` set to an
    /// older release and `HITCH_UPDATE_TEST_DIR` pointing at that release's unpacked portable
    /// folder, then `cargo test -p hitch-gui live_portable_update -- --ignored`. It finds the
    /// newer Beta release, downloads it, checks the signature and checksum and starts the
    /// swapper, which replaces the folder once this test exits.
    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "needs the network and a portable folder"]
    async fn live_portable_update() {
        use iced::futures::StreamExt;
        let dir = PathBuf::from(std::env::var("HITCH_UPDATE_TEST_DIR").expect("set the folder"));
        let kind = InstallKind::WindowsPortable(dir.clone());
        let found = check(Channel::Beta, kind.clone())
            .await
            .expect("a newer Beta release");
        eprintln!("{CURRENT_VERSION} -> {} ({})", found.tag, found.asset_name);
        let mut events = std::pin::pin!(apply_stream(found, kind, dir.join("work")));
        let mut last = None;
        while let Some(ev) = events.next().await {
            if let Event::Finished(r) = ev {
                last = Some(r);
            }
        }
        assert_eq!(last.expect("finished"), Ok(Applied::ExitNow));
    }

    /// A server that answers byte ranges, slowly and in small pieces, and drops the first
    /// connection of each range halfway: the parts come back whole and in the right place.
    #[tokio::test(flavor = "multi_thread")]
    async fn parallel_download_reassembles_the_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let data: Vec<u8> = (0..(PARALLEL_MIN_BYTES as usize + 123_457))
            .map(|i| (i * 31 % 251) as u8)
            .collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = std::sync::Arc::new(data.clone());
        let drops = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let data = served.clone();
                let drops = drops.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = sock.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                    let req = String::from_utf8_lossy(&req).to_ascii_lowercase();
                    let range = req
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .unwrap()
                        .trim()
                        .to_string();
                    let (a, b) = range.split_once('-').unwrap();
                    let a: usize = a.parse().unwrap();
                    let b: usize = b.parse().unwrap();
                    let body = &data[a..=b];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{b}/{}\r\nConnection: close\r\n\r\n",
                        body.len(),
                        data.len()
                    );
                    sock.write_all(head.as_bytes()).await.unwrap();
                    // Each range's first connection breaks off halfway.
                    let cut = body.len() > 1 && drops.lock().unwrap().insert(b);
                    let send = if cut { &body[..body.len() / 2] } else { body };
                    for piece in send.chunks(256 << 10) {
                        if sock.write_all(piece).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let url = format!("http://{addr}/Hitch-Setup.exe");
        let http = reqwest::Client::new();
        assert_eq!(range_total(&http, &url).await, Some(data.len() as u64));
        let dir = std::env::temp_dir().join(format!("hitch-parallel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("out.bin");
        let got = AtomicU64::new(0);
        download_parts(&http, &url, &dest, data.len() as u64, &got)
            .await
            .unwrap();
        assert!(std::fs::read(&dest).unwrap() == data, "file differs");
        assert_eq!(got.load(AtomicOrdering::Relaxed), data.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn semver_orders_prereleases_below_final() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("v0.1.0-beta.1") < v("v0.1.0-rc.1"));
        assert!(v("v0.1.0-rc.1") < v("v0.1.0-rc.2"));
        assert!(v("v0.1.0-rc.2") < v("v0.1.0"));
        assert!(v("0.1.0") < v("0.1.1"));
        assert!(v("0.1.9") < v("0.2.0"));
        assert!(Version::parse("not-a-version").is_none());
    }

    #[test]
    fn picks_only_matching_channel_and_platform_asset() {
        let rel = |tag: &str, pre: bool, asset: &str| GhRelease {
            tag_name: tag.into(),
            draft: false,
            prerelease: pre,
            assets: vec![
                GhAsset {
                    name: asset.into(),
                    browser_download_url: format!("https://example.com/{asset}"),
                },
                GhAsset {
                    name: "SHA256SUMS".into(),
                    browser_download_url: "https://example.com/SHA256SUMS".into(),
                },
            ],
        };
        let list = vec![
            rel("v0.2.0-rc.1", true, "Hitch-0.2.0-rc.1-x86_64.AppImage"),
            rel("v0.1.1", false, "Hitch-0.1.1-x86_64.AppImage"),
        ];
        let cur = Version::parse("0.1.0").unwrap();
        let appimg = InstallKind::LinuxAppImage("/tmp/Hitch.AppImage".into());
        assert_eq!(
            pick_update(&list, &cur, Channel::Stable, &appimg)
                .unwrap()
                .tag,
            "v0.1.1"
        );
        assert_eq!(
            pick_update(&list, &cur, Channel::Beta, &appimg)
                .unwrap()
                .tag,
            "v0.2.0-rc.1"
        );
        // Package installs never self-update.
        assert!(pick_update(&list, &cur, Channel::Beta, &InstallKind::PackageManaged).is_none());
    }

    #[test]
    fn parses_sha256sums_for_an_asset() {
        let h = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sums = format!("{h}  Hitch-0.1.0-Setup.exe\n{h} *hitch-windows-x64.zip\n");
        assert_eq!(
            find_sha256(&sums, "Hitch-0.1.0-Setup.exe").as_deref(),
            Some(h)
        );
        assert_eq!(
            find_sha256(&sums, "hitch-windows-x64.zip").as_deref(),
            Some(h)
        );
        assert_eq!(find_sha256(&sums, "missing.zip"), None);
    }
}
