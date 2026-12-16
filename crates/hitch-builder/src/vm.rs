//! The builder VM: runs the Linux builder where there is no Linux (Windows), or without root.
//!
//! QEMU boots Alpine Linux's official "virt" ISO, which the app downloads from Alpine and checks
//! against Alpine's published SHA-256 (Hitch never ships an OS image itself). Three more disks
//! go in:
//!
//! * a small FAT config disk: an Alpine overlay (`hitch.apkovl.tar.gz`, which Alpine's boot
//!   finds and applies on its own) that starts [`GUEST_SCRIPT`]; the Linux `hitch-build`; the
//!   build's arguments, one per line (never evaluated by a shell);
//! * the distro ISO, read-only;
//! * the output: a sparse file the guest builds the image straight into (`--out /dev/vdX`,
//!   through a loop device cut to the image's size). Afterwards it is cut to that size here.
//!
//! The guest sends the builder's JSON events over a second serial port, into a file this side
//! follows; the kernel console goes to a log kept for errors. The VM powers off when done.

use anyhow::{Context, Result, anyhow, bail};
use hitch_core::protocol::BuildEvent;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Serial numbers the guest finds its disks by (`/sys/block/vd*/serial`).
pub const SERIAL_CONFIG: &str = "hitch-config";
pub const SERIAL_ISO: &str = "hitch-iso";
pub const SERIAL_OUT: &str = "hitch-out";

/// The output disk's size: sparse, so it costs only what the image uses.
pub const OUT_DISK_BYTES: u64 = 256 << 30;
/// Room for the guest builder and the offline package copy (`apk-cache/`).
const CONFIG_DISK_BYTES: u64 = 256 << 20;
/// The config disk's folder holding Alpine's package cache, carried between builds.
const APK_CACHE_DIR: &str = "apk-cache";
/// `--builder prepare`: only fetch the tools into the package cache, build nothing.
pub const PREPARE: &str = "prepare";
/// The line the guest ends with.
const EXIT_MARK: &str = "HITCH-EXIT ";

/// Packages the builder needs beyond Alpine's base (installed from Alpine's own signed
/// repositories when the VM starts).
pub const GUEST_PACKAGES: &[&str] = &[
    "coreutils",
    "util-linux",
    "e2fsprogs",
    // tune2fs
    "e2fsprogs-extra",
    "sgdisk",
    "dosfstools",
    "findutils",
    "zstd",
    "xz",
];

/// Runs at the end of the guest's boot (OpenRC `local` service).
pub const GUEST_SCRIPT: &str = include_str!("../../../assets/vm/hitch-vm-guest.sh");

pub struct VmBuild {
    pub qemu: PathBuf,
    /// Alpine's virt ISO.
    pub alpine_iso: PathBuf,
    /// Alpine release branch for package repositories, e.g. "v3.25".
    pub alpine_branch: String,
    /// The Linux (static) `hitch-build` to run inside.
    pub guest: PathBuf,
    pub iso: PathBuf,
    pub out: PathBuf,
    /// For the config disk and logs.
    pub work: PathBuf,
    /// Which `hitch-build` subcommand to run inside the guest (`"ubuntu"` or `"debian"`).
    pub builder: String,
    /// Arguments for the guest's `hitch-build <builder>`, after the ISO and output.
    pub args: Vec<String>,
    pub memory_mib: u32,
    pub cpus: u32,
    /// Alpine's package cache kept on this side between builds: copied into the VM before it
    /// starts and back afterwards, so later builds can install the tools without a network.
    pub apk_cache: Option<PathBuf>,
    /// Cut the VM off from the network (tests the offline path).
    pub no_network: bool,
    /// QEMU's firmware folder (`-L`), when QEMU is bundled with its BIOS files beside it.
    pub firmware: Option<PathBuf>,
}

/// "alpine-virt-3.25.0-x86_64.iso" -> "v3.25".
pub fn alpine_branch(iso_name: &str) -> Option<String> {
    let rest = iso_name.strip_prefix("alpine-virt-")?;
    let version = rest.split('-').next()?;
    let mut parts = version.split('.');
    let (major, minor) = (parts.next()?, parts.next()?);
    if major.parse::<u32>().is_err() || minor.parse::<u32>().is_err() {
        return None;
    }
    Some(format!("v{major}.{minor}"))
}

