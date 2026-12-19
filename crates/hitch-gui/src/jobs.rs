//! Talking to the tools: the drive list from `hitch-helper list`, and an install job that runs
//! `hitch-build` and then `hitch-helper write`, turning their JSON lines into [`Event`]s.
//!
//! `--demo` (or `HITCH_DEMO=1`) swaps both for made-up drives and a simulated job, so the
//! screens can be tried on any PC without touching a disk.

use crate::progress::Event;
use hitch_core::catalog::Family;
use hitch_core::download::{DownloadSpec, IsoFile};
use hitch_core::protocol::{BuildEvent, HelperEvent, Phase};
use hitch_core::{Bus, Drive, DriveId};
use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, Stream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Optional preset local account for Windows To Go (skips Windows OOBE when set).
#[derive(Debug, Clone)]
pub struct WindowsAccount {
    pub username: String,
    pub password: String,
    pub admin: bool,
    pub force_password_change: bool,
}

/// Everything a job needs, decided on the Review screen.
#[derive(Debug, Clone)]
pub struct Job {
    pub demo: bool,
    pub family: Family,
    pub entry_id: String,
    pub iso: Option<PathBuf>,
    /// Where to fetch the ISO when the user chose "Download for me".
    pub download: Option<DownloadSpec>,
    pub work: PathBuf,
    /// (target, rendered firstboot.conf), in the order the drives were picked.
    pub targets: Vec<(String, String)>,
    pub language: hitch_core::lang::Language,
    /// XKB layouts (the language's own unless another keyboard was picked).
    pub keyboard: &'static str,
    /// Write straight to the target drive instead of building a temporary image first.
    pub direct_to_drive: bool,
    /// Optional UEFI firmware boot-menu label when "This PC only" mode is selected.
    pub boot_label: Option<String>,
    /// True when "This PC only" mode is selected (allows major Windows feature upgrades).
    pub this_pc: bool,
    /// Optional 1-based WIM/ESD edition index for Windows To Go.
    pub windows_edition_index: Option<u32>,
    /// Optional computer name for Windows To Go.
    pub windows_hostname: Option<String>,
    /// Optional preset account for Windows To Go (when None, Windows OOBE runs on first boot).
    pub windows_account: Option<WindowsAccount>,
    /// "Copy a disk image": (path, qemu-img format). Every target gets an exact copy; nothing
    /// is built.
    pub copy_image: Option<(PathBuf, &'static str)>,
    /// Keep what is on the (single) drive: the system is added in its free space under this
    /// name in the drive's start menu (`hitch-helper add`), instead of erasing it.
    pub add_name: Option<String>,
    /// With `add_name`: shrink the drive's NTFS partition to make room (`--make-room`).
    pub make_room: bool,
    /// With `add_name`: the space the system gets, in bytes (`--size`); the rest stays free.
    pub add_size: Option<u64>,
}

/// A tool next to our own executable (that's how releases ship them).
/// The tools are console programs: on Windows, start them without a console window flashing
/// up (QEMU, started by the builder, shares that hidden console).
fn no_window(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

fn tool(name: &str) -> PathBuf {
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(&exe)))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(exe))
}

pub async fn list_drives(demo: bool) -> Result<Vec<Drive>, String> {
    if demo {
        return Ok(demo_drives());
    }
    let mut cmd = tokio::process::Command::new(tool("hitch-helper"));
    no_window(&mut cmd);
    let out = cmd
        .arg("list")
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("could not start hitch-helper: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        match HelperEvent::from_line(line) {
            Ok(HelperEvent::Drives { drives }) => return Ok(drives),
            Ok(HelperEvent::Error { message, .. }) => return Err(message),
            _ => {}
        }
    }
    Err(format!(
        "hitch-helper gave no drive list: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

pub fn run(job: Job) -> impl Stream<Item = Event> {
    iced::stream::channel(64, async move |mut tx: mpsc::Sender<Event>| {
        let result = if job.demo {
            demo_job(&job, &mut tx).await
        } else {
            real_job(&job, &mut tx).await
        };
        if let Err(e) = result {
            let _ = tx.send(Event::Failed(e)).await;
        }
        let _ = tx.send(Event::Finished).await;
    })
}

#[cfg(target_os = "linux")]
fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2).map(|u| u == "0"))
        })
        .unwrap_or(false)
}

fn builder_subcommand(family: Family) -> Option<&'static str> {
    match family {
        Family::Casper => Some("ubuntu"),
        Family::DebianLive => Some("debian"),
        Family::FedoraLive => Some("fedora"),
        Family::OpenSuse => Some("opensuse"),
        Family::Arch => Some("arch"),
        Family::Atomic => Some("atomic"),
        Family::NixOs => Some("nixos"),
        Family::Windows => Some("windows"),
    }
}

async fn real_job(job: &Job, tx: &mut mpsc::Sender<Event>) -> Result<(), String> {
    if let Some((path, format)) = &job.copy_image {
        return copy_image_job(job, path, format, tx).await;
    }
    if builder_subcommand(job.family).is_none() {
        return Err(
            "Hitch can build Ubuntu, Linux Mint, Zorin OS, Pop!_OS, Debian, Kali Linux and Fedora so far."
                .into(),
        );
    }
    std::fs::create_dir_all(&job.work).map_err(|e| format!("{}: {e}", job.work.display()))?;
    let downloaded;
    let empty_iso = PathBuf::new();
    let iso = if matches!(job.family, Family::Atomic | Family::NixOs) {
        &empty_iso
    } else {
        match (&job.iso, &job.download) {
            (Some(iso), _) => iso,
            (None, Some(spec)) => {
                downloaded = download(spec, &job.work, tx).await?;
                &downloaded
            }
            (None, None) => {
                return Err("This system can't be downloaded yet: choose \"Use my ISO\".".into());
            }
        }
    };
    // Direct-to-drive: partition and install straight onto the single USB drive
    // (no temporary `os.img` in the working folder).
    if job.direct_to_drive && job.targets.len() == 1 {
        let (target, conf) = &job.targets[0];
        let _ = tx
            .send(Event::Note(format!(
                "installing directly onto {target} (no temp image)"
            )))
            .await;
        build_image(job, iso, Path::new(target), tx).await?;
        let _ = tx
            .send(Event::Helper(HelperEvent::Finished {
                target: target.clone(),
                verified: false,
            }))
            .await;
        if job.family != Family::Windows {
            let conf_path = job.work.join("firstboot-1.conf");
            write_private(&conf_path, conf)?;
            let mut args = vec![
                "personalize".to_string(),
                "--target".into(),
                target.clone(),
                "--firstboot".into(),
                conf_path.display().to_string(),
            ];
            if let Some(label) = &job.boot_label {
                args.extend(["--boot-label".into(), label.clone()]);
            }
            let r = run_tool(&tool("hitch-helper"), &args, true, tx, |line| {
                HelperEvent::from_line(line).ok().map(Event::Helper)
            })
            .await;
            let _ = std::fs::remove_file(&conf_path);
            r?;
        }
        return Ok(());
    }
    let image = job.work.join("os.img");
    let record = job.work.join("os.img.json");
    let builder = tool("hitch-build");
    let key = image_key(
        iso,
        &builder,
        &job.entry_id,
        job.language.locale,
        job.keyboard,
    );
    let earlier = std::fs::read_to_string(&record)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let image_len = std::fs::metadata(&image).map(|m| m.len()).ok();
    if let (Some(key), Some(earlier), Some(len)) = (&key, &earlier, image_len)
        && let Some(age) = reusable(earlier, key, len, unix_now())
    {
        let _ = tx
            .send(Event::Note(format!(
                "using the system built {} from the same ISO and options",
                age_words(age)
            )))
            .await;
        let _ = tx
            .send(Event::Build(BuildEvent::Done {
                image: image.display().to_string(),
                size_bytes: len,
            }))
            .await;
    } else {
        // A build that stops half way must not look reusable.
        let _ = std::fs::remove_file(&record);
        build_image(job, iso, &image, tx).await?;
        if let (Some(key), Ok(meta)) = (key, std::fs::metadata(&image)) {
            let rec = serde_json::json!({ "key": key, "built": unix_now(), "size": meta.len() });
            let _ = std::fs::write(&record, rec.to_string());
        }
    }
    write_all(job, &image, tx).await
}

/// What an image was built from: the ISO, the options, and the builder itself (a changed
/// `hitch-build` builds differently). `None` if any of it can't be read.
fn image_key(
    iso: &Path,
    builder: &Path,
    entry_id: &str,
    lang: &str,
    keyboard: &str,
) -> Option<serde_json::Value> {
    let stamp = |p: &Path| -> Option<(u64, u64)> {
        let m = std::fs::metadata(p).ok()?;
        let t = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some((m.len(), t.as_secs()))
    };
    let (iso_len, iso_time) = stamp(iso)?;
    let (b_len, b_time) = stamp(builder)?;
    let iso = std::fs::canonicalize(iso).ok()?;
    Some(serde_json::json!({
        "iso": iso.display().to_string(),
        "iso_len": iso_len,
        "iso_time": iso_time,
        "entry": entry_id,
        "lang": lang,
        "keyboard": keyboard,
        "builder_len": b_len,
        "builder_time": b_time,
    }))
}

/// Images older than this are built again, so new drives start with recent updates.
const IMAGE_MAX_AGE_S: u64 = 14 * 24 * 3600;

/// How old the earlier image is (seconds), if it was built from the same things, is whole
/// and is recent enough to use again.
fn reusable(
    earlier: &serde_json::Value,
    key: &serde_json::Value,
    len: u64,
    now: u64,
) -> Option<u64> {
    if earlier.get("key")? != key || earlier.get("size")?.as_u64()? != len {
        return None;
    }
    let age = now.checked_sub(earlier.get("built")?.as_u64()?)?;
    (age <= IMAGE_MAX_AGE_S).then_some(age)
}

