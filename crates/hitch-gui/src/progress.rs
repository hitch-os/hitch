//! What the Progress and Done screens show, built from the builder's and helper's events.

use hitch_core::Drive;
use hitch_core::drive::human_bytes;
use hitch_core::protocol::{BuildEvent, HelperEvent, Phase};
use std::time::{Duration, Instant};

/// One event from a running job (the builder, then the helper), or how it ended.
#[derive(Debug, Clone)]
pub enum Event {
    Build(BuildEvent),
    Helper(HelperEvent),
    /// Fetching the ISO ("Download for me").
    Download {
        name: String,
        done_bytes: u64,
        total_bytes: u64,
        bytes_per_sec: u64,
    },
    /// A line for the details log that isn't from either tool.
    Note(String),
    Failed(String),
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveState {
    Waiting,
    Writing,
    Verifying,
    Converting,
    Personalizing,
    Done,
    Failed,
}

#[derive(Debug, Clone)]
pub struct DriveProgress {
    pub target: String,
    pub model: String,
    pub size: String,
    pub hostname: Option<String>,
    pub state: DriveState,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
    pub verified: bool,
    /// Why this drive failed (the others go on: drives are written in parallel).
    pub error: Option<String>,
}

impl DriveProgress {
    pub fn fraction(&self) -> f32 {
        match self.state {
            DriveState::Waiting => 0.0,
            DriveState::Done | DriveState::Personalizing => 1.0,
            _ if self.total_bytes == 0 => 0.0,
            // Writing is the first half when verifying, the whole bar otherwise.
            DriveState::Writing => 0.5 * self.done_bytes as f32 / self.total_bytes as f32,
            DriveState::Verifying | DriveState::Converting => {
                0.5 + 0.5 * self.done_bytes as f32 / self.total_bytes as f32
            }
            DriveState::Failed => self.done_bytes as f32 / self.total_bytes as f32,
        }
    }

    pub fn state_label(&self) -> String {
        match self.state {
            DriveState::Waiting => "Waiting".into(),
            DriveState::Writing => "Writing".into(),
            DriveState::Verifying => "Checking".into(),
            DriveState::Converting => "Converting".into(),
            DriveState::Personalizing => "Finishing".into(),
            DriveState::Done if self.verified => "Ready · checked".into(),
            DriveState::Done => "Ready".into(),
            DriveState::Failed => "Failed".into(),
        }
    }

    pub fn speed_label(&self) -> String {
        if matches!(self.state, DriveState::Writing | DriveState::Verifying)
            && self.bytes_per_sec > 0
        {
            format!("{}/s", human_bytes(self.bytes_per_sec))
        } else {
            String::new()
        }
    }