/// QEMU's arguments. Hardware acceleration first (WHPX on Windows, KVM on Linux), with plain
/// emulation as the fallback.
pub fn qemu_args(b: &VmBuild, config_disk: &Path, console: &Path, events: &Path) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |s: &str| a.push(s.to_string());
    if cfg!(windows) {
        push("-accel");
        push("whpx,kernel-irqchip=off");
    } else {
        push("-accel");
        push("kvm");
    }
    for s in [
        "-accel",
        "tcg",
        "-machine",
        "q35",
        "-cpu",
        "max",
        "-display",
        "none",
        "-no-reboot",
        "-nodefaults",
        "-boot",
        "d",
    ] {
        push(s);
    }
    if let Some(dir) = &b.firmware {
        push("-L");
        push(&path_arg(dir));
    }
    push("-m");
    push(&b.memory_mib.to_string());
    push("-smp");
    push(&b.cpus.to_string());
    push("-cdrom");
    push(&path_arg(&b.alpine_iso));
    let disk = |file: &Path, id: &str, serial: &str, ro: bool| {
        [
            "-drive".to_string(),
            format!(
                "file={},if=none,id={id},format=raw,cache=unsafe{}",
                qemu_escape(&path_arg(file)),
                if ro { ",readonly=on" } else { "" }
            ),
            "-device".to_string(),
            format!("virtio-blk-pci,drive={id},serial={serial}"),
        ]
    };
    a.extend(disk(config_disk, "config", SERIAL_CONFIG, false));
    a.extend(disk(&b.iso, "iso", SERIAL_ISO, true));
    a.extend(disk(&b.out, "out", SERIAL_OUT, false));
    // Network for Alpine's package repositories only.
    a.extend([
        "-netdev".into(),
        if b.no_network {
            "user,id=net,restrict=on".into()
        } else {
            "user,id=net".into()
        },
        "-device".into(),
        // No boot ROM: the VM boots from the CD, and a bundled QEMU may not ship the ROM.
        "virtio-net-pci,netdev=net,romfile=".into(),
        "-serial".into(),
        format!("file:{}", path_arg(console)),
        "-serial".into(),
        format!("file:{}", path_arg(events)),
    ]);
    a
}

fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Commas separate QEMU's option fields; a literal one is doubled.
fn qemu_escape(s: &str) -> String {
    s.replace(',', ",,")
}

/// The Alpine overlay: network by DHCP, the `local` service enabled, and our start script.
pub fn apkovl() -> Result<Vec<u8>> {
    let mut tar = Tar::default();
    tar.dir("etc/");
    tar.file("etc/hostname", b"hitch-builder\n", 0o644);
    tar.dir("etc/network/");
    tar.file(
        "etc/network/interfaces",
        b"auto lo\niface lo inet loopback\n\nauto eth0\niface eth0 inet dhcp\n",
        0o644,
    );
    tar.dir("etc/apk/");
    tar.file("etc/apk/world", b"alpine-base\n", 0o644);
    tar.dir("etc/local.d/");
    tar.file("etc/local.d/hitch.start", GUEST_SCRIPT.as_bytes(), 0o755);
    tar.dir("etc/runlevels/");
    let levels: [(&str, &[&str]); 4] = [
        (
            "sysinit",
            &["devfs", "dmesg", "mdev", "hwdrivers", "modloop"],
        ),
        (
            "boot",
            &[
                "modules",
                "sysctl",
                "hostname",
                "bootmisc",
                "syslog",
                "networking",
            ],
        ),
        ("default", &["local"]),
        ("shutdown", &["mount-ro", "killprocs"]),
    ];
    for (level, services) in levels {
        tar.dir(&format!("etc/runlevels/{level}/"));
        for s in services {
            tar.symlink(
                &format!("etc/runlevels/{level}/{s}"),
                &format!("/etc/init.d/{s}"),
            );
        }
    }
    let raw = tar.finish();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&raw)?;
    Ok(gz.finish()?)
}