fn age_words(secs: u64) -> String {
    match secs {
        0..3600 => "less than an hour ago".into(),
        3600..86400 => match secs / 3600 {
            1 => "an hour ago".into(),
            h => format!("{h} hours ago"),
        },
        _ => match secs / 86400 {
            1 => "yesterday".into(),
            d => format!("{d} days ago"),
        },
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn build_image(
    job: &Job,
    iso: &Path,
    image: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<(), String> {
    let builder_cmd = builder_subcommand(job.family).ok_or_else(|| {
        "Hitch can build Ubuntu, Linux Mint, Zorin OS, Pop!_OS, Debian and Kali Linux so far."
            .to_string()
    })?;
    // On Linux (and for Windows To Go on Windows) the builder runs natively; elsewhere in the
    // Alpine Linux builder VM.
    let mut build = if cfg!(target_os = "linux") || job.family == Family::Windows {
        vec![builder_cmd.to_string()]
    } else {
        let _ = tx
            .send(Event::Note(
                "fetching Alpine Linux for the builder VM".into(),
            ))
            .await;
        let offline = offline_dir();
        let alpine = alpine_iso(&offline, &job.work, tx).await?;
        let mut vm = vec![
            "vm".to_string(),
            "--builder".into(),
            builder_cmd.into(),
            "--alpine-iso".into(),
            alpine.display().to_string(),
        ];
        // The VM's tools, fetched here: QEMU's network is slow for many small downloads.
        // Without them (offline, nothing kept) the VM tries Alpine itself.
        match alpine_repo(&offline, &alpine, builder_cmd, tx).await {
            Ok(repo) => vm.extend(["--apk-repo".into(), repo.display().to_string()]),
            Err(e) => {
                let _ = tx
                    .send(Event::Note(format!(
                        "{e}; the builder VM fetches them itself"
                    )))
                    .await;
            }
        }
        vm
    };
    if matches!(job.family, Family::Atomic | Family::NixOs) {
        build.extend([
            "--source".into(),
            job.entry_id.clone(),
            "--out".into(),
            image.display().to_string(),
            "--force".into(),
            "--lang".into(),
            job.language.locale.into(),
            "--keyboard".into(),
            job.keyboard.into(),
        ]);
    } else if job.family == Family::Windows {
        build.extend([
            "--iso".into(),
            iso.display().to_string(),
            "--out".into(),
            image.display().to_string(),
            "--work".into(),
            job.work.display().to_string(),
            "--force".into(),
            "--lang".into(),
            job.language.locale.into(),
        ]);
        if let Some(idx) = job.windows_edition_index {
            build.extend(["--edition-index".into(), idx.to_string()]);
        }
        if job.this_pc {
            build.push("--this-pc".into());
        }
        if let Some(h) = &job.windows_hostname {
            build.extend(["--hostname".into(), h.clone()]);
        }
        if let Some(acc) = &job.windows_account {
            build.extend([
                "--username".into(),
                acc.username.clone(),
                "--password".into(),
                acc.password.clone(),
                "--admin".into(),
                if acc.admin { "true" } else { "false" }.into(),
            ]);
            if acc.force_password_change {
                build.push("--force-password-change".into());
            }
        }
    } else {
        build.extend([
            "--iso".into(),
            iso.display().to_string(),
            "--out".into(),
            image.display().to_string(),
            "--force".into(),
            "--lang".into(),
            job.language.locale.into(),
            "--keyboard".into(),
            job.keyboard.into(),
        ]);
        if job.family == Family::Arch {
            build.extend(["--source".into(), job.entry_id.clone()]);
        }
    }
    let _ = tx
        .send(Event::Note(format!("building from {}", iso.display())))
        .await;
    let builder = tool("hitch-build");
    #[cfg(target_os = "linux")]
    if !is_root() && !job.direct_to_drive {
        match run_tool_once(&builder, &build, false, true, tx, |line| {
            BuildEvent::from_line(line).ok().map(Event::Build)
        })
        .await
        {
            Ok(()) => return Ok(()),
            Err(ToolErr::RootlessUnavailable(reason)) => {
                let _ = tx
                    .send(Event::Note(format!(
                        "{reason}; asking for permission to build as root"
                    )))
                    .await;
                return run_tool(&builder, &build, true, tx, |line| {
                    BuildEvent::from_line(line).ok().map(Event::Build)
                })
                .await;
            }
            Err(ToolErr::Failed(e)) => return Err(e),
        }
    }
    run_tool(&builder, &build, true, tx, |line| {
        BuildEvent::from_line(line).ok().map(Event::Build)
    })
    .await
}

/// Virtual disk files first (no permission needed, nothing to plug in), then the drives.
async fn write_all(job: &Job, image: &Path, tx: &mut mpsc::Sender<Event>) -> Result<(), String> {
    let (virt, real): (Vec<_>, Vec<_>) = job
        .targets
        .iter()
        .cloned()
        .partition(|(t, _)| t.starts_with(hitch_core::drive::VIRTUAL_PREFIX));
    let mut failed = 0;
    for (i, (target, conf)) in virt.iter().enumerate() {
        if let Err(message) = make_virtual_disk(job, image, target, conf, i, tx).await {
            failed += 1;
            let _ = tx
                .send(Event::Helper(HelperEvent::Error {
                    target: Some(target.clone()),
                    message,
                }))
                .await;
        }
    }
    let drives = if real.is_empty() {
        Ok(())
    } else {
        write_drives(job, image, &real, tx).await
    };
    match (drives, failed) {
        (Err(e), _) => Err(e),
        (Ok(()), 0) => Ok(()),
        (Ok(()), n) => Err(format!(
            "{n} of {} virtual disks could not be saved",
            virt.len()
        )),
    }
}

/// Free space on the volume `path` is (or will be) on.
fn free_at(path: &Path) -> Option<u64> {
    let mut p = path;
    while !p.exists() {
        p = p.parent()?;
    }
    fs4::available_space(p).ok()
}

/// " (the drive is full)" when `path`'s volume has next to nothing left: qemu-img reports a
/// full disk as "Invalid argument".
fn disk_full_note(path: &Path) -> &'static str {
    match free_at(path) {
        Some(f) if f < 256 << 20 => " (the drive is full)",
        _ => "",
    }
}

/// Whether `a` and `b` (or the folders they will be in) are on the same volume.
fn same_volume(a: &Path, b: &Path) -> bool {
    let existing = |p: &Path| {
        let mut p = p.to_path_buf();
        while !p.exists() {
            if !p.pop() {
                break;
            }
        }
        p
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &Path| std::fs::metadata(existing(p)).ok().map(|m| m.dev());
        dev(a).is_some() && dev(a) == dev(b)
    }
    #[cfg(not(unix))]
    {
        // Drive letters (or \\server\share).
        let root = |p: &Path| {
            std::fs::canonicalize(existing(p)).ok().and_then(|c| {
                c.components()
                    .next()
                    .map(|x| x.as_os_str().to_ascii_lowercase())
            })
        };
        root(a).is_some() && root(a) == root(b)
    }
}

/// Fail early, in words, when `out` (and the raw copy at `scratch`, if any) won't fit: the
/// file would otherwise grow until the disk is full, and qemu-img only says "Invalid
/// argument". `need` is the system's size, the most a virtual disk of it can take.
fn check_room(out: &Path, scratch: Option<&Path>, need: u64) -> Result<(), String> {
    use hitch_core::drive::human_bytes;
    let place = |p: &Path| {
        p.parent()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| p.display().to_string())
    };
    let Some(free) = free_at(out) else {
        return Ok(());
    };
    let both = scratch.is_some_and(|s| same_volume(s, out));
    let want = if both { need * 2 } else { need };
    if free < want {
        return Err(format!(
            "{} has {} free, and {} needs up to {}{}. Free some space there or save it on another drive.",
            place(out),
            human_bytes(free),
            out.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            human_bytes(want),
            if both {
                " (with its temporary copy)"
            } else {
                ""
            }
        ));
    }
    if let Some(s) = scratch.filter(|_| !both)
        && let Some(f) = free_at(s)
        && f < need
    {
        return Err(format!(
            "The work folder ({}) has {} free; making {} needs {} there for a while.",
            s.parent()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
            human_bytes(f),
            out.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            human_bytes(need)
        ));
    }
    Ok(())
}

/// "Copy a disk image": virtual disk targets are converted straight from the image; drives get
/// a raw copy (the image itself when it is raw, else one made in the work folder), written
/// exactly as it is.
async fn copy_image_job(
    job: &Job,
    image: &Path,
    format: &'static str,
    tx: &mut mpsc::Sender<Event>,
) -> Result<(), String> {
    std::fs::create_dir_all(&job.work).map_err(|e| format!("{}: {e}", job.work.display()))?;
    let (virt, real): (Vec<_>, Vec<_>) = job
        .targets
        .iter()
        .cloned()
        .partition(|(t, _)| t.starts_with(hitch_core::drive::VIRTUAL_PREFIX));
    let steps = u32::from(!real.is_empty() && format != "raw") + u32::from(!virt.is_empty());
    let mut step = 0;
    let mut failed = 0;
    if !virt.is_empty() {
        step += 1;
        let _ = tx
            .send(Event::Build(BuildEvent::Step {
                index: step,
                total: steps,
                label: "Saving the virtual disks".into(),
            }))
            .await;
    }
    for (target, _) in &virt {
        let out = PathBuf::from(target.trim_start_matches(hitch_core::drive::VIRTUAL_PREFIX));
        let to = hitch_core::drive::virtual_format(&out.display().to_string()).unwrap_or("raw");
        let len = std::fs::metadata(image).map(|m| m.len()).unwrap_or(0);
        let _ = tx
            .send(Event::Helper(HelperEvent::Started {
                target: target.clone(),
                total_bytes: len,
            }))
            .await;
        let converted = match check_room(&out, None, len) {
            Ok(()) => qemu_img_convert(image, format, &out, to, Report::Drive(target), tx).await,
            Err(e) => Err(e),
        };
        match converted {
            Ok(()) => {
                let _ = tx
                    .send(Event::Helper(HelperEvent::Finished {
                        target: target.clone(),
                        verified: false,
                    }))
                    .await;
            }
            Err(message) => {
                failed += 1;
                let _ = tx
                    .send(Event::Helper(HelperEvent::Error {
                        target: Some(target.clone()),
                        message,
                    }))
                    .await;
            }
        }
    }
    let mut drives = Ok(());
    if !real.is_empty() {
        let raw = if format == "raw" {
            image.to_path_buf()
        } else {
            step += 1;
            let _ = tx
                .send(Event::Build(BuildEvent::Step {
                    index: step,
                    total: steps,
                    label: format!("Reading the {} image", format.to_ascii_uppercase()),
                }))
                .await;
            let raw = job.work.join("copy.img");
            qemu_img_convert(image, format, &raw, "raw", Report::Build, tx).await?;
            raw
        };
        drives = write_drives(job, &raw, &real, tx).await;
        if raw != image {
            let _ = std::fs::remove_file(&raw);
        }
    }
    match (drives, failed) {
        (Err(e), _) => Err(e),
        (Ok(()), 0) => Ok(()),
        (Ok(()), n) => Err(format!(
            "{n} of {} virtual disks could not be saved",
            virt.len()
        )),
    }
}

/// `qemu-img convert` from `src` (format `from`) to `dst` (format `to`); with `step`, its
/// progress (`-p`) is shown as that build step's.
/// Where [`qemu_img_convert`] reports its progress.
#[derive(Clone, Copy)]
enum Report<'a> {
    /// As the build step's percentage.
    Build,
    /// As this target's "Converting" half of its bar.
    Drive(&'a str),
}

async fn qemu_img_convert(
    src: &Path,
    from: &str,
    dst: &Path,
    to: &str,
    report: Report<'_>,
    tx: &mut mpsc::Sender<Event>,
) -> Result<(), String> {
    use tokio::io::AsyncReadExt;
    let len = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    let t0 = std::time::Instant::now();
    if src == dst {
        return Err(format!("{} is the image itself", dst.display()));
    }
    let mut cmd = tokio::process::Command::new(qemu_img());
    cmd.args(["convert", "-p", "-f", from, "-O", to]);
    if to == "vhdx" || to == "vpc" {
        cmd.args(["-o", "subformat=dynamic"]);
    }
    cmd.arg(src)
        .arg(dst)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "qemu-img is needed for this format. Install it (Debian/Ubuntu: qemu-utils, Fedora: qemu-img, Arch: qemu-img), or use a raw .img".to_string()
        } else {
            format!("running qemu-img: {e}")
        }
    })?;
    // `-p` prints "    (12.34/100%)" lines ended by carriage returns.
    let mut out = child.stdout.take().expect("piped");
    let mut buf = [0u8; 512];
    let mut line = String::new();
    let mut last = None;
    loop {
        let n = out.read(&mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        for c in String::from_utf8_lossy(&buf[..n]).chars() {
            if c != '\r' && c != '\n' {
                line.push(c);
                continue;
            }
            let pct = line
                .trim()
                .trim_start_matches('(')
                .split('/')
                .next()
                .and_then(|p| p.trim().parse::<f32>().ok());
            line.clear();
            let Some(p) = pct.map(|p| p.clamp(0.0, 100.0) as u8) else {
                continue;
            };
            if last == Some(p) {
                continue;
            }
            last = Some(p);
            let event = match report {
                Report::Build => Event::Build(BuildEvent::Progress { percent: p }),
                Report::Drive(target) => {
                    let done = len / 100 * p as u64;
                    let secs = t0.elapsed().as_secs_f64().max(0.001);
                    Event::Helper(HelperEvent::Progress {
                        target: target.into(),
                        phase: Phase::Converting,
                        done_bytes: done,
                        total_bytes: len,
                        bytes_per_sec: (done as f64 / secs) as u64,
                    })
                }
            };
            let _ = tx.send(event).await;
        }
    }
    let o = child.wait_with_output().await.map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        let full = disk_full_note(dst);
        let _ = std::fs::remove_file(dst);
        Err(format!(
            "qemu-img could not write {}: {}{full}",
            dst.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// The disk size inside an image (`virtual-size`), and `qemu-img`'s name for its format,
/// from the file's extension. Raw files need no `qemu-img`.
pub async fn inspect_image(path: PathBuf) -> Result<crate::model::DiskImage, String> {
    let format = hitch_core::drive::virtual_format(&path.display().to_string())
        .ok_or("Hitch copies .img, .raw, .vhdx, .vhd, .qcow2, .vmdk and .vdi images.")?;
    let size_bytes = if format == "raw" {
        std::fs::metadata(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len()
    } else {
        let mut cmd = tokio::process::Command::new(qemu_img());
        cmd.args(["info", "--output=json", "-f", format]).arg(&path);
        no_window(&mut cmd);
        let o = cmd.output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "qemu-img is needed to read this format. Install it (Debian/Ubuntu: qemu-utils, Fedora: qemu-img, Arch: qemu-img), or use a raw .img".to_string()
            } else {
                format!("running qemu-img: {e}")
            }
        })?;
        if !o.status.success() {
            return Err(format!(
                "{} is not a {} image Hitch can read: {}",
                path.display(),
                format.to_ascii_uppercase(),
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        let v: serde_json::Value =
            serde_json::from_slice(&o.stdout).map_err(|e| format!("qemu-img info: {e}"))?;
        v["virtual-size"]
            .as_u64()
            .ok_or("qemu-img did not say how big the disk is")?
    };
    if size_bytes == 0 {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(crate::model::DiskImage {
        path,
        format,
        size_bytes,
    })
}

/// `qemu-img` next to the app (Windows releases bundle it with QEMU), else on the PATH.
fn qemu_img() -> PathBuf {
    let exe = format!("qemu-img{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("qemu").join(&exe)))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(exe))
}

/// One virtual disk: copy the image (grown to the disk's size), give it its own IDs and
/// first-start settings with the helper (an image file needs no permission), then convert it
/// to the file's format. Reports like a drive, so the progress screen shows it as one.
async fn make_virtual_disk(
    job: &Job,
    image: &Path,
    target: &str,
    conf: &str,
    n: usize,
    tx: &mut mpsc::Sender<Event>,
) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let out = PathBuf::from(target.trim_start_matches(hitch_core::drive::VIRTUAL_PREFIX));
    let format = hitch_core::drive::virtual_format(&out.display().to_string())
        .ok_or_else(|| format!("{} is not a virtual disk format Hitch knows", out.display()))?;
    let len = std::fs::metadata(image)
        .map_err(|e| format!("reading {}: {e}", image.display()))?
        .len();
    let disk_len = crate::model::VIRTUAL_DISK_BYTES.max(len);
    // Raw images are written in place; other formats go through a raw copy in the work folder.
    let raw = if format == "raw" {
        out.clone()
    } else {
        job.work.join(format!("vdisk-{}.img", n + 1))
    };
    check_room(&out, (format != "raw").then_some(raw.as_path()), len)?;
    let _ = tx
        .send(Event::Helper(HelperEvent::Started {
            target: target.into(),
            total_bytes: len,
        }))
        .await;
    let copied: Result<(), String> = async {
        let mut src = tokio::fs::File::open(image)
            .await
            .map_err(|e| format!("opening {}: {e}", image.display()))?;
        let mut dst = tokio::fs::File::create(&raw)
            .await
            .map_err(|e| format!("creating {}: {e}", raw.display()))?;
        let mut buf = vec![0u8; 4 << 20];
        let (mut done, t0, mut last) = (0u64, std::time::Instant::now(), 0u64);
        loop {
            let k = src.read(&mut buf).await.map_err(|e| e.to_string())?;
            if k == 0 {
                break;
            }
            dst.write_all(&buf[..k]).await.map_err(|e| e.to_string())?;
            done += k as u64;
            if done - last >= 64 << 20 || done == len {
                last = done;
                let secs = t0.elapsed().as_secs_f64().max(0.001);
                let _ = tx
                    .send(Event::Helper(HelperEvent::Progress {
                        target: target.into(),
                        phase: Phase::Writing,
                        done_bytes: done,
                        total_bytes: len,
                        bytes_per_sec: (done as f64 / secs) as u64,
                    }))
                    .await;
            }
        }
        dst.set_len(disk_len).await.map_err(|e| e.to_string())?;
        dst.flush().await.map_err(|e| e.to_string())
    }
    .await;
    let fail = |e: String, raw: &Path| {
        if format != "raw" {
            let _ = std::fs::remove_file(raw);
        }
        e
    };
    copied.map_err(|e| fail(e, &raw))?;

    // Its own disk IDs, filesystem ID and first-start settings, from the helper.
    let conf_path = job.work.join(format!("firstboot-vdisk-{}.conf", n + 1));
    write_private(&conf_path, conf)?;
    let personalized = std::sync::Mutex::new(None);
    let args = vec![
        "personalize".to_string(),
        "--image-file".into(),
        raw.display().to_string(),
        "--firstboot".into(),
        conf_path.display().to_string(),
    ];
    let r = run_tool(&tool("hitch-helper"), &args, false, tx, |line| {
        match HelperEvent::from_line(line).ok()? {
            HelperEvent::Personalized {
                disk_guid,
                firstboot_conf,
                fs_uuid,
                fs_uuid_kept,
                ..
            } => {
                // Shown once the file is finished.
                *personalized.lock().unwrap() = Some(HelperEvent::Personalized {
                    target: target.into(),
                    disk_guid,
                    firstboot_conf,
                    fs_uuid,
                    fs_uuid_kept,
                });
                None
            }
            HelperEvent::Error { message, .. } => Some(Event::Note(message)),
            _ => None,
        }
    })
    .await;
    let _ = std::fs::remove_file(&conf_path); // it holds a password hash
    r.map_err(|e| fail(e, &raw))?;

    if format != "raw" {
        let _ = tx
            .send(Event::Note(format!(
                "saving {} as {}",
                out.display(),
                format.to_ascii_uppercase()
            )))
            .await;
        let res = qemu_img_convert(&raw, "raw", &out, format, Report::Drive(target), tx).await;
        let _ = std::fs::remove_file(&raw);
        res?;
    }
    let _ = tx
        .send(Event::Helper(HelperEvent::Finished {
            target: target.into(),
            verified: false,
        }))
        .await;
    if let Some(p) = personalized.into_inner().unwrap() {
        let _ = tx.send(Event::Helper(p)).await;
    }
    Ok(())
}

/// The menu entry's name in the PC's firmware boot menu, for a start menu on an internal drive.
const MENU_BOOT_LABEL: &str = "hitch start menu";

/// `hitch-helper`'s arguments for the drives: `write` (each target with its firstboot.conf,
/// written into the work folder), or `add` for the one drive whose contents stay.
fn helper_args(
    job: &Job,
    image: &Path,
    targets: &[(String, String)],
    fallback: Option<&Path>,
) -> Result<Vec<String>, String> {
    if let Some(name) = &job.add_name {
        // Next to what is on the drive: one drive, the built system added in its free space.
        let [(target, conf)] = targets else {
            return Err("keeping what's on a drive works with one drive at a time".into());
        };
        let path = job.work.join("firstboot-1.conf");
        write_private(&path, conf)?;
        let mut add = vec![
            "add".to_string(),
            "--target".into(),
            target.clone(),
            "--system".into(),
            image.display().to_string(),
            "--firstboot".into(),
            format!("1={}", path.display()),
            "--name".into(),
            format!("1={name}"),
            "--verify".into(),
        ];
        if let Some(dir) = fallback {
            add.extend(["--fallback-loader".into(), dir.display().to_string()]);
        }
        if job.make_room {
            add.push("--make-room".into());
        }
        if let Some(size) = job.add_size {
            add.extend(["--size".into(), format!("1={size}")]);
        }
        if job.boot_label.is_some() {
            // The firmware starts the menu, which starts every system on the drive.
            add.extend(["--boot-label".into(), MENU_BOOT_LABEL.into()]);
        }
        return Ok(add);
    }
    let mut write = vec![
        "write".to_string(),
        "--image".into(),
        image.display().to_string(),
        "--verify".into(),
    ];
    let exact = job.copy_image.is_some();
    if exact {
        write.push("--exact".into());
    } else if let Some(label) = &job.boot_label {
        write.extend(["--boot-label".into(), label.clone()]);
    }
    for (i, (target, conf)) in targets.iter().enumerate() {
        write.extend(["--target".into(), target.clone()]);
        if !exact {
            let path = job.work.join(format!("firstboot-{}.conf", i + 1));
            write_private(&path, conf)?;
            write.extend(["--firstboot".into(), format!("{target}={}", path.display())]);
        }
    }
    Ok(write)
}

async fn write_drives(
    job: &Job,
    image: &Path,
    targets: &[(String, String)],
    tx: &mut mpsc::Sender<Event>,
) -> Result<(), String> {
    let fallback = if job.add_name.is_some() {
        // Only needed when no loader on the drive or in the system can be the start menu;
        // the helper decides. Without it, such a drive is refused in words.
        match fetch_fedora_loader(&job.work).await {
            Ok(dir) => Some(dir),
            Err(e) => {
                let _ = tx
                    .send(Event::Note(format!(
                        "Fedora's start-menu loader could not be fetched ({e}); going on without it"
                    )))
                    .await;
                None
            }
        }
    } else {
        None
    };
    let write = helper_args(job, image, targets, fallback.as_deref())?;
    #[cfg(windows)]
    let r = run_elevated_helper(&write, &job.work, tx).await;
    #[cfg(target_os = "linux")]
    let r = {
        let helper = tool("hitch-helper");
        // `add` reads and writes the whole drive itself: always as root.
        if !is_root() && job.add_name.is_none() {
            match run_tool_once(&helper, &write, false, true, tx, |line| {
                HelperEvent::from_line(line).ok().map(Event::Helper)
            })
            .await
            {
                Ok(()) => Ok(()),
                Err(ToolErr::RootlessUnavailable(reason)) => {
                    let _ = tx
                        .send(Event::Note(format!(
                            "{reason}; asking for permission to write drives as root"
                        )))
                        .await;
                    run_tool(&helper, &write, true, tx, |line| {
                        HelperEvent::from_line(line).ok().map(Event::Helper)
                    })
                    .await
                }
                Err(ToolErr::Failed(e)) => Err(e),
            }
        } else {
            run_tool(&helper, &write, true, tx, |line| {
                HelperEvent::from_line(line).ok().map(Event::Helper)
            })
            .await
        }
    };
    #[cfg(not(any(windows, target_os = "linux")))]
    let r = run_tool(&tool("hitch-helper"), &write, true, tx, |line| {
        HelperEvent::from_line(line).ok().map(Event::Helper)
    })
    .await;
    // The configs hold password hashes: never leave them behind.
    for i in 0..targets.len() {
        let _ = std::fs::remove_file(job.work.join(format!("firstboot-{}.conf", i + 1)));
    }
    r
}

/// Windows: run the helper through the UAC prompt and follow the events it writes to a file.
#[cfg(windows)]
async fn run_elevated_helper(
    args: &[String],
    work: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let events = work.join(format!("helper-events-{stamp}.jsonl"));
    let mut full = vec!["--events".to_string(), events.display().to_string()];
    full.extend(args.iter().cloned());
    let _ = tx
        .send(Event::Note(
            "asking Windows for permission to write the drives".into(),
        ))
        .await;
    let program = tool("hitch-helper");
    let proc = tokio::task::spawn_blocking(move || crate::elevate::start(&program, &full))
        .await
        .map_err(|e| e.to_string())??;

    let mut seen = 0u64;
    let mut pending = String::new();
    let mut reported = false;
    loop {
        let ended = proc.exit_code();
        if let Ok(mut f) = std::fs::File::open(&events) {
            let _ = f.seek(SeekFrom::Start(seen));
            let mut chunk = String::new();
            if let Ok(n) = f.read_to_string(&mut chunk) {
                seen += n as u64;
                pending.push_str(&chunk);
            }
        }
        while let Some(nl) = pending.find('\n') {
            let line: String = pending.drain(..=nl).collect();
            if let Ok(ev) = HelperEvent::from_line(line.trim()) {
                reported |= matches!(ev, HelperEvent::Error { .. });
                let _ = tx.send(Event::Helper(ev)).await;
            }
        }
        if let Some(code) = ended {
            let _ = std::fs::remove_file(&events);
            return match code {
                0 => Ok(()),
                _ if reported => Err(String::new()),
                c => Err(format!("hitch-helper stopped (exit code {c})")),
            };
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("hitch/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

/// Fedora's signed loader (shim + GRUB) for a drive's start menu, unpacked into
/// `work/fedora-loader/` for `hitch-helper add --fallback-loader`: the newest packages of the
/// newest Fedora release whose key Hitch carries, each checked against that key. Fetched again
/// after a day. `None` when it can't be had (offline, say): the helper then decides without it.
pub async fn fetch_fedora_loader(work: &Path) -> Result<PathBuf, String> {
    use hitch_core::fedora_loader as fl;
    let dir = work.join("fedora-loader");
    let fresh = std::fs::metadata(dir.join("grubx64.efi"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(24 * 3600));
    if fresh && dir.join("shimx64.efi").exists() {
        return Ok(dir);
    }
    let http = client()?;
    let mut last = String::from("no Fedora release had both packages");
    'release: for (release, _) in fl::RELEASES {
        let mut files = Vec::new();
        for package in fl::PACKAGES {
            let mut got = None;
            for listing in fl::listing_urls(release, &package) {
                let Some(html) = index_text(&http, &listing).await else {
                    continue;
                };
                let Some(file) = fl::newest_in_listing(&html, package.name) else {
                    continue;
                };
                let url = format!("{listing}{file}");
                let bytes = match http
                    .get(&url)
                    .timeout(Duration::from_secs(300))
                    .send()
                    .await
                    .and_then(|r| r.error_for_status())
                {
                    Ok(r) => match r.bytes().await {
                        Ok(b) => b,
                        Err(e) => {
                            last = format!("{url}: {e}");
                            continue;
                        }
                    },
                    Err(e) => {
                        last = format!("{url}: {e}");
                        continue;
                    }
                };
                match fl::unpack(&file, &bytes, &package) {
                    Ok(f) => {
                        got = Some(f);
                        break;
                    }
                    Err(e) => last = e.to_string(),
                }
            }
            match got {
                Some(f) => files.extend(f),
                None => continue 'release,
            }
        }
        let tmp = work.join("fedora-loader.part");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        for (name, data) in &files {
            std::fs::write(tmp.join(name), data).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&tmp, &dir).map_err(|e| e.to_string())?;
        return Ok(dir);
    }
    Err(last)
}

/// Where the signed catalog is published (by `.github/workflows/catalog.yml`).
const CATALOG_URL: &str = "https://hitch-os.github.io/hitch/catalog.toml";

/// The published catalog, when it is signed by Hitch's key, in this app's format and newer
/// than `serial`: (catalog, text, signature). Anything else, offline included: `None`.
pub async fn fetch_catalog(serial: u64) -> Option<(hitch_core::Catalog, String, String)> {
    let http = client().ok()?;
    let get = async |url: String| -> Option<String> {
        http.get(&url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .text()
            .await
            .ok()
    };
    let text = get(CATALOG_URL.to_string()).await?;
    let sig = get(format!("{CATALOG_URL}.minisig")).await?;
    let cat = hitch_core::Catalog::newer_signed(&text, &sig, crate::RELEASE_KEY, serial).ok()?;
    Some((cat, text, sig))
}

/// Which releases each catalog template offers now: the supported ones from the distros' own
/// lists (endoflife.date where a distro has none), keeping those whose ISO is really there.
/// Offline, a template keeps its `known` releases. Small requests only.
pub async fn discover_releases(
    base: hitch_core::Catalog,
) -> std::collections::HashMap<String, Vec<hitch_core::releases::Release>> {
    use hitch_core::releases::Release;
    use std::collections::HashMap;
    let mut out = HashMap::new();
    let Ok(http) = client() else {
        return out;
    };
    let get_text = async |url: String| -> Option<String> {
        let r = http
            .get(&url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        r.text().await.ok()
    };
    let mut lists: HashMap<String, Option<String>> = HashMap::new();
    for e in &base.entries {
        if let Some(url) = e.releases.as_ref().and_then(|r| r.url.clone())
            && !lists.contains_key(&url)
        {
            let text = get_text(url.clone()).await;
            lists.insert(url, text);
        }
    }
    let today = hitch_core::releases::today();
    let mut probes: Vec<(String, Release, Option<DownloadSpec>)> = Vec::new();
    for e in &base.entries {
        let Some(src) = &e.releases else { continue };
        let listed: Option<Vec<Release>> = src
            .url
            .as_ref()
            .and_then(|u| lists.get(u).cloned().flatten())
            .map(|t| src.parse(&t));
        for r in src.offered(listed.as_deref(), &today) {
            // The release's own download, as the expanded entry would have it.
            let fill = |t: &str| t.replace("{version}", &r.version);
            let probe = e.download.as_ref().map(|d| {
                let mut d = d.clone();
                d.sums = d.sums.as_deref().map(fill);
                d.prefix = fill(&d.prefix);
                d.suffix = fill(&d.suffix);
                d.other_suffixes = d.other_suffixes.iter().map(|x| fill(x)).collect();
                d.mirrors = d.mirrors.iter().map(|x| fill(x)).collect();
                d.pop_api = d.pop_api.as_deref().map(fill);
                d
            });
            probes.push((e.id.clone(), r, probe));
        }
    }
    // Each checksum list or API once (Fedora's releases.json serves every Fedora entry).
    let mut fetches = tokio::task::JoinSet::new();
    let mut asked = std::collections::HashSet::new();
    for (_, _, spec) in &probes {
        if let Some(url) = spec.as_ref().and_then(|s| s.index_url().ok())
            && asked.insert(url.to_string())
        {
            let (http, url) = (http.clone(), url.to_string());
            fetches.spawn(async move {
                let got = index_text(&http, &url).await;
                (url, got)
            });
        }
    }
    let mut indexes: HashMap<String, Option<String>> = HashMap::new();
    while let Some(Ok((url, got))) = fetches.join_next().await {
        indexes.insert(url, got);
    }
    for (id, r, spec) in probes {
        let there = match spec {
            None => true,
            Some(spec) => release_exists(&spec, &indexes),
        };
        let list: &mut Vec<Release> = out.entry(id).or_default();
        if there {
            list.push(r);
        }
    }
    out
}

/// A checksum list or API answer: `Some("")` when it is clearly not there (404), `None` on
/// network trouble.
async fn index_text(http: &reqwest::Client, url: &str) -> Option<String> {
    let r = http
        .get(url)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .ok()?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Some(String::new());
    }
    if !r.status().is_success() {
        return None;
    }
    r.text().await.ok()
}

/// Whether a release's ISO is there: its checksum list (or Pop!_OS's build answer) names one.
/// Only a clear "not there" counts: on network trouble the release stays offered. (The real
/// download checks the list's signature; this only decides what to list.)
fn release_exists(
    spec: &DownloadSpec,
    indexes: &std::collections::HashMap<String, Option<String>>,
) -> bool {
    let Ok(url) = spec.index_url() else {
        return true;
    };
    match indexes.get(url) {
        Some(Some(t)) if t.is_empty() => false,
        Some(Some(t)) => spec.resolve(t).is_ok(),
        _ => true,
    }
}

/// Fetch the ISO named by the distro's checksum list (or API) into `work`, checking its
/// SHA-256. A finished, checked ISO is kept and reused next time.
async fn download(
    spec: &DownloadSpec,
    work: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    let http = client()?;
    let (spec, index, missed) = fetch_index_any(&http, spec).await?;
    for m in missed {
        let _ = tx
            .send(Event::Note(format!("{m}; trying another server")))
            .await;
    }
    let spec = &spec;
    if let Some(k) = &spec.signed_by {
        let _ = tx
            .send(Event::Note(format!(
                "checksum list signed by the distro's key ({k})"
            )))
            .await;
    }
    let iso: IsoFile = spec.resolve(&index).map_err(|e| e.to_string())?;
    fetch_checked(&http, &iso, work, tx).await
}

/// The checksum list from its first address that answers with a good signature ([`fetch_index`]
/// on `spec`, then its mirrors): the spec of that address, the list, and why earlier ones failed.
async fn fetch_index_any(
    http: &reqwest::Client,
    spec: &DownloadSpec,
) -> Result<(DownloadSpec, String, Vec<String>), String> {
    let mut missed = Vec::new();
    for s in std::iter::once(spec.clone()).chain(spec.at_mirrors()) {
        match fetch_index(http, &s).await {
            Ok(text) => return Ok((s, text, missed)),
            Err(e) => missed.push(e),
        }
    }
    Err(missed.join("; "))
}

/// The checksum list (or API answer); a signed list only once its signature checks out.
async fn fetch_index(http: &reqwest::Client, spec: &DownloadSpec) -> Result<String, String> {
    let get = async |url: &str| {
        http.get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("could not reach {url}: {e}"))?
            .bytes()
            .await
            .map_err(|e| e.to_string())
    };
    let index_url = spec.index_url().map_err(|e| e.to_string())?;
    let index = get(index_url).await?;
    if let (Some(key), Some(sig_url)) = (&spec.signed_by, spec.signature_url()) {
        let sig = get(&sig_url).await?;
        hitch_core::download::verify_signature(key, &index, &sig)
            .map_err(|e| format!("{index_url}: {e}. Hitch will not use it."))?;
    }
    String::from_utf8(index.to_vec()).map_err(|_| format!("{index_url} is not text"))
}

/// Where the builder VM's offline copies are kept (Alpine's ISO, its packages).
pub fn offline_dir() -> PathBuf {
    beside_app("offline")
}

/// A folder `name` for files the app keeps (offline copies, update downloads): next to the app
/// when this user can write there (portable folder, a per-user install, most installs outside
/// Program Files), else in the user's app data folder. Never the work folder: that one is for
/// builds, and defaults to the temp folder.
pub fn beside_app(name: &str) -> PathBuf {
    let writable = |d: &Path| {
        let probe = d.join(format!(".hitch-probe-{}", std::process::id()));
        std::fs::create_dir_all(d).is_ok()
            && std::fs::write(&probe, b"").is_ok()
            && std::fs::remove_file(&probe).is_ok()
    };
    if let Some(d) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join(name)))
        // A development build's target folder is not an install.
        .filter(|d| !d.components().any(|c| c.as_os_str() == "target"))
        && writable(&d)
    {
        return d;
    }
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Hitch"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(|d| PathBuf::from(d).join("hitch"))
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/hitch"))
            })
    };
    base.unwrap_or_else(|| std::env::temp_dir().join("hitch"))
        .join(name)
}

/// True when `dir` holds what an offline build needs: Alpine's ISO and its packages.
pub fn offline_ready(dir: &Path) -> bool {
    let Some(name) = std::fs::read_to_string(dir.join("alpine.txt"))
        .ok()
        .and_then(|t| t.lines().next().map(|n| n.trim().to_string()))
    else {
        return false;
    };
    let Some(branch) = hitch_core::alpine::branch(&name) else {
        return false;
    };
    dir.join(&name).is_file()
        && dir
            .join("apk")
            .join(&branch)
            .join("main/x86_64/APKINDEX.tar.gz")
            .is_file()
}

/// The `APKINDEX` text inside an `APKINDEX.tar.gz` (two gzip members, signature then index,
/// together one tar stream).
fn apkindex_text(targz: &[u8]) -> Result<String, String> {
    use std::io::Read;
    let mut tar = Vec::new();
    flate2::read::MultiGzDecoder::new(targz)
        .read_to_end(&mut tar)
        .map_err(|e| format!("reading Alpine's package list: {e}"))?;
    let mut at = 0;
    while at + 512 <= tar.len() {
        let h = &tar[at..at + 512];
        if h.iter().all(|&b| b == 0) {
            break;
        }
        let name = String::from_utf8_lossy(&h[..100])
            .trim_end_matches('\0')
            .to_string();
        let size = usize::from_str_radix(
            String::from_utf8_lossy(&h[124..136]).trim_matches(|c: char| c == '\0' || c == ' '),
            8,
        )
        .map_err(|_| "Alpine's package list is damaged".to_string())?;
        let data = at + 512;
        if data + size > tar.len() {
            break;
        }
        if name == "APKINDEX" {
            return Ok(String::from_utf8_lossy(&tar[data..data + size]).into_owned());
        }
        at = data + size.div_ceil(512) * 512;
    }
    Err("Alpine's package list has no APKINDEX".into())
}

/// The builder VM's tools as a local repository, for `alpine` (the virt ISO, which names the
/// branch): Alpine's signed indexes and the packages the tools need, in
/// `offline/apk/<branch>/<repo>/x86_64/`. Online, the indexes are fetched fresh and missing
/// packages downloaded (four at a time); offline, what is kept is used. Packages no longer
/// listed, and older branches, are removed.
async fn alpine_repo(
    offline: &Path,
    alpine: &Path,
    builder: &str,
    tx: &mut mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    use hitch_core::alpine::{self, REPOS};
    let name = alpine
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let branch = alpine::branch(name).ok_or_else(|| format!("{name} is not Alpine's virt ISO"))?;
    let top = offline.join("apk");
    let root = top.join(&branch);
    let http = client()?;
    let get = async |url: String| -> Result<Vec<u8>, String> {
        let r = http
            .get(&url)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("could not fetch {url}: {e}"))?;
        Ok(r.bytes().await.map_err(|e| e.to_string())?.to_vec())
    };
    let _ = tx
        .send(Event::Build(BuildEvent::Log {
            line: "fetching the builder VM's tools from Alpine".into(),
        }))
        .await;
    let mut packages = Vec::new();
    let mut online = true;
    for r in REPOS {
        let dir = root.join(r).join("x86_64");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let index = dir.join("APKINDEX.tar.gz");
        // A list fetched within the day is current enough; it is signed either way.
        let recent = std::fs::metadata(&index)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(24 * 3600));
        let fresh = if online && !recent {
            match get(alpine::url(&branch, r, "APKINDEX.tar.gz")).await {
                Ok(b) => Some(b),
                Err(e) => {
                    online = false;
                    let _ = tx.send(Event::Note(e)).await;
                    None
                }
            }
        } else {
            None
        };
        let bytes = match fresh {
            Some(b) => {
                let part = dir.join("APKINDEX.tar.gz.part");
                std::fs::write(&part, &b).map_err(|e| e.to_string())?;
                std::fs::rename(&part, &index).map_err(|e| e.to_string())?;
                b
            }
            None => std::fs::read(&index).map_err(|_| {
                "Alpine's package list could not be fetched and no copy is kept".to_string()
            })?,
        };
        packages.extend(alpine::parse_index(&apkindex_text(&bytes)?, r));
    }
    let needed = alpine::resolve(&packages, &alpine::packages_for(builder), alpine::BASE)?;
    // Kept: what any builder needs (podman stays for the next Atomic or NixOS build).
    let all: Vec<&str> = alpine::GUEST_PACKAGES
        .iter()
        .chain(alpine::CONTAINER_PACKAGES)
        .copied()
        .collect();
    let keep = alpine::resolve(&packages, &all, alpine::BASE).unwrap_or_else(|_| needed.clone());
    let missing: Vec<_> = needed
        .iter()
        .filter(|p| {
            let f = root.join(&p.repo).join("x86_64").join(p.file_name());
            std::fs::metadata(&f).map(|m| m.len() == 0).unwrap_or(true)
        })
        .cloned()
        .collect();
    if !missing.is_empty() {
        if !online {
            return Err(format!(
                "{} of the builder VM's tools are not kept, and Alpine can't be reached",
                missing.len()
            ));
        }
        let _ = tx
            .send(Event::Build(BuildEvent::Log {
                line: format!("fetching {} of the builder VM's tools", missing.len()),
            }))
            .await;
        let mut set = tokio::task::JoinSet::new();
        let mut pending = missing.into_iter();
        let mut failed = None;
        loop {
            while set.len() < 4
                && let Some(p) = pending.next()
            {
                let http = http.clone();
                let file = root.join(&p.repo).join("x86_64").join(p.file_name());
                let url = alpine::url(&branch, &p.repo, &p.file_name());
                set.spawn(async move {
                    for attempt in 0..3 {
                        let got = async {
                            http.get(&url)
                                .timeout(Duration::from_secs(300))
                                .send()
                                .await
                                .and_then(|r| r.error_for_status())?
                                .bytes()
                                .await
                        }
                        .await;
                        match got {
                            Ok(b) => {
                                let part = file.with_extension("apk.part");
                                std::fs::write(&part, &b).map_err(|e| e.to_string())?;
                                return std::fs::rename(&part, &file).map_err(|e| e.to_string());
                            }
                            Err(e) if attempt == 2 => {
                                return Err(format!("could not fetch {url}: {e}"));
                            }
                            Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
                        }
                    }
                    Ok(())
                });
            }
            match set.join_next().await {
                Some(Ok(Err(e))) => failed = Some(e),
                Some(_) => {}
                None => break,
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
    }
    // Only what these tools need stays, and only this branch.
    for r in REPOS {
        let dir = root.join(r).join("x86_64");
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n != "APKINDEX.tar.gz" && !keep.iter().any(|p| p.repo == *r && p.file_name() == n) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    for e in std::fs::read_dir(&top).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy() != branch.as_str() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    Ok(root)
}

/// Alpine's virt ISO for the builder VM, from Alpine's own server, checked like a distro ISO
/// and kept in `offline`. Offline, the one kept before (its name, URL and SHA-256 saved in
/// `alpine.txt`) is checked again and used. One downloaded into `work` by an older version
/// moves over.
async fn alpine_iso(
    offline: &Path,
    work: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    let http = client()?;
    let url = hitch_core::download::ALPINE_RELEASES;
    let saved = offline.join("alpine.txt");
    std::fs::create_dir_all(offline).map_err(|e| format!("{}: {e}", offline.display()))?;
    let listed = async {
        let yaml = http
            .get(url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("could not reach {url}: {e}"))?
            .text()
            .await
            .map_err(|e| e.to_string())?;
        hitch_core::download::alpine_virt(&yaml)
            .ok_or_else(|| "Alpine's release list names no virt ISO".to_string())
    }
    .await;
    let iso = match listed {
        Ok(iso) => {
            let _ = std::fs::write(
                &saved,
                format!("{}\n{}\n{}\n", iso.name, iso.url, iso.sha256),
            );
            iso
        }
        Err(e) => {
            let text = std::fs::read_to_string(&saved).unwrap_or_default();
            let mut l = text.lines().map(str::trim);
            match (l.next(), l.next(), l.next()) {
                (Some(name), Some(u), Some(sha))
                    if !name.is_empty()
                        && !name.contains(['/', '\\'])
                        && offline.join(name).is_file() =>
                {
                    let _ = tx
                        .send(Event::Note(format!(
                            "{e}; using the copy of Alpine kept for offline builds"
                        )))
                        .await;
                    IsoFile {
                        name: name.into(),
                        url: u.into(),
                        sha256: sha.into(),
                        torrent: None,
                    }
                }
                _ => {
                    return Err(format!(
                        "{e}. Building on Windows needs Alpine Linux for the builder VM, and no copy is kept yet: connect once (or use \"Get ready for offline use\")."
                    ));
                }
            }
        }
    };
    let old = work.join(&iso.name);
    let new = offline.join(&iso.name);
    if !new.exists() && old.is_file() && std::fs::rename(&old, &new).is_err() {
        let _ = std::fs::copy(&old, &new);
    }
    let path = fetch_checked(&http, &iso, offline, tx).await?;
    // Older Alpine releases are no longer needed, and the work folder keeps none at all (older
    // versions downloaded them there, one per release, and never removed them).
    for (dir, keep) in [(offline, Some(iso.name.as_str())), (work, None)] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("alpine-virt-")
                && (n.ends_with(".iso") || n.ends_with(".iso.part"))
                && Some(n.as_str()) != keep
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(path)
}

/// "Get ready for offline use": Alpine's ISO and the builder VM's tools, fetched now and kept
/// in [`offline_dir`], so later Windows builds need no network (beyond the distro's ISO,
/// which can be a file). Returns where they are.
pub async fn prepare_offline(work: PathBuf) -> Result<PathBuf, String> {
    let offline = offline_dir();
    let (mut tx, mut rx) = mpsc::channel(64);
    // Nothing shows these steps' notes: keep the channel drained.
    let drain = tokio::spawn(async move {
        use iced::futures::StreamExt;
        while rx.next().await.is_some() {}
    });
    let res = async {
        let alpine = alpine_iso(&offline, &work, &mut tx).await?;
        // Offline builds read an ISO: the container tools (Atomic, NixOS) aren't needed.
        alpine_repo(&offline, &alpine, "ubuntu", &mut tx).await
    }
    .await;
    drop(tx);
    let _ = drain.await;
    res?;
    if offline_ready(&offline) {
        Ok(offline)
    } else {
        Err("the copies were not kept".into())
    }
}

/// Download `iso` into `work` (or reuse a matching earlier download), checking its SHA-256.
async fn fetch_checked(
    http: &reqwest::Client,
    iso: &IsoFile,
    work: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    let path = work.join(&iso.name);
    let _ = tx
        .send(Event::Note(match &iso.torrent {
            Some(t) => format!("ISO: {} over BitTorrent ({})", iso.name, t.url),
            None => format!("ISO: {} from {}", iso.name, iso.url),
        }))
        .await;

    if path.exists() {
        let _ = tx
            .send(Event::Note("checking the ISO downloaded earlier".into()))
            .await;
        let p = path.clone();
        let hash = tokio::task::spawn_blocking(move || sha256_file(&p))
            .await
            .map_err(|e| e.to_string())??;
        if hash == iso.sha256 {
            let _ = tx.send(Event::Note("it matches; using it".into())).await;
            return Ok(path);
        }
        let _ = std::fs::remove_file(&path);
    }

    if let Some(t) = &iso.torrent {
        return fetch_torrent(http, iso, t, work, tx).await;
    }

    let part = work.join(format!("{}.part", iso.name));
    let get = async |url: &str| {
        http.get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("could not download {url}: {e}"))
    };
    let mut resp = match get(&iso.url).await {
        Ok(r) => r,
        // The mirror the distro's redirector picked may not have the file yet: the distro's
        // own server then.
        Err(e) => match hitch_core::download::master_url(&iso.url) {
            Some(master) => {
                let _ = tx.send(Event::Note(format!("{e}; trying {master}"))).await;
                get(&master).await?
            }
            None => return Err(e),
        },
    };
    let total = resp.content_length().unwrap_or(0);
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| format!("{}: {e}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let started = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => return Err(format!("the download stopped: {e}")),
        };
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("{}: {e}", part.display()))?;
        done += chunk.len() as u64;
        if last.elapsed() >= Duration::from_millis(250) {
            last = std::time::Instant::now();
            let secs = started.elapsed().as_secs_f64().max(0.1);
            let _ = tx
                .send(Event::Download {
                    name: iso.name.clone(),
                    done_bytes: done,
                    total_bytes: total,
                    bytes_per_sec: (done as f64 / secs) as u64,
                })
                .await;
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    let hash = format!("{:x}", hasher.finalize());
    if hash != iso.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "the downloaded ISO doesn't match its published checksum, so it was thrown away \
             (expected {}, got {hash})",
            iso.sha256
        ));
    }
    std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
    let _ = tx
        .send(Event::Download {
            name: iso.name.clone(),
            done_bytes: done,
            total_bytes: done,
            bytes_per_sec: 0,
        })
        .await;
    let _ = tx
        .send(Event::Note(
            "download checked against its published SHA-256".into(),
        ))
        .await;
    Ok(path)
}

/// No new piece for this long while connected: nobody is sharing the ISO right now.
const TORRENT_STALL: Duration = Duration::from_secs(180);

/// Fetch `iso` over BitTorrent (for ISOs the distro hands out no other way). The `.torrent`
/// must match the SHA-256 in the distro's signed checksum list, and the finished ISO its own.
/// Pieces go back to other downloaders while it runs (that is how BitTorrent works); nothing is
/// shared once the ISO is complete. A half-done download in `work/torrent/` is picked up again.
async fn fetch_torrent(
    http: &reqwest::Client,
    iso: &IsoFile,
    t: &hitch_core::download::TorrentFile,
    work: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    use librqbit::{DhtSessionConfig, Session, SessionOptions};
    use sha2::{Digest, Sha256};
    let bytes = http
        .get(&t.url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("could not fetch {}: {e}", t.url))?
        .bytes()
        .await
        .map_err(|e| format!("could not fetch {}: {e}", t.url))?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    if hash != t.sha256 {
        return Err(format!(
            "{} doesn't match the distro's signed checksum list, so Hitch will not use it",
            t.url
        ));
    }
    let _ = tx
        .send(Event::Note(
            "torrent file checked against the signed checksum list; looking for people sharing the ISO (BitTorrent)"
                .into(),
        ))
        .await;
    let dir = work.join("torrent");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let session = Session::new_with_opts(
        dir.clone(),
        SessionOptions {
            // Nothing kept between runs outside the work folder.
            dht: Some(DhtSessionConfig {
                persistence: None,
                ..Default::default()
            }),
            persistence: None,
            ..Default::default()
        },
    )
    .await
    .map_err(|e| format!("could not start BitTorrent: {e:#}"))?;
    let got = torrent_into(&session, bytes, &iso.name, &dir, tx).await;
    session.stop().await;
    let file = got?;

    let p = file.clone();
    let hash = tokio::task::spawn_blocking(move || sha256_file(&p))
        .await
        .map_err(|e| e.to_string())??;
    if hash != iso.sha256 {
        let _ = std::fs::remove_file(&file);
        return Err(format!(
            "the downloaded ISO doesn't match its published checksum, so it was thrown away \
             (expected {}, got {hash})",
            iso.sha256
        ));
    }
    let path = work.join(&iso.name);
    std::fs::rename(&file, &path).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = tx
        .send(Event::Note(
            "download checked against its published SHA-256".into(),
        ))
        .await;
    Ok(path)
}

/// Run one torrent in `session` until its single file `name` is complete in `dir`.
async fn torrent_into(
    session: &std::sync::Arc<librqbit::Session>,
    bytes: bytes::Bytes,
    name: &str,
    dir: &Path,
    tx: &mut mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, TorrentStatsState};
    let handle = match session
        .add_torrent(
            AddTorrent::TorrentFileBytes(bytes),
            Some(AddTorrentOptions {
                // A half-done file from last time is checked and continued.
                overwrite: true,
                ..Default::default()
            }),
        )
        .await
        .map_err(|e| format!("the torrent could not be started: {e:#}"))?
    {
        AddTorrentResponse::Added(_, h) | AddTorrentResponse::AlreadyManaged(_, h) => h,
        AddTorrentResponse::ListOnly(_) => return Err("the torrent could not be started".into()),
    };
    let file = dir.join(name);
    let single = handle
        .with_metadata(|m| {
            m.file_infos.len() == 1 && m.file_infos[0].relative_filename == Path::new(name)
        })
        .unwrap_or(false);
    if !single {
        let _ = session.delete(handle.id().into(), false).await;
        return Err(format!("the torrent does not hold just {name}"));
    }
    let mut last_done = u64::MAX;
    let mut moved = std::time::Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let st = handle.stats();
        if let Some(e) = &st.error {
            let _ = session.delete(handle.id().into(), false).await;
            return Err(format!("the torrent download stopped: {e}"));
        }
        let live = matches!(st.state, TorrentStatsState::Live);
        let _ = tx
            .send(Event::Download {
                name: name.to_string(),
                done_bytes: st.progress_bytes,
                total_bytes: st.total_bytes,
                bytes_per_sec: st.live.as_ref().map_or(0, |l| l.download_speed.as_bytes()),
            })
            .await;
        if st.finished {
            break;
        }
        if st.progress_bytes != last_done || !live {
            last_done = st.progress_bytes;
            moved = std::time::Instant::now();
        } else if moved.elapsed() >= TORRENT_STALL {
            let _ = session.delete(handle.id().into(), false).await;
            return Err(format!(
                "nobody is sharing {name} right now (no progress for {} minutes). What is \
                 downloaded so far is kept: try again later, or get the ISO yourself and choose \
                 \"Use my ISO\".",
                TORRENT_STALL.as_secs() / 60
            ));
        }
    }
    // Stop sharing and let go of the file before it is checked and moved.
    session
        .delete(handle.id().into(), false)
        .await
        .map_err(|e| format!("the torrent could not be stopped: {e:#}"))?;
    Ok(file)
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    use std::io::Write;
    o.open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Matches `hitch_builder::rootless::UNAVAILABLE_EXIT`.