    /// Seconds left on this drive at its current speed.
    pub fn seconds_left(&self) -> Option<u64> {
        if self.bytes_per_sec == 0 || self.total_bytes == 0 {
            return None;
        }
        let left = self.total_bytes.saturating_sub(self.done_bytes);
        let passes_after = u64::from(self.state == DriveState::Writing); // the read-back check
        Some((left + passes_after * self.total_bytes) / self.bytes_per_sec)
    }
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub started: Instant,
    pub ended: Option<Instant>,
    pub step: u32,
    pub steps: u32,
    pub step_label: String,
    /// Optional 0..=100 progress within the current build step (e.g. `dism /Apply-Image`).
    pub step_percent: Option<u8>,
    /// True when the builder writes straight to the target drive (no separate image-copy stage).
    pub direct: bool,
    /// "Copy a disk image": drives are exact copies, done once written (nothing personalized).
    pub exact: bool,
    pub image_bytes: Option<u64>,
    /// (name, done, total, bytes/s) while the ISO downloads; stays once it is done.
    pub download: Option<(String, u64, u64, u64)>,
    pub drives: Vec<DriveProgress>,
    pub log: Vec<String>,
    pub error: Option<String>,
    pub finished: bool,
}

/// Share of the overall bar given to building the image; the rest is writing.
const BUILD_SHARE: f32 = 0.4;
const LOG_LINES: usize = 400;
/// Share of the bar for downloading the ISO, when there is one to download.
const DOWNLOAD_SHARE: f32 = 0.25;

/// "builder VM: installing tools from Alpine" -> "Installing tools from Alpine"; other lines
/// that tell how far the VM is, likewise.
fn early_label(line: &str) -> Option<String> {
    let l = line.trim();
    let rest = l
        .strip_prefix("builder VM: ")
        .or_else(|| l.starts_with("fetching ").then_some(l))
        .or_else(|| l.starts_with("starting the builder VM").then_some(l))?;
    let mut c = rest.chars();
    let first = c.next()?;
    Some(first.to_uppercase().chain(c).collect())
}

impl Progress {
    pub fn new(drives: &[&Drive], hostnames: Vec<Option<String>>) -> Self {
        Progress {
            started: Instant::now(),
            ended: None,
            step: 0,
            steps: 0,
            step_label: "Starting".into(),
            step_percent: None,
            direct: false,
            exact: false,
            image_bytes: None,
            download: None,
            drives: drives
                .iter()
                .zip(hostnames.into_iter().chain(std::iter::repeat(None)))
                .map(|(d, hostname)| DriveProgress {
                    target: d.id.0.clone(),
                    model: d.model.trim().to_string(),
                    size: d.size_human(),
                    hostname,
                    state: DriveState::Waiting,
                    done_bytes: 0,
                    total_bytes: 0,
                    bytes_per_sec: 0,
                    verified: false,
                    error: None,
                })
                .collect(),
            log: Vec::new(),
            error: None,
            finished: false,
        }
    }

    fn log(&mut self, source: &str, line: impl AsRef<str>) {
        let t = self.started.elapsed().as_secs();
        self.log.push(format!(
            "{:02}:{:02}  {source:<6} {}",
            t / 60,
            t % 60,
            line.as_ref()
        ));
        if self.log.len() > LOG_LINES {
            self.log.drain(..self.log.len() - LOG_LINES);
        }
    }

    fn drive(&mut self, target: &str) -> Option<&mut DriveProgress> {
        self.drives.iter_mut().find(|d| d.target == target)
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Build(b) => match b {
                BuildEvent::Step {
                    index,
                    total,
                    label,
                } => {
                    self.step = index;
                    self.steps = total;
                    self.step_percent = None;
                    self.log("build", &label);
                    self.step_label = label;
                }
                BuildEvent::Progress { percent } => {
                    let pct = percent.min(100);
                    self.step_percent = Some(pct);
                    if self.direct
                        && let Some(d) = self.drives.first_mut()
                    {
                        d.state = DriveState::Writing;
                        d.done_bytes = u64::from(pct);
                        d.total_bytes = 100;
                    }
                }
                BuildEvent::Log { line } => {
                    // Before the build's own steps (the builder VM getting ready, which can
                    // take minutes), its progress lines say what is going on.
                    if self.steps == 0
                        && let Some(label) = early_label(&line)
                    {
                        self.step_label = label;
                    }
                    self.log("build", line)
                }
                BuildEvent::Done { image, size_bytes } => {
                    self.image_bytes = Some(size_bytes);
                    self.step = self.steps;
                    self.log(
                        "build",
                        format!("image ready: {image} ({})", human_bytes(size_bytes)),
                    );
                }
                BuildEvent::Error { message } => self.fail(message),
            },
            Event::Helper(h) => self.apply_helper(h),
            Event::Download {
                name,
                done_bytes,
                total_bytes,
                bytes_per_sec,
            } => {
                if self.download.is_none() {
                    self.log("fetch", format!("downloading {name}"));
                }
                self.download = Some((name, done_bytes, total_bytes, bytes_per_sec));
            }
            Event::Note(line) => self.log("hitch", line),
            Event::Failed(message) => self.fail(message),
            Event::Finished => {
                let failed = self.drives.iter().filter(|d| d.error.is_some()).count();
                if failed > 0 && self.error.is_none() {
                    self.error = Some(format!("{failed} of {} drives failed", self.drives.len()));
                }
                self.finished = self.error.is_none();
                self.ended = Some(Instant::now());
            }
        }
    }

