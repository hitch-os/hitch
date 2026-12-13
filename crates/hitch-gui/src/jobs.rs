//! Talking to the tools: the drive list from `hitch-helper list`, and an install job that runs
//! `hitch-build` and then `hitch-helper write`, turning their JSON lines into [`Event`]s.
//!
//! `--demo` (or `HITCH_DEMO=1`) swaps both for made-up drives and a simulated job, so the
//! screens can be tried on any PC without touching a disk.

use crate::progress::Event;
use hitch_core::catalog::Family;
use hitch_core::protocol::{BuildEvent, HelperEvent, Phase};
use hitch_core::{Bus, Drive, DriveId};
use iced::futures::channel::mpsc;
use iced::futures::{SinkExt, Stream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Everything a job needs, decided on the Review screen.
#[derive(Debug, Clone)]
pub struct Job {
    pub demo: bool,
    pub family: Family,
    pub iso: Option<PathBuf>,
    pub work: PathBuf,
    /// (target, rendered firstboot.conf), in the order the drives were picked.
    pub targets: Vec<(String, String)>,
}

/// A tool next to our own executable (that's how releases ship them).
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
    let out = tokio::process::Command::new(tool("hitch-helper"))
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

async fn real_job(job: &Job, tx: &mut mpsc::Sender<Event>) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err(
            "Building and writing drives works on Linux for now; Windows support is next. \
                    Start with --demo to try the screens."
                .into(),
        );
    }
    if job.family != Family::Casper {
        return Err("Hitch can build Ubuntu, Linux Mint, Zorin OS and Pop!_OS so far.".into());
    }
    let iso = job
        .iso
        .as_ref()
        .ok_or("Downloading isn't built yet: choose \"Use my ISO\" and pick the ISO file.")?;
    std::fs::create_dir_all(&job.work).map_err(|e| format!("{}: {e}", job.work.display()))?;
    let image = job.work.join("os.img");

    let build = vec![
        "ubuntu".to_string(),
        "--iso".into(),
        iso.display().to_string(),
        "--out".into(),
        image.display().to_string(),
        "--force".into(),
    ];
    let _ = tx
        .send(Event::Note(format!("building from {}", iso.display())))
        .await;
    run_tool(&tool("hitch-build"), &build, tx, |line| {
        BuildEvent::from_line(line).ok().map(Event::Build)
    })
    .await?;

    let mut write = vec![
        "write".to_string(),
        "--image".into(),
        image.display().to_string(),
        "--verify".into(),
    ];
    for (i, (target, conf)) in job.targets.iter().enumerate() {
        let path = job.work.join(format!("firstboot-{}.conf", i + 1));
        write_private(&path, conf)?;
        write.extend(["--target".into(), target.clone()]);
        write.extend(["--firstboot".into(), format!("{target}={}", path.display())]);
    }
    let r = run_tool(&tool("hitch-helper"), &write, tx, |line| {
        HelperEvent::from_line(line).ok().map(Event::Helper)
    })
    .await;
    // The configs hold password hashes: never leave them behind.
    for i in 0..job.targets.len() {
        let _ = std::fs::remove_file(job.work.join(format!("firstboot-{}.conf", i + 1)));
    }
    r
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

/// Run a tool (through pkexec unless we are root), forwarding each stdout line it prints.
async fn run_tool(
    program: &Path,
    args: &[String],
    tx: &mut mpsc::Sender<Event>,
    parse: impl Fn(&str) -> Option<Event>,
) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut cmd;
    #[cfg(target_os = "linux")]
    {
        if is_root() {
            cmd = tokio::process::Command::new(program);
        } else {
            cmd = tokio::process::Command::new("pkexec");
            cmd.arg(program);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        cmd = tokio::process::Command::new(program);
    }
    let mut child = cmd
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", program.display()))?;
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
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(ev) = parse(&line) {
            reported |= matches!(
                ev,
                Event::Build(BuildEvent::Error { .. }) | Event::Helper(HelperEvent::Error { .. })
            );
            let _ = tx.send(ev).await;
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    let tail = err_task.await.unwrap_or_default();
    if status.success() {
        Ok(())
    } else if reported {
        Err(String::new()) // the tool already said what went wrong
    } else if status.code() == Some(126) || status.code() == Some(127) {
        Err("Permission to change drives was not given.".into())
    } else {
        Err(format!(
            "{} stopped ({status}){}",
            program.file_name().unwrap_or_default().to_string_lossy(),
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
        ))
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
    };
    vec![
        d("/dev/sdb", "SanDisk Extreme", 128, Bus::Usb, false, &[]),
        d(
            "/dev/sdc",
            "Samsung T7",
            500,
            Bus::Usb,
            false,
            &["Contains data"],
        ),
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
        .send(Event::Note("demo: nothing is built or written".into()))
        .await;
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
                        }))
                        .await;
                }
            }
        }
    }
    Ok(())
}