/// The config disk: FAT with the overlay, the guest builder and the job.
pub fn write_config_disk(b: &VmBuild, path: &Path) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.set_len(CONFIG_DISK_BYTES)?;
    fatfs::format_volume(
        &mut f,
        fatfs::FormatVolumeOptions::new().volume_label(*b"HITCHCFG   "),
    )?;
    f.seek(SeekFrom::Start(0))?;
    let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new())?;
    let root = fs.root_dir();
    let put = |name: &str, data: &[u8]| -> Result<()> {
        let mut file = root.create_file(name)?;
        file.truncate()?;
        file.write_all(data)?;
        Ok(())
    };
    put("hitch.apkovl.tar.gz", &apkovl()?)?;
    if let Some(cache) = &b.apk_cache {
        let dir = root.create_dir(APK_CACHE_DIR)?;
        for entry in std::fs::read_dir(cache).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !path.is_file() || !is_cache_file(name) {
                continue;
            }
            let mut file = dir.create_file(name)?;
            file.truncate()?;
            file.write_all(&std::fs::read(&path)?)?;
        }
    }
    let guest = std::fs::read(&b.guest)
        .with_context(|| format!("reading the guest builder {}", b.guest.display()))?;
    put("hitch-build", &guest)?;
    if let Some(dir) = b.guest.parent() {
        for name in ["hitch-setup-linux", "hitch-setup"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                if let Ok(setup) = std::fs::read(&candidate) {
                    put("hitch-setup", &setup)?;
                }
                break;
            }
        }
    }
    put("builder", format!("{}\n", b.builder).as_bytes())?;
    put("job", job_file(&b.args)?.as_bytes())?;
    put(
        "repositories",
        format!(
            "https://dl-cdn.alpinelinux.org/alpine/{0}/main\nhttps://dl-cdn.alpinelinux.org/alpine/{0}/community\n",
            b.alpine_branch
        )
        .as_bytes(),
    )?;
    put(
        "packages",
        format!("{}\n", GUEST_PACKAGES.join(" ")).as_bytes(),
    )?;
    drop(root);
    fs.unmount()?;
    Ok(())
}

/// One argument per line; the guest reads them with `read -r`, so newlines are refused.
pub fn job_file(args: &[String]) -> Result<String> {
    let mut s = String::new();
    for a in args {
        if a.contains(['\n', '\r', '\0']) {
            bail!("an argument for the builder VM contains a line break: {a:?}");
        }
        s.push_str(a);
        s.push('\n');
    }
    Ok(s)
}

/// A file of the given length that takes no space until written (QEMU writes only the image).
pub fn create_sparse(path: &Path, len: u64) -> Result<()> {
    let f = create_file(path)?;
    #[cfg(windows)]
    set_sparse(&f).with_context(|| format!("marking {} sparse", path.display()))?;
    f.set_len(len)?;
    Ok(())
}

fn create_file(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

/// The output disk, sparse. Without sparse files (exFAT, FAT32) Windows would write zeros
/// through all of it, which takes far too long: such a work folder is refused at once.
pub fn create_out_disk(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let f = create_file(path)?;
        if set_sparse(&f).is_err() {
            drop(f);
            let _ = std::fs::remove_file(path);
            let dir = path.parent().unwrap_or(Path::new("."));
            anyhow::bail!(
                "{} is on a drive without sparse files (exFAT or FAT32 drives have none): \
                 choose a work folder on an NTFS drive",
                dir.display()
            );
        }
        f.set_len(OUT_DISK_BYTES)?;
        Ok(())
    }
    #[cfg(not(windows))]
    create_sparse(path, OUT_DISK_BYTES)
}

/// If this process ends (the app cancels the build, or is closed), Windows ends QEMU too.
#[cfg(windows)]
fn stop_with_us(child: &Child) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: plain Win32 calls on handles we own; the job handle is left open on purpose and
    // closes when this process exits, which is what ends QEMU.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
            || AssignProcessToJobObject(job, child.as_raw_handle() as _) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn set_sparse(f: &std::fs::File) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    let mut returned = 0u32;
    // SAFETY: a valid handle of an open file; no in/out buffers (sets the flag).
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

/// What a line from the guest means.
#[derive(Debug, PartialEq)]
pub enum GuestLine {
    Event(BuildEvent),
    Exit(i32),
    /// Anything else (shown in the log).
    Other(String),
}

pub fn parse_guest_line(line: &str) -> GuestLine {
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some(code) = line.strip_prefix(EXIT_MARK) {
        return GuestLine::Exit(code.trim().parse().unwrap_or(1));
    }
    match BuildEvent::from_line(line) {
        Ok(e) => GuestLine::Event(e),
        Err(_) => GuestLine::Other(line.to_string()),
    }
}