#[cfg(target_os = "linux")]
const ROOTLESS_UNAVAILABLE_EXIT: i32 = 42;

enum ToolErr {
    #[cfg(target_os = "linux")]
    RootlessUnavailable(String),
    Failed(String),
}

/// The tools as root can start them. An AppImage's files sit in a FUSE mount that only the
/// user who started it can open, so pkexec (root) could not even start them: they are
/// copied, with `hitch-setup` (which `hitch-build` puts on the drives), into a folder of the
/// user's own that root can read. Elsewhere the path is used as it is.
#[cfg(target_os = "linux")]
fn stage_for_root(program: &Path) -> Result<PathBuf, String> {
    let Some(appdir) = std::env::var_os("APPDIR").map(PathBuf::from) else {
        return Ok(program.to_path_buf());
    };
    if std::env::var_os("APPIMAGE").is_none() || !program.starts_with(&appdir) {
        return Ok(program.to_path_buf());
    }
    stage_tools(program, &staging_dir()).map_err(|e| {
        format!(
            "could not prepare {} to run as root: {e}",
            program.display()
        )
    })
}

#[cfg(target_os = "linux")]
fn staging_dir() -> PathBuf {
    // The user's runtime folder (tmpfs, only theirs), else their cache.
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("hitch-tools")
}