    fn apply_helper(&mut self, h: HelperEvent) {
        match h {
            HelperEvent::Drives { .. } => {}
            HelperEvent::Started {
                target,
                total_bytes,
            } => {
                self.log("write", format!("writing to {target}"));
                if let Some(d) = self.drive(&target) {
                    d.state = DriveState::Writing;
                    d.total_bytes = total_bytes;
                }
            }
            HelperEvent::Progress {
                target,
                phase,
                done_bytes,
                total_bytes,
                bytes_per_sec,
            } => {
                if let Some(d) = self.drive(&target) {
                    d.state = match phase {
                        Phase::Writing => DriveState::Writing,
                        Phase::Verifying => DriveState::Verifying,
                        Phase::Converting => DriveState::Converting,
                    };
                    d.done_bytes = done_bytes;
                    d.total_bytes = total_bytes;
                    d.bytes_per_sec = bytes_per_sec;
                }
            }
            HelperEvent::Finished { target, verified } => {
                self.log(
                    "write",
                    format!(
                        "{target} written{}",
                        if verified { " and checked" } else { "" }
                    ),
                );
                let exact = self.exact;
                if let Some(d) = self.drive(&target) {
                    d.state = if exact {
                        DriveState::Done
                    } else {
                        DriveState::Personalizing
                    };
                    d.verified = verified;
                }
            }
            HelperEvent::Personalized {
                target,
                firstboot_conf,
                fs_uuid,
                fs_uuid_kept,
                ..
            } => {
                let fs = match (fs_uuid, fs_uuid_kept) {
                    (Some(_), _) => ", own filesystem ID".to_string(),
                    (None, Some(why)) => format!(" (filesystem ID shared: {why})"),
                    (None, None) => String::new(),
                };
                self.log(
                    "write",
                    format!(
                        "{target}: new disk IDs{fs}{}",
                        if firstboot_conf {
                            ", first-start settings"
                        } else {
                            ""
                        }
                    ),
                );
                if let Some(d) = self.drive(&target) {
                    d.state = DriveState::Done;
                }
            }
            HelperEvent::Log { line } => self.log("write", line),
            HelperEvent::Added { target, menu } => {
                self.log(
                    "write",
                    format!("{target}: start menu with {}", menu.join(", ")),
                );
                if let Some(d) = self.drive(&target) {
                    d.state = DriveState::Done;
                }
            }
            HelperEvent::Error { target, message } => {
                // One drive failing stays with that drive; the job's error comes at the end.
                if let Some(t) = &target
                    && let Some(d) = self.drive(t)
                {
                    d.state = DriveState::Failed;
                    d.error = Some(message.clone());
                    self.log("error", format!("{t}: {message}"));
                    return;
                }
                if self.drives.iter().any(|d| d.error.is_some()) {
                    // The helper's own summary ("1 of 3 drives failed"): `detail` says more.
                    self.log("error", &message);
                    if self.error.is_none() {
                        self.error = Some(message);
                    }
                    return;
                }
                self.fail(match target {
                    Some(t) => format!("{t}: {message}"),
                    None => message,
                });
            }
        }
    }

    fn fail(&mut self, message: String) {
        self.log("error", &message);
        if self.error.is_none() {
            self.error = Some(message);
        }
    }

    pub fn building(&self) -> bool {
        self.image_bytes.is_none()
    }

    /// Still fetching the ISO: a download started and the build hasn't.
    pub fn downloading(&self) -> bool {
        self.download.is_some() && self.steps == 0 && self.building()
    }

    fn download_fraction(&self) -> f32 {
        match &self.download {
            Some((_, done, total, _)) if *total > 0 => (*done as f32 / *total as f32).min(1.0),
            Some(_) if self.steps > 0 => 1.0,
            _ => 0.0,
        }
    }