/// Files of Alpine's package cache: packages and repository indexes, plain names only.
fn is_cache_file(name: &str) -> bool {
    (name.ends_with(".apk") || name.ends_with(".tar.gz"))
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

/// Copy the VM's package cache back from the config disk into `cache`, which then holds
/// exactly what the guest kept (it cleans out old versions itself). An empty or missing
/// folder in the VM (it could not install anything) leaves `cache` as it was.
pub fn save_apk_cache(config_disk: &Path, cache: &Path) -> Result<usize> {
    let mut f = std::fs::File::open(config_disk)?;
    let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new())?;
    let Ok(dir) = fs.root_dir().open_dir(APK_CACHE_DIR) else {
        return Ok(0);
    };
    let mut files = Vec::new();
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if entry.is_file() && is_cache_file(&name) {
            let mut data = Vec::new();
            entry.to_file().read_to_end(&mut data)?;
            files.push((name, data));
        }
    }
    if !files.iter().any(|(n, _)| n.ends_with(".apk")) {
        return Ok(0);
    }
    std::fs::create_dir_all(cache)?;
    for (name, data) in &files {
        let path = cache.join(name);
        if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(data.len() as u64) {
            let part = cache.join(format!("{name}.part"));
            std::fs::write(&part, data)?;
            std::fs::rename(&part, &path)?;
        }
    }
    for entry in std::fs::read_dir(cache)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !files.iter().any(|(n, _)| *n == name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(files.len())
}

/// Run the build in the VM, passing the guest's events to `emit` (with the image path and
/// size rewritten to the host's file). Returns the image size.
pub fn run(b: &VmBuild, emit: &mut dyn FnMut(BuildEvent)) -> Result<u64> {
    std::fs::create_dir_all(&b.work)?;
    let config = b.work.join("hitch-config.img");
    let console = b.work.join("vm-console.log");
    let events = b.work.join("vm-events.log");
    let qemu_log = b.work.join("vm-qemu.log");
    for f in [&console, &events] {
        std::fs::write(f, b"")?;
    }
    emit(BuildEvent::Log {
        line: "preparing the builder VM".into(),
    });
    write_config_disk(b, &config)?;
    create_out_disk(&b.out)?;

    let args = qemu_args(b, &config, &console, &events);
    emit(BuildEvent::Log {
        line: format!("$ {} {}", b.qemu.display(), args.join(" ")),
    });
    let mut child = Command::new(&b.qemu)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&qemu_log)?)
        .spawn()
        .with_context(|| format!("starting QEMU ({})", b.qemu.display()))?;
    #[cfg(windows)]
    if let Err(e) = stop_with_us(&child) {
        emit(BuildEvent::Log {
            line: format!("could not tie QEMU to this process: {e}"),
        });
    }
    emit(BuildEvent::Log {
        line: "starting the builder VM (Alpine Linux)".into(),
    });

    let result = follow(&mut child, &events, b, emit);
    let _ = child.kill();
    let _ = child.wait();
    // QEMU's own messages (e.g. that hardware acceleration was unavailable) go to the log.
    for line in std::fs::read_to_string(&qemu_log)
        .unwrap_or_default()
        .lines()
    {
        if !line.trim().is_empty() {
            emit(BuildEvent::Log {
                line: format!("qemu: {line}"),
            });
        }
    }
    if let Some(cache) = &b.apk_cache {
        match save_apk_cache(&config, cache) {
            Ok(0) => {}
            Ok(n) => emit(BuildEvent::Log {
                line: format!("kept {n} files of Alpine's packages for offline builds"),
            }),
            Err(e) => emit(BuildEvent::Log {
                line: format!("could not keep Alpine's packages: {e:#}"),
            }),
        }
    }
    let _ = std::fs::remove_file(&config);
    match result {
        Ok(_) if b.builder == PREPARE => {
            let _ = std::fs::remove_file(&b.out);
            Ok(0)
        }
        Ok(size) => {
            // The image is the first `size` bytes of the output disk.
            std::fs::OpenOptions::new()
                .write(true)
                .open(&b.out)?
                .set_len(size)?;
            Ok(size)
        }
        Err(e) => {
            let tail = |p: &Path| {
                let text = std::fs::read_to_string(p).unwrap_or_default();
                let lines: Vec<&str> = text.lines().collect();
                lines[lines.len().saturating_sub(25)..].join("\n")
            };
            let _ = std::fs::remove_file(&b.out);
            Err(anyhow!(
                "{e:#}\n--- VM console (last lines) ---\n{}\n--- QEMU ---\n{}",
                tail(&console),
                tail(&qemu_log)
            ))
        }
    }
}