/// Copies `program` and the Hitch tools beside it into `dir` (only the user's), returning the
/// copy of `program`.
#[cfg(target_os = "linux")]
fn stage_tools(program: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let from = program.parent().unwrap_or(Path::new("."));
    let name = program
        .file_name()
        .ok_or_else(|| std::io::Error::other("no file name"))?;
    for tool in ["hitch-build", "hitch-helper", "hitch-setup"] {
        let src = from.join(tool);
        if src.is_file() {
            let dst = dir.join(tool);
            // A new file each time (never one already there), then made executable.
            let tmp = dir.join(format!(".{tool}.part"));
            let _ = std::fs::remove_file(&tmp);
            std::fs::copy(&src, &tmp)?;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700))?;
            std::fs::rename(&tmp, &dst)?;
        }
    }
    let staged = dir.join(name);
    if !staged.is_file() {
        std::fs::copy(program, &staged)?;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(staged)
}

/// Run a tool (through pkexec when `elevate` is set on Linux and we are not root),
/// forwarding each stdout line it prints.
async fn run_tool(
    program: &Path,
    args: &[String],
    elevate: bool,
    tx: &mut mpsc::Sender<Event>,
    parse: impl Fn(&str) -> Option<Event>,
) -> Result<(), String> {
    match run_tool_once(program, args, elevate, false, tx, parse).await {
        Ok(()) => Ok(()),
        Err(ToolErr::Failed(e)) => Err(e),
        #[cfg(target_os = "linux")]
        Err(ToolErr::RootlessUnavailable(e)) => Err(e),
    }
}