    pub fn fraction(&self) -> f32 {
        if self.finished {
            return 1.0;
        }
        let sub = f32::from(self.step_percent.unwrap_or(0)) / 100.0;
        if self.direct {
            let frac = if !self.building() {
                1.0
            } else if self.steps == 6 {
                // Direct Windows To Go: step 3 (DISM /Apply-Image) is ~80% of wall-clock time.
                const BOUNDS: [(f32, f32); 6] = [
                    (0.00, 0.05),
                    (0.05, 0.10),
                    (0.10, 0.90),
                    (0.90, 0.94),
                    (0.94, 0.98),
                    (0.98, 1.00),
                ];
                let idx = (self.step.saturating_sub(1) as usize).min(BOUNDS.len() - 1);
                let (lo, hi) = BOUNDS[idx];
                lo + (hi - lo) * sub
            } else if self.steps == 0 {
                0.0
            } else {
                ((self.step.saturating_sub(1) as f32) + sub) / self.steps as f32
            };
            return frac.clamp(0.0, 1.0);
        }
        let build = if self.building() {
            if self.steps == 0 {
                0.0
            } else {
                ((self.step.saturating_sub(1) as f32) + sub) / self.steps as f32
            }
        } else {
            1.0
        };
        let n = self.drives.len().max(1) as f32;
        let write: f32 = self.drives.iter().map(DriveProgress::fraction).sum::<f32>() / n;
        let rest = BUILD_SHARE * build + (1.0 - BUILD_SHARE) * write;
        if self.download.is_some() {
            DOWNLOAD_SHARE * self.download_fraction() + (1.0 - DOWNLOAD_SHARE) * rest
        } else {
            rest
        }
    }