/// Follow the events file until the guest's exit line; return the image size.
fn follow(
    child: &mut Child,
    events: &Path,
    b: &VmBuild,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<u64> {
    let mut file = std::fs::File::open(events)?;
    let mut pending = String::new();
    let mut size = None;
    let mut failure: Option<String> = None;
    let started = Instant::now();
    let mut seen_anything = false;
    loop {
        let mut chunk = Vec::new();
        file.read_to_end(&mut chunk)?;
        if !chunk.is_empty() {
            seen_anything = true;
        }
        pending.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(nl) = pending.find('\n') {
            let line: String = pending.drain(..=nl).collect();
            match parse_guest_line(&line) {
                GuestLine::Event(BuildEvent::Done { size_bytes, .. }) => {
                    size = Some(size_bytes);
                    emit(BuildEvent::Done {
                        image: b.out.display().to_string(),
                        size_bytes,
                    });
                }
                // Reported once, with the VM's console added, by the caller.
                GuestLine::Event(BuildEvent::Error { message }) => failure = Some(message),
                GuestLine::Event(e) => emit(e),
                GuestLine::Exit(0) if b.builder == PREPARE => return Ok(0),
                GuestLine::Exit(0) => {
                    return size.ok_or_else(|| anyhow!("the builder VM finished without an image"));
                }
                GuestLine::Exit(code) => {
                    bail!(
                        "{}",
                        failure.unwrap_or_else(|| format!("the builder VM failed (exit {code})"))
                    );
                }
                GuestLine::Other(l) if !l.trim().is_empty() => emit(BuildEvent::Log { line: l }),
                GuestLine::Other(_) => {}
            }
        }
        if let Some(status) = child.try_wait()? {
            // Give the file a last read before giving up.
            let mut rest = String::new();
            file.read_to_string(&mut rest)?;
            if rest.contains(EXIT_MARK) {
                pending.push_str(&rest);
                continue;
            }
            bail!(
                "{}",
                failure.unwrap_or_else(|| format!(
                    "QEMU stopped before the build finished ({status})"
                ))
            );
        }
        if !seen_anything && started.elapsed() > Duration::from_secs(15 * 60) {
            bail!("the builder VM did not start within 15 minutes");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// QEMU next to the app (`qemu/qemu-system-x86_64[.exe]`), else on the PATH.
pub fn find_qemu(exe_dir: Option<&Path>) -> PathBuf {
    let name = if cfg!(windows) {
        "qemu-system-x86_64.exe"
    } else {
        "qemu-system-x86_64"
    };
    if let Some(d) = exe_dir {
        let bundled = d.join("qemu").join(name);
        if bundled.is_file() {
            return bundled;
        }
    }
    if cfg!(windows) {
        let installed = Path::new(r"C:\Program Files\qemu").join(name);
        if installed.is_file() {
            return installed;
        }
    }
    PathBuf::from(name)
}

/// A minimal ustar writer: enough for an Alpine overlay (files, folders, symlinks).
#[derive(Default)]
struct Tar {
    out: Vec<u8>,
}

impl Tar {
    fn entry(&mut self, name: &str, kind: u8, mode: u32, data: &[u8], link: &str) {
        assert!(
            name.len() < 100 && link.len() < 100,
            "tar name too long: {name}"
        );
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        let octal = |h: &mut [u8; 512], at: usize, len: usize, v: u64| {
            let s = format!("{v:0width$o}\0", width = len - 1);
            h[at..at + len].copy_from_slice(s.as_bytes());
        };
        octal(&mut h, 100, 8, mode as u64);
        octal(&mut h, 108, 8, 0);
        octal(&mut h, 116, 8, 0);
        octal(&mut h, 124, 12, data.len() as u64);
        octal(&mut h, 136, 12, 0);
        h[148..156].copy_from_slice(b"        ");
        h[156] = kind;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[265..269].copy_from_slice(b"root");
        h[297..301].copy_from_slice(b"root");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        let s = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(s.as_bytes());
        self.out.extend_from_slice(&h);
        self.out.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        self.out.extend(std::iter::repeat_n(0u8, pad));
    }
    fn dir(&mut self, name: &str) {
        self.entry(name, b'5', 0o755, &[], "");
    }
    fn file(&mut self, name: &str, data: &[u8], mode: u32) {
        self.entry(name, b'0', mode, data, "");
    }
    fn symlink(&mut self, name: &str, target: &str) {
        self.entry(name, b'2', 0o777, &[], target);
    }
    fn finish(mut self) -> Vec<u8> {
        self.out.extend(std::iter::repeat_n(0u8, 1024));
        self.out
    }
}

/// Read the names in a tar (for tests).
#[cfg(test)]
fn tar_names(data: &[u8]) -> Vec<(String, u8, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 512 <= data.len() && data[at] != 0 {
        let h = &data[at..at + 512];
        let cstr =
            |b: &[u8]| String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap()).into_owned();
        let size = u64::from_str_radix(cstr(&h[124..136]).trim(), 8).unwrap() as usize;
        out.push((cstr(&h[..100]), h[156], cstr(&h[157..257])));
        at += 512 + size.div_ceil(512) * 512;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build() -> VmBuild {
        VmBuild {
            qemu: "qemu-system-x86_64".into(),
            alpine_iso: "/c/alpine-virt-3.25.0-x86_64.iso".into(),
            alpine_branch: "v3.25".into(),
            guest: "/g/hitch-build".into(),
            iso: "/isos/my,ubuntu.iso".into(),
            out: "/w/os.img".into(),
            work: "/w".into(),
            builder: "ubuntu".into(),
            args: vec!["--lang".into(), "en".into()],
            memory_mib: 4096,
            apk_cache: None,
            no_network: false,
            cpus: 4,
            firmware: Some("/q/share".into()),
        }
    }

    #[test]
    fn alpine_branch_from_the_iso_name() {
        assert_eq!(
            alpine_branch("alpine-virt-3.25.0-x86_64.iso").as_deref(),
            Some("v3.25")
        );
        assert_eq!(alpine_branch("alpine-standard-3.25.0-x86_64.iso"), None);
        assert_eq!(alpine_branch("alpine-virt-x.y-x86_64.iso"), None);
    }

    #[test]
    fn qemu_gets_every_disk_by_serial_and_two_serial_ports() {
        let a = qemu_args(
            &build(),
            Path::new("/w/cfg.img"),
            Path::new("/w/console.log"),
            Path::new("/w/events.log"),
        );
        let line = a.join(" ");
        assert!(line.contains("-accel tcg"), "falls back to emulation");
        assert!(line.contains("virtio-blk-pci,drive=config,serial=hitch-config"));
        assert!(line.contains(
            "file=/isos/my,,ubuntu.iso,if=none,id=iso,format=raw,cache=unsafe,readonly=on"
        ));
        assert!(line.contains("virtio-blk-pci,drive=out,serial=hitch-out"));
        assert!(line.contains("-serial file:/w/console.log -serial file:/w/events.log"));
        assert!(line.contains("-cdrom /c/alpine-virt-3.25.0-x86_64.iso"));
        assert!(line.contains("-L /q/share"));
    }

    /// The package copy goes into the VM on the config disk, and what the VM keeps there comes
    /// back: new files added, ones it dropped removed, anything not a package left out.
    #[test]
    fn the_package_copy_goes_in_and_comes_back() {
        let dir = std::env::temp_dir().join(format!("hitch-apkcache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("APKINDEX.1a2b3c4d.tar.gz"), b"index").unwrap();
        std::fs::write(cache.join("zstd-1.5.7-r0.1a2b3c4d.apk"), b"old zstd").unwrap();
        std::fs::write(cache.join("notes.txt"), b"not a package").unwrap();
        let guest = dir.join("hitch-build-linux");
        std::fs::write(&guest, b"guest").unwrap();
        let mut b = build();
        b.guest = guest;
        b.apk_cache = Some(cache.clone());
        let disk = dir.join("cfg.img");
        write_config_disk(&b, &disk).unwrap();
        // What the guest would do: fetch a package, drop the old one.
        {
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&disk)
                .unwrap();
            let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new()).unwrap();
            let d = fs.root_dir().open_dir(APK_CACHE_DIR).unwrap();
            let names: Vec<String> = d.iter().map(|e| e.unwrap().file_name()).collect();
            assert!(names.contains(&"APKINDEX.1a2b3c4d.tar.gz".to_string()));
            assert!(!names.contains(&"notes.txt".to_string()));
            d.remove("zstd-1.5.7-r0.1a2b3c4d.apk").unwrap();
            d.create_file("zstd-1.5.8-r0.1a2b3c4d.apk")
                .unwrap()
                .write_all(b"new zstd")
                .unwrap();
        }
        assert_eq!(save_apk_cache(&disk, &cache).unwrap(), 2);
        let mut kept: Vec<String> = std::fs::read_dir(&cache)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        assert_eq!(
            kept,
            ["APKINDEX.1a2b3c4d.tar.gz", "zstd-1.5.8-r0.1a2b3c4d.apk"]
        );
        assert_eq!(
            std::fs::read(cache.join("zstd-1.5.8-r0.1a2b3c4d.apk")).unwrap(),
            b"new zstd"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_network_cuts_the_vm_off() {
        let mut b = build();
        b.no_network = true;
        let a = qemu_args(&b, Path::new("/c"), Path::new("/l"), Path::new("/e")).join(" ");
        assert!(a.contains("user,id=net,restrict=on"));
    }

    #[test]
    fn overlay_starts_the_build_service() {
        let gz = apkovl().unwrap();
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(&gz[..])
            .read_to_end(&mut raw)
            .unwrap();
        let names = tar_names(&raw);
        let has = |n: &str| names.iter().any(|(name, _, _)| name == n);
        assert!(has("etc/local.d/hitch.start"));
        assert!(has("etc/network/interfaces"));
        assert!(names.contains(&(
            "etc/runlevels/default/local".into(),
            b'2',
            "/etc/init.d/local".into()
        )));
        assert!(names.contains(&(
            "etc/runlevels/sysinit/modloop".into(),
            b'2',
            "/etc/init.d/modloop".into()
        )));
    }

    #[test]
    fn config_disk_holds_the_job() {
        let dir = std::env::temp_dir().join(format!("hitch-vm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let guest = dir.join("guest");
        std::fs::write(&guest, b"\x7fELF...").unwrap();
        let mut b = build();
        b.guest = guest;
        let img = dir.join("cfg.img");
        write_config_disk(&b, &img).unwrap();
        let f = std::fs::File::open(&img).unwrap();
        let fs = fatfs::FileSystem::new(f, fatfs::FsOptions::new()).unwrap();
        let mut job = String::new();
        fs.root_dir()
            .open_file("job")
            .unwrap()
            .read_to_string(&mut job)
            .unwrap();
        assert_eq!(job, "--lang\nen\n");
        let mut builder = String::new();
        fs.root_dir()
            .open_file("builder")
            .unwrap()
            .read_to_string(&mut builder)
            .unwrap();
        assert_eq!(builder, "ubuntu\n");
        let mut repos = String::new();
        fs.root_dir()
            .open_file("repositories")
            .unwrap()
            .read_to_string(&mut repos)
            .unwrap();
        assert!(repos.contains("alpine/v3.25/main"));
        assert_eq!(fs.volume_label(), "HITCHCFG");
        drop(fs);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn job_lines_cannot_smuggle_extra_arguments() {
        assert!(job_file(&["--source\nx".into()]).is_err());
        assert_eq!(job_file(&["a b".into()]).unwrap(), "a b\n");
    }

    #[test]
    fn guest_lines() {
        assert_eq!(parse_guest_line("HITCH-EXIT 0\r\n"), GuestLine::Exit(0));
        assert_eq!(parse_guest_line("HITCH-EXIT 3"), GuestLine::Exit(3));
        assert!(matches!(
            parse_guest_line(r#"{"event":"log","line":"hi"}"#),
            GuestLine::Event(BuildEvent::Log { .. })
        ));
        assert_eq!(
            parse_guest_line("random text"),
            GuestLine::Other("random text".into())
        );
    }

    #[test]
    fn sparse_files_have_their_length() {
        let p = std::env::temp_dir().join(format!("hitch-sparse-{}", std::process::id()));
        create_sparse(&p, 1 << 30).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 1 << 30);
        std::fs::remove_file(&p).unwrap();
    }
}