async fn run_tool_once(
    program: &Path,
    args: &[String],
    elevate: bool,
    allow_rootless_fallback: bool,
    tx: &mut mpsc::Sender<Event>,
    parse: impl Fn(&str) -> Option<Event>,
) -> Result<(), ToolErr> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut cmd;
    #[cfg(target_os = "linux")]
    {
        if !elevate || is_root() {
            cmd = tokio::process::Command::new(program);
        } else {
            let staged = stage_for_root(program).map_err(ToolErr::Failed)?;
            cmd = tokio::process::Command::new("pkexec");
            cmd.arg(staged);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (elevate, allow_rootless_fallback);
        cmd = tokio::process::Command::new(program);
    }
    no_window(&mut cmd);
    let mut child = cmd
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ToolErr::Failed(format!("could not start {}: {e}", program.display())))?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let err_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut tail = Vec::new();
        while let Ok(Some(l)) = lines.next_line().await {
            tail.push(l);
            if tail.len() > 20 {
                tail.remove(0);
            }
        }
        tail.join("\n")
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut reported = false;
    let mut held_unavailable: Option<Event> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(ev) = parse(&line) {
            if allow_rootless_fallback {
                let is_unavailable = match &ev {
                    Event::Build(BuildEvent::Error { message }) => {
                        message.starts_with("rootless build unavailable:")
                    }
                    Event::Helper(HelperEvent::Error { message, .. }) => {
                        message.starts_with("udisks2 unavailable:")
                    }
                    _ => false,
                };
                if is_unavailable {
                    held_unavailable = Some(ev);
                    continue;
                }
            }
            reported |= matches!(
                ev,
                Event::Build(BuildEvent::Error { .. }) | Event::Helper(HelperEvent::Error { .. })
            );
            let _ = tx.send(ev).await;
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| ToolErr::Failed(e.to_string()))?;
    let tail = err_task.await.unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if allow_rootless_fallback && status.code() == Some(ROOTLESS_UNAVAILABLE_EXIT) {
        let reason = match held_unavailable {
            Some(Event::Build(BuildEvent::Error { message }))
            | Some(Event::Helper(HelperEvent::Error { message, .. })) => message,
            _ => "unprivileged mode unavailable".into(),
        };
        return Err(ToolErr::RootlessUnavailable(reason));
    }
    if let Some(ev) = held_unavailable {
        let _ = tx.send(ev).await;
        return Err(ToolErr::Failed(String::new()));
    }
    if reported {
        Err(ToolErr::Failed(String::new())) // the tool already said what went wrong
    } else if elevate && status.code() == Some(126) {
        // pkexec: the password prompt was dismissed or the account may not do this.
        Err(ToolErr::Failed(
            "Permission to change drives was not given.".into(),
        ))
    } else if elevate && status.code() == Some(127) {
        // pkexec: no authentication agent, or the program could not be run as root.
        Err(ToolErr::Failed(format!(
            "Could not get permission to change drives (no password prompt could be shown, or \
             the tool could not be started as root){}",
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        )))
    } else {
        Err(ToolErr::Failed(format!(
            "{} stopped ({status}){}",
            program.file_name().unwrap_or_default().to_string_lossy(),
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        )))
    }
}