    pub fn headline(&self) -> &'static str {
        if self.error.is_some() {
            "Something went wrong"
        } else if self.downloading() {
            "Downloading the system"
        } else if self.building() {
            "Building the system"
        } else {
            "Copying to your drives"
        }
    }

    pub fn detail(&self) -> String {
        let failed: Vec<&DriveProgress> =
            self.drives.iter().filter(|d| d.error.is_some()).collect();
        if self.error.is_some() && !failed.is_empty() {
            let why: Vec<String> = failed
                .iter()
                .map(|d| format!("{}: {}", d.model, d.error.as_deref().unwrap_or_default()))
                .collect();
            let ready = self
                .drives
                .iter()
                .filter(|d| d.state == DriveState::Done)
                .count();
            let rest = match ready {
                0 => String::new(),
                1 => " The other drive is ready to use.".into(),
                n if n + failed.len() == self.drives.len() => {
                    " The other drives are ready to use.".into()
                }
                n => format!(" {n} drives are ready to use."),
            };
            return format!("{}.{rest}", why.join(". "));
        }
        if let Some(e) = &self.error {
            return e.clone();
        }
        if self.downloading()
            && let Some((name, done, total, speed)) = &self.download
        {
            let left = if *speed > 0 && total > done {
                let s = (total - done) / speed;
                if s >= 90 {
                    format!(" About {} minutes left.", s.div_ceil(60))
                } else {
                    " Almost there.".into()
                }
            } else {
                String::new()
            };
            return format!(
                "{name} from the official servers: {} of {}.{left}",
                human_bytes(*done),
                if *total > 0 {
                    human_bytes(*total)
                } else {
                    "?".into()
                }
            );
        }
        if self.building() {
            if self.steps > 0 {
                let pct = self
                    .step_percent
                    .map(|p| format!(" ({p}%)"))
                    .unwrap_or_default();
                return format!(
                    "Step {} of {}: {}{pct}. You can keep using your PC.",
                    self.step, self.steps, self.step_label
                );
            }
            if self.step_label != "Starting" {
                return format!("{}…", self.step_label);
            }
            return "Getting ready…".into();
        }
        match self
            .drives
            .iter()
            .filter_map(DriveProgress::seconds_left)
            .max()
        {
            Some(s) if s >= 90 => format!(
                "About {} minutes left. You can keep using your PC.",
                s.div_ceil(60)
            ),
            Some(_) => "Less than two minutes left.".into(),
            None => "You can keep using your PC.".into(),
        }
    }

    pub fn took(&self) -> Duration {
        self.ended.unwrap_or_else(Instant::now) - self.started
    }

    /// A drive writing much slower than the others (or than 15 MB/s), worth a word.
    pub fn slow_drive(&self) -> Option<&DriveProgress> {
        let writing: Vec<&DriveProgress> = self
            .drives
            .iter()
            .filter(|d| d.state == DriveState::Writing && d.bytes_per_sec > 0)
            .collect();
        let best = writing.iter().map(|d| d.bytes_per_sec).max()?;
        writing
            .into_iter()
            .find(|d| d.bytes_per_sec < 15_000_000 || d.bytes_per_sec * 3 < best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::drive;
    use hitch_core::Bus;

    fn progress() -> Progress {
        let a = drive("/dev/sdb", 64, Bus::Usb, false);
        let b = drive("/dev/sdc", 128, Bus::Usb, false);
        Progress::new(&[&a, &b], vec![Some("lab-1".into()), Some("lab-2".into())])
    }

    fn step(i: u32) -> Event {
        Event::Build(BuildEvent::Step {
            index: i,
            total: 10,
            label: format!("step {i}"),
        })
    }

    fn written(target: &str, phase: Phase, done: u64, speed: u64) -> Event {
        Event::Helper(HelperEvent::Progress {
            target: target.into(),
            phase,
            done_bytes: done,
            total_bytes: 1000,
            bytes_per_sec: speed,
        })
    }

    #[test]
    fn a_virtual_disk_shows_its_conversion_as_the_second_half() {
        let mut p = progress();
        p.apply(Event::Build(BuildEvent::Done {
            image: "os.img".into(),
            size_bytes: 1000,
        }));
        let t = "/dev/sdb";
        p.apply(written(t, Phase::Writing, 1000, 50_000_000));
        let d = |p: &Progress| p.drives.iter().find(|d| d.target == t).unwrap().clone();
        assert_eq!(d(&p).fraction(), 0.5);
        p.apply(written(t, Phase::Converting, 400, 50_000_000));
        assert_eq!(d(&p).state_label(), "Converting");
        assert!((d(&p).fraction() - 0.7).abs() < 1e-6);
    }

    #[test]
    fn the_bar_only_moves_forward_through_a_whole_job() {
        let mut p = progress();
        let mut last = p.fraction();
        let mut check = |p: &Progress| {
            assert!(p.fraction() >= last, "{} < {last}", p.fraction());
            last = p.fraction();
        };
        for i in 1..=10 {
            p.apply(step(i));
            check(&p);
        }
        p.apply(Event::Build(BuildEvent::Done {
            image: "os.img".into(),
            size_bytes: 1000,
        }));
        check(&p);
        assert!(!p.building());
        for t in ["/dev/sdb", "/dev/sdc"] {
            p.apply(written(t, Phase::Writing, 500, 50_000_000));
            check(&p);
            p.apply(written(t, Phase::Verifying, 1000, 80_000_000));
            check(&p);
            p.apply(Event::Helper(HelperEvent::Finished {
                target: t.into(),
                verified: true,
            }));
            p.apply(Event::Helper(HelperEvent::Personalized {
                target: t.into(),
                disk_guid: "X".into(),
                firstboot_conf: true,
                fs_uuid: None,
                fs_uuid_kept: None,
            }));
            check(&p);
        }
        p.apply(Event::Finished);
        assert!(p.finished);
        assert_eq!(p.fraction(), 1.0);
        assert_eq!(p.drives[1].state_label(), "Ready · checked");
    }

    #[test]
    fn the_builder_vm_says_what_it_is_doing_before_the_build_steps() {
        let mut p = progress();
        let log = |line: &str| Event::Build(BuildEvent::Log { line: line.into() });
        p.apply(log("$ qemu-system-x86_64 -m 4096"));
        assert_eq!(p.step_label, "Starting");
        p.apply(log(
            "builder VM: installing tools from the copy the app fetched",
        ));
        assert_eq!(
            p.step_label,
            "Installing tools from the copy the app fetched"
        );
        assert!(p.detail().starts_with("Installing tools"), "{}", p.detail());
        p.apply(Event::Build(BuildEvent::Step {
            index: 1,
            total: 6,
            label: "Reading the ISO".into(),
        }));
        p.apply(log("builder VM: building"));
        assert_eq!(p.step_label, "Reading the ISO", "the build's own steps win");
    }

    #[test]
    fn a_failed_drive_does_not_stop_the_others() {
        let mut p = progress();
        p.apply(Event::Build(BuildEvent::Done {
            image: "os.img".into(),
            size_bytes: 1000,
        }));
        p.apply(Event::Helper(HelperEvent::Error {
            target: Some("/dev/sdc".into()),
            message: "could not unmount".into(),
        }));
        // The job goes on: the other drive is still being written.
        assert_eq!(p.drives[1].state, DriveState::Failed);
        assert_eq!(p.headline(), "Copying to your drives");
        p.apply(written("/dev/sdb", Phase::Writing, 1000, 90_000_000));
        p.apply(Event::Helper(HelperEvent::Finished {
            target: "/dev/sdb".into(),
            verified: true,
        }));
        p.apply(Event::Helper(HelperEvent::Personalized {
            target: "/dev/sdb".into(),
            disk_guid: "x".into(),
            firstboot_conf: true,
            fs_uuid: None,
            fs_uuid_kept: None,
        }));
        p.apply(Event::Helper(HelperEvent::Error {
            target: None,
            message: "1 of 2 drives failed".into(),
        }));
        p.apply(Event::Finished);
        assert!(!p.finished);
        assert_eq!(p.headline(), "Something went wrong");
        let model = &p.drives[1].model;
        assert_eq!(
            p.detail(),
            format!("{model}: could not unmount. The other drive is ready to use.")
        );
    }

    #[test]
    fn a_failed_drive_fails_the_job_even_without_a_summary() {
        let mut p = progress();
        p.apply(Event::Helper(HelperEvent::Error {
            target: Some("/dev/sdc".into()),
            message: "could not unmount".into(),
        }));
        p.apply(Event::Finished);
        assert!(!p.finished);
        assert!(p.detail().contains("could not unmount"));
    }

    #[test]
    fn errors_without_a_drive_stop_the_job() {
        let mut p = progress();
        p.apply(Event::Helper(HelperEvent::Error {
            target: None,
            message: "the image is missing".into(),
        }));
        p.apply(Event::Finished);
        assert!(!p.finished);
        assert_eq!(p.detail(), "the image is missing");
    }

    #[test]
    fn slow_drives_are_pointed_out() {
        let mut p = progress();
        p.apply(Event::Build(BuildEvent::Done {
            image: "os.img".into(),
            size_bytes: 1000,
        }));
        p.apply(written("/dev/sdb", Phase::Writing, 100, 90_000_000));
        p.apply(written("/dev/sdc", Phase::Writing, 10, 9_000_000));
        assert_eq!(p.slow_drive().unwrap().target, "/dev/sdc");
    }

    #[test]
    fn downloading_comes_first_and_moves_the_bar() {
        let mut p = progress();
        p.apply(Event::Download {
            name: "x.iso".into(),
            done_bytes: 500,
            total_bytes: 1000,
            bytes_per_sec: 1,
        });
        assert!(p.downloading());
        assert_eq!(p.headline(), "Downloading the system");
        let half = p.fraction();
        assert!((half - DOWNLOAD_SHARE / 2.0).abs() < 1e-6);
        p.apply(step(1));
        assert!(!p.downloading());
        assert!(p.fraction() >= half);
    }

    #[test]
    fn the_log_keeps_the_newest_lines() {
        let mut p = progress();
        for i in 0..(LOG_LINES + 50) {
            p.apply(Event::Note(format!("line {i}")));
        }
        assert_eq!(p.log.len(), LOG_LINES);
        assert!(
            p.log
                .last()
                .unwrap()
                .ends_with(&format!("line {}", LOG_LINES + 49))
        );
    }
}