pub fn demo_drives() -> Vec<Drive> {
    let d = |id: &str, model: &str, gb: u64, bus: Bus, system: bool, warnings: &[&str]| Drive {
        id: DriveId(id.into()),
        model: model.into(),
        size_bytes: gb * 1_000_000_000,
        bus,
        removable: bus == Bus::Usb,
        is_system_disk: system,
        mountpoints: vec![],
        warnings: warnings.iter().map(|w| w.to_string()).collect(),
        layout: None,
    };
    // A drive with files and room left: "Keep what's on the drive" is offered for it.
    let mut t7 = d(
        "/dev/sdc",
        "Samsung T7",
        500,
        Bus::Usb,
        false,
        &["Contains Windows or NTFS data"],
    );
    t7.layout = Some(hitch_core::Layout {
        table: hitch_core::PartitionTable::Gpt,
        largest_free_bytes: 99_000_000_000,
        shrinkable_bytes: 400_000_000_000,
        shrinkable_used_bytes: Some(180_000_000_000),
        shrinkable_fs: Some("ntfs".into()),
    });
    vec![
        d("/dev/sdb", "SanDisk Extreme", 128, Bus::Usb, false, &[]),
        t7,
        d(
            "/dev/sdd",
            "Kingston DataTraveler",
            64,
            Bus::Usb,
            false,
            &[],
        ),
        d("/dev/sde", "Generic Flash Disk", 8, Bus::Usb, false, &[]),
        d(
            "/dev/nvme1n1",
            "WD Blue SN580",
            1000,
            Bus::Nvme,
            false,
            &["Contains data"],
        ),
        d(
            "/dev/nvme0n1",
            "Samsung 990 Pro",
            2000,
            Bus::Nvme,
            true,
            &[],
        ),
    ]
}

/// A made-up job with the real event sequence, a few seconds per stage.
async fn demo_job(job: &Job, tx: &mut mpsc::Sender<Event>) -> Result<(), String> {
    let tick = || tokio::time::sleep(Duration::from_millis(120));
    let _ = tx
        .send(Event::Note(
            "demo: nothing is downloaded, built or written".into(),
        ))
        .await;
    if job.iso.is_none() {
        let total: u64 = 6_200_000_000;
        for i in 1..=25u64 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = tx
                .send(Event::Download {
                    name: "ubuntu-26.04.1-desktop-amd64.iso".into(),
                    done_bytes: total * i / 25,
                    total_bytes: total,
                    bytes_per_sec: 38_000_000,
                })
                .await;
        }
    }
    let steps = [
        "Reading the ISO",
        "Opening the system layers",
        "Creating the disk image",
        "Copying the system",
        "Removing the live session",
        "Setting up for any PC",
        "Installing packages from the ISO",
        "Building the initramfs",
        "Installing the bootloader",
        "Adding the first-boot service",
        "Finishing the image",
    ];
    for (i, label) in steps.iter().enumerate() {
        let _ = tx
            .send(Event::Build(BuildEvent::Step {
                index: i as u32 + 1,
                total: steps.len() as u32,
                label: label.to_string(),
            }))
            .await;
        for _ in 0..4 {
            tick().await;
        }
    }
    let total: u64 = 6_100_000_000;
    let _ = tx
        .send(Event::Build(BuildEvent::Done {
            image: job.work.join("os.img").display().to_string(),
            size_bytes: total,
        }))
        .await;
    // Drives write in parallel at different speeds; the last one is a slow stick.
    let speeds: Vec<u64> = (0..job.targets.len())
        .map(|i| {
            if i == 2 {
                9_000_000
            } else {
                60_000_000 + 25_000_000 * i as u64
            }
        })
        .collect();
    for (t, _) in &job.targets {
        let _ = tx
            .send(Event::Helper(HelperEvent::Started {
                target: t.clone(),
                total_bytes: total,
            }))
            .await;
    }
    let mut done = vec![0u64; job.targets.len()];
    let mut phase = vec![Phase::Writing; job.targets.len()];
    let mut finished = vec![false; job.targets.len()];
    while finished.iter().any(|f| !f) {
        tick().await;
        for i in 0..job.targets.len() {
            if finished[i] {
                continue;
            }
            let t = job.targets[i].0.clone();
            // 120 ms of simulated time is ~10 s of real writing.
            done[i] = (done[i] + speeds[i] * 10).min(total);
            let _ = tx
                .send(Event::Helper(HelperEvent::Progress {
                    target: t.clone(),
                    phase: phase[i],
                    done_bytes: done[i],
                    total_bytes: total,
                    bytes_per_sec: speeds[i],
                }))
                .await;
            if done[i] == total {
                if phase[i] == Phase::Writing {
                    phase[i] = Phase::Verifying;
                    done[i] = 0;
                } else {
                    finished[i] = true;
                    let _ = tx
                        .send(Event::Helper(HelperEvent::Finished {
                            target: t.clone(),
                            verified: true,
                        }))
                        .await;
                    let _ = tx
                        .send(Event::Helper(HelperEvent::Personalized {
                            target: t,
                            disk_guid: "00000000-0000-4000-8000-000000000000".into(),
                            firstboot_conf: true,
                            fs_uuid: None,
                            fs_uuid_kept: None,
                        }))
                        .await;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn tools_are_copied_out_of_an_appimage_for_root() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("hitch-stage-{}", std::process::id()));
        let app = base.join("mount/usr/bin");
        std::fs::create_dir_all(&app).unwrap();
        for t in ["hitch-build", "hitch-helper", "hitch-setup"] {
            std::fs::write(app.join(t), t).unwrap();
        }
        let dir = base.join("run/hitch-tools");
        let staged = stage_tools(&app.join("hitch-build"), &dir).unwrap();
        assert_eq!(staged, dir.join("hitch-build"));
        assert_eq!(std::fs::read_to_string(&staged).unwrap(), "hitch-build");
        // hitch-build finds hitch-setup beside itself.
        assert_eq!(
            std::fs::read_to_string(dir.join("hitch-setup")).unwrap(),
            "hitch-setup"
        );
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&staged), 0o700);
        // A second run replaces the copies with the current tools.
        std::fs::write(app.join("hitch-build"), "newer").unwrap();
        stage_tools(&app.join("hitch-build"), &dir).unwrap();
        assert_eq!(std::fs::read_to_string(&staged).unwrap(), "newer");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn an_image_is_used_again_only_when_everything_matches() {
        let dir = std::env::temp_dir().join(format!("hitch-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (iso, builder) = (dir.join("a.iso"), dir.join("hitch-build"));
        std::fs::write(&iso, b"iso").unwrap();
        std::fs::write(&builder, b"builder").unwrap();
        let key = image_key(&iso, &builder, "ubuntu", "de_DE", "de").unwrap();
        let now = 1_000_000_000;
        let rec = serde_json::json!({ "key": key, "built": now - 7200, "size": 42 });
        assert_eq!(reusable(&rec, &key, 42, now), Some(7200));
        // Another size (an interrupted copy), other options, another builder, too old.
        assert_eq!(reusable(&rec, &key, 41, now), None);
        let other = image_key(&iso, &builder, "ubuntu", "de_DE", "ch").unwrap();
        assert_eq!(reusable(&rec, &other, 42, now), None);
        std::fs::write(&builder, b"a newer builder").unwrap();
        let rebuilt = image_key(&iso, &builder, "ubuntu", "de_DE", "de").unwrap();
        assert_eq!(reusable(&rec, &rebuilt, 42, now), None);
        assert_eq!(reusable(&rec, &key, 42, now + IMAGE_MAX_AGE_S), None);
        // A record from the future (clock changed) is not trusted either.
        assert_eq!(reusable(&rec, &key, 42, now - 8000), None);
        assert_eq!(reusable(&serde_json::json!({}), &key, 42, now), None);
        assert!(image_key(&dir.join("missing.iso"), &builder, "ubuntu", "en_US", "us").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn builder_subcommand_maps_supported_families() {
        assert_eq!(builder_subcommand(Family::Casper), Some("ubuntu"));
        assert_eq!(builder_subcommand(Family::DebianLive), Some("debian"));
        assert_eq!(builder_subcommand(Family::FedoraLive), Some("fedora"));
        assert_eq!(builder_subcommand(Family::OpenSuse), Some("opensuse"));
        assert_eq!(builder_subcommand(Family::Arch), Some("arch"));
        assert_eq!(builder_subcommand(Family::Atomic), Some("atomic"));
        assert_eq!(builder_subcommand(Family::Windows), Some("windows"));
        assert_eq!(builder_subcommand(Family::NixOs), Some("nixos"));
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(age_words(60), "less than an hour ago");
        assert_eq!(age_words(3700), "an hour ago");
        assert_eq!(age_words(5 * 3600), "5 hours ago");
        assert_eq!(age_words(90_000), "yesterday");
        assert_eq!(age_words(3 * 86400), "3 days ago");
    }

    /// "Copy a disk image" to virtual disks, end to end with a real `qemu-img` (on the PATH):
    /// a qcow2 with known bytes goes to a raw, a VHDX and a qcow2 target, and each one reads
    /// back as the same disk. `cargo test -p hitch-gui copy_image_to_virtual -- --ignored`.
    #[tokio::test]
    #[ignore = "needs qemu-img"]
    async fn copy_image_to_virtual_disks() {
        use iced::futures::StreamExt;
        let dir = std::env::temp_dir().join(format!("hitch-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A raw disk with a pattern, made into the qcow2 the user would pick.
        let raw = dir.join("src.img");
        let data: Vec<u8> = (0..(4u32 << 20)).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&raw, &data).unwrap();
        let src = dir.join("lab.qcow2");
        let st = std::process::Command::new(qemu_img())
            .args(["convert", "-f", "raw", "-O", "qcow2"])
            .arg(&raw)
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let img = inspect_image(src.clone()).await.unwrap();
        assert_eq!((img.format, img.size_bytes), ("qcow2", 4 << 20));
        let outs = ["out.img", "out.vhdx", "out.qcow2"].map(|n| dir.join(n));
        let job = Job {
            demo: false,
            family: Family::Casper,
            entry_id: String::new(),
            iso: None,
            download: None,
            work: dir.join("work"),
            targets: outs
                .iter()
                .map(|p| (format!("vdisk:{}", p.display()), String::new()))
                .collect(),
            language: hitch_core::lang::LANGUAGES[0],
            keyboard: "us",
            direct_to_drive: false,
            boot_label: None,
            this_pc: false,
            windows_edition_index: None,
            windows_hostname: None,
            windows_account: None,
            copy_image: Some((src.clone(), img.format)),
            add_name: None,
            make_room: false,
            add_size: None,
        };
        let mut events = std::pin::pin!(run(job));
        let mut finished = 0;
        while let Some(ev) = events.next().await {
            match ev {
                Event::Helper(HelperEvent::Finished { .. }) => finished += 1,
                Event::Helper(HelperEvent::Error { message, .. }) => panic!("{message}"),
                Event::Failed(e) => panic!("{e}"),
                _ => {}
            }
        }
        assert_eq!(finished, 3);
        for out in &outs {
            let back = dir.join("back.img");
            let fmt = hitch_core::drive::virtual_format(&out.display().to_string()).unwrap();
            let st = std::process::Command::new(qemu_img())
                .args(["convert", "-f", fmt, "-O", "raw"])
                .arg(out)
                .arg(&back)
                .status()
                .unwrap();
            assert!(st.success());
            assert!(
                std::fs::read(&back).unwrap() == data,
                "{} differs",
                out.display()
            );
            std::fs::remove_file(&back).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeping_a_drive_asks_the_helper_to_add_once() {
        let dir = std::env::temp_dir().join(format!("hitch-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut job = Job {
            demo: false,
            family: Family::Casper,
            entry_id: "ubuntu".into(),
            iso: None,
            download: None,
            work: dir.clone(),
            targets: vec![],
            language: hitch_core::lang::LANGUAGES[0],
            keyboard: "us",
            direct_to_drive: false,
            boot_label: Some("Ubuntu (Hitch)".into()),
            this_pc: true,
            windows_edition_index: None,
            windows_hostname: None,
            windows_account: None,
            copy_image: None,
            add_name: Some("Ubuntu 26.04".into()),
            make_room: true,
            add_size: Some(30_000_000_000),
        };
        let targets = [("/dev/sdb".to_string(), "hostname=a\n".to_string())];
        let img = Path::new("os.img");
        let a = helper_args(&job, img, &targets, Some(Path::new("fl"))).unwrap();
        let count = |f: &str| a.iter().filter(|x| *x == f).count();
        assert_eq!(a[0], "add");
        for (flag, n) in [
            ("--target", 1),
            ("--system", 1),
            ("--firstboot", 1),
            ("--name", 1),
            ("--make-room", 1),
            ("--size", 1),
            ("--fallback-loader", 1),
            ("--boot-label", 1),
            ("--image", 0),
        ] {
            assert_eq!(count(flag), n, "{flag} in {a:?}");
        }
        let after = |f: &str| a[a.iter().position(|x| x == f).unwrap() + 1].clone();
        assert_eq!(after("--target"), "/dev/sdb");
        assert!(after("--firstboot").starts_with("1="));
        assert_eq!(after("--size"), "1=30000000000");
        assert_eq!(after("--boot-label"), MENU_BOOT_LABEL);
        assert_eq!(
            std::fs::read_to_string(dir.join("firstboot-1.conf")).unwrap(),
            "hostname=a\n"
        );
        // Two drives can't be kept at once; a plain write names each drive with its own conf.
        let two = [targets[0].clone(), ("/dev/sdc".into(), "x".into())];
        assert!(helper_args(&job, img, &two, None).is_err());
        job.add_name = None;
        let w = helper_args(&job, img, &two, None).unwrap();
        assert_eq!(w[0], "write");
        assert_eq!(w.iter().filter(|x| *x == "--target").count(), 2);
        assert!(w.iter().any(|x| x.starts_with("/dev/sdc=")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The builder VM's tools from Alpine's real servers into a local repository; then again,
    /// with everything kept, fetching nothing. `HITCH_ALPINE_ISO` names the Alpine release
    /// (only the name is used); `HITCH_OFFLINE_OUT` keeps the result (the boot test's
    /// vm-offline mode uses it). `cargo test -p hitch-gui alpine_tools -- --ignored`.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn alpine_tools_are_fetched_into_a_local_repository() {
        use iced::futures::StreamExt;
        let iso = PathBuf::from(
            std::env::var("HITCH_ALPINE_ISO").unwrap_or("alpine-virt-3.25.1-x86_64.iso".into()),
        );
        let out = std::env::var_os("HITCH_OFFLINE_OUT").map(PathBuf::from);
        let dir = out.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!("hitch-alpine-{}", std::process::id()))
        });
        for round in 0..2 {
            let (mut tx, rx) = mpsc::channel(256);
            let t0 = std::time::Instant::now();
            let builder = std::env::var("HITCH_VM_BUILDER").unwrap_or_else(|_| "ubuntu".into());
            let repo = alpine_repo(&dir, &iso, &builder, &mut tx).await.unwrap();
            drop(tx);
            let notes: Vec<Event> = rx.collect().await;
            let fetched = notes.iter().any(|e| {
                matches!(e, Event::Build(BuildEvent::Log { line }) if line.starts_with("fetching ") && line.ends_with("tools"))
            });
            let n = std::fs::read_dir(repo.join("main/x86_64")).unwrap().count();
            eprintln!(
                "round {round}: {n} files in {:?}, fetched packages: {fetched}",
                t0.elapsed()
            );
            assert!(n > 10);
            assert_eq!(fetched, round == 0, "the second round fetches no packages");
        }
        if out.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_index_is_found_in_its_two_gzip_members() {
        use std::io::Write;
        let tar_entry = |name: &str, data: &[u8]| {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            let size = format!("{:011o}\0", data.len());
            h[124..136].copy_from_slice(size.as_bytes());
            let mut v = h.to_vec();
            v.extend_from_slice(data);
            v.resize(512 + data.len().div_ceil(512) * 512, 0);
            v
        };
        let gz = |b: &[u8]| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(b).unwrap();
            e.finish().unwrap()
        };
        let mut file = gz(&tar_entry(".SIGN.RSA.alpine.rsa.pub", b"sig"));
        let mut second = tar_entry("DESCRIPTION", b"v3.25");
        second.extend(tar_entry("APKINDEX", b"P:zstd\nV:1.5.7-r2\n"));
        second.extend([0u8; 1024]);
        file.extend(gz(&second));
        assert_eq!(apkindex_text(&file).unwrap(), "P:zstd\nV:1.5.7-r2\n");
        assert!(apkindex_text(&gz(&tar_entry("DESCRIPTION", b"x"))).is_err());
    }

    #[test]
    fn a_virtual_disk_that_cannot_fit_is_refused_before_writing() {
        let dir = std::env::temp_dir();
        let free = free_at(&dir).expect("free space");
        let out = dir.join("hitch-room-test").join("big.vhd");
        assert!(check_room(&out, None, 1 << 20).is_ok());
        let e = check_room(&out, None, free + (1 << 40)).unwrap_err();
        assert!(e.contains("free") && e.contains("big.vhd"), "{e}");
        // Its temporary copy on the same volume counts too.
        assert!(same_volume(&out, &dir.join("work").join("x.img")));
        let e = check_room(&out, Some(&dir.join("x.img")), free / 2 + (1 << 30)).unwrap_err();
        assert!(e.contains("temporary copy"), "{e}");
    }

    #[tokio::test]
    async fn a_raw_image_is_read_without_qemu_img() {
        let dir = std::env::temp_dir().join(format!("hitch-img-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("disk.img");
        std::fs::File::create(&p).unwrap().set_len(3 << 20).unwrap();
        let img = inspect_image(p.clone()).await.unwrap();
        assert_eq!((img.format, img.size_bytes), ("raw", 3 << 20));
        let empty = dir.join("empty.raw");
        std::fs::File::create(&empty).unwrap();
        assert!(inspect_image(empty).await.is_err());
        assert!(inspect_image(dir.join("x.iso")).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fedora's start-menu loader from Fedora's servers, each package checked against its key.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn fedoras_loader_is_fetched_and_checked() {
        let work = std::env::temp_dir().join(format!("hitch-fl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let dir = fetch_fedora_loader(&work).await.unwrap();
        for f in ["shimx64.efi", "grubx64.efi", "mmx64.efi"] {
            let data = std::fs::read(dir.join(f)).unwrap();
            assert!(data.starts_with(b"MZ") && data.len() > 100_000, "{f}");
        }
        // Fetched once a day: the second call uses the folder.
        let again = fetch_fedora_loader(&work).await.unwrap();
        assert_eq!(again, dir);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// `cargo test -p hitch-gui -- --ignored`: the published catalog is signed by Hitch's key
    /// and at least as new as the built-in one.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn the_published_catalog_is_signed_and_current() {
        let bundled = hitch_core::Catalog::from_toml(crate::CATALOG).unwrap();
        let (cat, _, _) = fetch_catalog(bundled.serial - 1)
            .await
            .expect("catalog.toml and its signature are published and check out");
        assert!(cat.serial >= bundled.serial);
        assert!(!cat.entries.is_empty());
    }

    /// `cargo test -p hitch-gui kali_live_over_bittorrent -- --ignored --nocapture`: Kali's Live
    /// ISO (about 4 GB) really downloads over BitTorrent and passes its checks. Work folder:
    /// `HITCH_TORRENT_WORK` (default `target/torrent-test`); a finished ISO there is reused.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "downloads about 4 GB"]
    async fn kali_live_over_bittorrent() {
        use iced::futures::StreamExt;
        let cat = hitch_core::Catalog::from_toml(crate::CATALOG).unwrap();
        let spec = cat.get("kali-linux").unwrap().download.clone().unwrap();
        assert!(spec.torrent);
        let work = std::env::var_os("HITCH_TORRENT_WORK").map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/torrent-test"),
            PathBuf::from,
        );
        std::fs::create_dir_all(&work).unwrap();
        let (mut tx, mut rx) = mpsc::channel(64);
        let printer = tokio::spawn(async move {
            let mut last = std::time::Instant::now() - Duration::from_secs(60);
            while let Some(ev) = rx.next().await {
                match ev {
                    Event::Download {
                        done_bytes,
                        total_bytes,
                        bytes_per_sec,
                        ..
                    } => {
                        if last.elapsed() >= Duration::from_secs(15) || done_bytes == total_bytes {
                            last = std::time::Instant::now();
                            println!(
                                "{} / {} MiB, {} KiB/s",
                                done_bytes >> 20,
                                total_bytes >> 20,
                                bytes_per_sec >> 10
                            );
                        }
                    }
                    Event::Note(n) => println!("note: {n}"),
                    _ => {}
                }
            }
        });
        let iso = download(&spec, &work, &mut tx).await.unwrap();
        drop(tx);
        printer.await.unwrap();
        println!("got {}", iso.display());
        assert!(iso.exists());
        assert!(!work.join("torrent").exists());
    }

    /// The first address of a list can't be reached: the mirror's copy is used, signature and all.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn an_unreachable_list_falls_back_to_its_mirror() {
        let cat = hitch_core::Catalog::from_toml(crate::CATALOG).unwrap();
        let mut spec = cat
            .get("linuxmint-cinnamon")
            .unwrap()
            .download
            .clone()
            .unwrap();
        let fill = |t: &str| t.replace("{version}", "22.3");
        spec.prefix = fill(&spec.prefix);
        spec.mirrors = spec.mirrors.iter().map(|m| fill(m)).collect();
        spec.sums = Some("https://unreachable.invalid/stable/22.3/sha256sum.txt".into());
        let http = client().unwrap();
        let (used, text, missed) = fetch_index_any(&http, &spec).await.unwrap();
        assert_eq!(missed.len(), 1, "{missed:?}");
        let iso = used.resolve(&text).unwrap();
        assert!(
            iso.url.starts_with("https://mirrors.edge.kernel.org/"),
            "{}",
            iso.url
        );
        println!("{} ({})", iso.url, missed[0]);
    }

    /// `cargo test -p hitch-gui -- --ignored`: every catalog download resolves against the
    /// distros' real servers (fetches only the small checksum lists and APIs).
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn catalog_downloads_resolve_online() {
        let base = hitch_core::Catalog::from_toml(crate::CATALOG).unwrap();
        // Every release the distros list as supported, as the app would offer them.
        let found = discover_releases(base.clone()).await;
        for (id, rels) in &found {
            let v: Vec<String> = rels.iter().map(|r| r.label()).collect();
            println!("releases of {id}: {}", v.join(", "));
        }
        let cat = base.expand(&found);
        let http = client().unwrap();
        for e in &cat.entries {
            let Some(spec) = &e.download else { continue };
            // Runners lose a connection now and then: three tries, as for the HEAD below.
            let mut tries = 0;
            let (used, text) = loop {
                tries += 1;
                match fetch_index_any(&http, spec).await {
                    Ok((s, t, missed)) => {
                        for m in missed {
                            println!("{}: {m}; used {}", e.id, s.index_url().unwrap());
                        }
                        break (s, t);
                    }
                    Err(err) if tries < 3 => {
                        println!("{}: {err}; trying again", e.id);
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    Err(err) => panic!("{}: {err}", e.id),
                }
            };
            let iso = used
                .resolve(&text)
                .unwrap_or_else(|err| panic!("{}: {err}", e.id));
            // Every other address serves the same signed list (only reported: a mirror may lag).
            for m in spec.at_mirrors() {
                match fetch_index(&http, &m)
                    .await
                    .and_then(|t| m.resolve(&t).map_err(|x| x.to_string()))
                {
                    Ok(other) if other.sha256 == iso.sha256 => {}
                    Ok(other) => {
                        println!("{}: mirror lists {} for {}", e.id, other.sha256, other.name)
                    }
                    Err(err) => println!("{}: mirror {}: {err}", e.id, m.index_url().unwrap()),
                }
            }
            // A torrent-only ISO: the .torrent must be there instead.
            let url = iso.torrent.as_ref().map_or(&iso.url, |t| &t.url);
            // Mirrors drop a connection now and then: three tries.
            let mut tries = 0;
            let head = loop {
                tries += 1;
                match http.head(url).send().await {
                    // As the download does: a mirror without the file -> the distro's server.
                    Ok(r)
                        if !r.status().is_success()
                            && let Some(m) = hitch_core::download::master_url(url) =>
                    {
                        println!("{}: {url} {}; trying {m}", e.id, r.status());
                        break http.head(&m).send().await.unwrap();
                    }
                    Ok(r) => break r,
                    Err(err) if tries < 3 => {
                        println!("{}: {err}; trying again", e.id);
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    Err(err) => panic!("{}: {url}: {err}", e.id),
                }
            };
            assert!(
                head.status().is_success(),
                "{}: {} {}",
                e.id,
                url,
                head.status()
            );
            println!("{}: {} ({})", e.id, url, head.content_length().unwrap_or(0));
        }
    }
}
