//! hitch-helper: the only part of Hitch that touches disks.
//!
//! Usage (prints one JSON event per line):
//!   hitch-helper list
//!   hitch-helper write --image os.img --target /dev/sdb [--target /dev/sdc] [--verify]
//!                [--firstboot /dev/sdb=lab-1.conf ...]
//!   hitch-helper personalize --image-file os.img [--firstboot lab-1.conf]
//!   hitch-helper add --target /dev/sdb --system a.img --system b.img [--firstboot 1=a.conf]
//!                [--name 1="Ubuntu 26.04"] [--size 1=BYTES] [--menu-loader DIR] [--verify]
//!
//! Every written drive gets its own GPT GUIDs, and its firstboot.conf if one is given;
//! with `--exact` it stays a byte-for-byte copy of the image (copying a disk image someone
//! already uses: it may name its own partition IDs).
//!
//! Linux: run elevated for now (e.g. via pkexec). Windows: run elevated (the app starts it
//! through the UAC prompt and follows `--events FILE`, since an elevated process's output
//! cannot be piped back).

mod ext4;
#[cfg(target_os = "linux")]
mod linux;
mod multiboot;
mod personalize;
mod room;
mod sectors;
#[cfg(target_os = "linux")]
mod udisks2;
#[cfg(windows)]
mod windows;
mod write;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use hitch_core::firstboot::FirstbootConf;
use hitch_core::protocol::HelperEvent;
use hitch_core::{Drive, MIN_TARGET_BYTES};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "hitch-helper",
    version,
    about = "Hitch's privileged drive helper"
)]
struct Cli {
    /// Also append every event to this new file (it must not exist yet).
    #[arg(long, global = true)]
    events: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List whole disks as JSON.
    List,
    /// Write an image to one or more drives.
    Write {
        #[arg(long)]
        image: PathBuf,
        /// Whole-disk path, e.g. /dev/sdb. Repeat for several drives.
        #[arg(long = "target", required = true)]
        targets: Vec<String>,
        /// Read every drive back and compare it with the image.
        #[arg(long)]
        verify: bool,
        /// DRIVE=FILE: put FILE on that drive as hitch/firstboot.conf. Repeat per drive.
        #[arg(long = "firstboot")]
        firstboot: Vec<String>,
        /// Optional UEFI firmware boot-menu label ("This PC only" mode).
        #[arg(long)]
        boot_label: Option<String>,
        /// An exact copy: no new GUIDs, no firstboot.conf.
        #[arg(long, conflicts_with_all = ["firstboot", "boot_label"])]
        exact: bool,
    },
    /// Add systems to a drive next to what is on it (free space only), with a start menu.
    Add {
        /// Whole-disk path of the drive.
        #[arg(
            long,
            conflicts_with = "drive_file",
            required_unless_present = "drive_file"
        )]
        target: Option<String>,
        /// A disk image file standing in for the drive (tests, virtual disks).
        #[arg(long)]
        drive_file: Option<PathBuf>,
        /// A built system image (Hitch's own). Repeat for several, in menu order.
        #[arg(long = "system", required = true)]
        systems: Vec<PathBuf>,
        /// N=FILE: system N's firstboot.conf (1-based).
        #[arg(long = "firstboot")]
        firstboot: Vec<String>,
        /// N=TEXT: system N's name in the start menu.
        #[arg(long = "name")]
        names: Vec<String>,
        /// N=BYTES: the space system N gets on the drive (whole MiB). Its first start grows it
        /// to that and no further; what is left stays free. Default: a share of the free space.
        #[arg(long = "size")]
        sizes: Vec<String>,
        /// A folder with the menu's signed loader (shimx64.efi, grubx64.efi, mmx64.efi).
        #[arg(long)]
        menu_loader: Option<PathBuf>,
        /// Like --menu-loader (Fedora's, which reads its menu from its own folder), but used
        /// only when no loader on the drive or in the systems can be the menu.
        #[arg(long)]
        fallback_loader: Option<PathBuf>,
        /// Read the copied partitions back and compare them.
        #[arg(long)]
        verify: bool,
        /// When the systems don't fit in the free space, shrink the partition before it: NTFS
        /// (a hibernated Windows is refused), on Linux also ext4 and btrfs. It keeps what it
        /// holds plus a margin.
        #[arg(long)]
        make_room: bool,
        /// A firmware boot-menu entry with this name for the start menu (internal drives, "This
        /// PC only"); the PC's default stays first.
        #[arg(long)]
        boot_label: Option<String>,
    },
    /// Do the after-write steps (new GUIDs, firstboot.conf) on an image file or a directly-written
    /// drive target.
    Personalize {
        #[arg(long, conflicts_with = "target")]
        image_file: Option<PathBuf>,
        #[arg(long, conflicts_with = "image_file")]
        target: Option<String>,
        #[arg(long)]
        firstboot: Option<PathBuf>,
        /// Optional UEFI firmware boot-menu label ("This PC only" mode).
        #[arg(long)]
        boot_label: Option<String>,
    },
}

static EVENTS: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

fn emit(e: HelperEvent) {
    let line = e.to_line();
    println!("{line}");
    if let Some(f) = EVENTS.lock().unwrap().as_mut() {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
        let _ = f.flush();
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some(path) = &cli.events {
        // A new file only: an elevated helper must not overwrite something that exists.
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(f) => *EVENTS.lock().unwrap() = Some(f),
            Err(e) => {
                emit(HelperEvent::Error {
                    target: None,
                    message: format!("cannot create the events file {}: {e}", path.display()),
                });
                return ExitCode::FAILURE;
            }
        }
    }
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            emit(HelperEvent::Error {
                target: None,
                message: format!("{err:#}"),
            });
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::List => {
            emit(HelperEvent::Drives {
                drives: list_drives()?,
            });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Write {
            image,
            targets,
            verify,
            firstboot,
            boot_label,
            exact,
        } => {
            #[cfg(target_os = "linux")]
            if !linux::is_root()
                && let Err(why) = udisks2::check_available()
            {
                emit(HelperEvent::Error {
                    target: None,
                    message: format!("udisks2 unavailable: {why:#}"),
                });
                return Ok(ExitCode::from(udisks2::UNAVAILABLE_EXIT));
            }
            let drives = list_drives()?;
            let image_len = std::fs::metadata(&image)?.len();
            let image_real = std::fs::canonicalize(&image)?;
            // Check every target and every config before touching any drive.
            let chosen: Vec<&Drive> = targets
                .iter()
                .map(|t| check_target(&drives, t, image_len))
                .collect::<Result<_>>()?;
            for d in &chosen {
                check_not_holding(d, &image_real)?;
            }
            for d in &chosen {
                check_sector_size(d)?;
            }
            let confs = parse_firstboot_args(&firstboot, &targets)?;

            // Every drive is written at the same time (up to MAX_PARALLEL), each by its own
            // thread: locking, writing, personalizing. A drive that fails is reported on its
            // own and does not stop the others.
            let queue = std::sync::Mutex::new(chosen.into_iter());
            let failed = std::sync::atomic::AtomicUsize::new(0);
            let workers = targets.len().clamp(1, MAX_PARALLEL);
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| {
                        loop {
                            let next = queue.lock().unwrap().next();
                            let Some(d) = next else { break };
                            if let Err(err) = write_one(
                                d,
                                &image,
                                verify,
                                confs.get(&d.id.0),
                                boot_label.as_deref(),
                                exact,
                            ) {
                                failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                emit(HelperEvent::Error {
                                    target: Some(d.id.0.clone()),
                                    message: format!("{err:#}"),
                                });
                            }
                        }
                    });
                }
            });
            match failed.into_inner() {
                0 => Ok(ExitCode::SUCCESS),
                n => bail!("{n} of {} drives failed", targets.len()),
            }
        }
        Cmd::Add {
            target,
            drive_file,
            systems,
            firstboot,
            names,
            sizes,
            menu_loader,
            fallback_loader,
            verify,
            make_room,
            boot_label,
        } => {
            let sizes = indexed_args(&sizes, systems.len(), "--size")?;
            let confs = indexed_args(&firstboot, systems.len(), "--firstboot")?;
            let names = indexed_args(&names, systems.len(), "--name")?;
            let loader = menu_loader.as_deref().map(read_loader).transpose()?;
            let fallback = fallback_loader.as_deref().map(read_loader).transpose()?;
            let mut opened = Vec::new();
            for (i, path) in systems.iter().enumerate() {
                let conf = confs
                    .get(&(i + 1))
                    .map(|f| read_conf(Path::new(f)))
                    .transpose()?;
                let name = names.get(&(i + 1)).cloned().unwrap_or_else(|| {
                    path.file_stem()
                        .map_or("System".into(), |s| s.to_string_lossy().into())
                });
                let f = std::fs::File::open(path)
                    .with_context(|| format!("opening {}", path.display()))?;
                let mut sys = multiboot::NewSystem::open(f, conf, name)
                    .with_context(|| format!("{}", path.display()))?;
                if let Some(v) = sizes.get(&(i + 1)) {
                    let bytes: u64 = v
                        .parse()
                        .map_err(|_| anyhow!("--size {}={v:?}: not a number of bytes", i + 1))?;
                    sys.size = Some(bytes / 512 / multiboot::ALIGN * multiboot::ALIGN);
                }
                opened.push(sys);
            }
            if let Some(file) = drive_file {
                let meta = std::fs::metadata(&file)?;
                if !meta.file_type().is_file() {
                    bail!(
                        "{} is not a regular file; use --target for a drive",
                        file.display()
                    );
                }
                let mut f = OpenOptions::new().read(true).write(true).open(&file)?;
                let name = file.display().to_string();
                if make_room {
                    make_room_on(&mut f, meta.len(), &opened, &RoomAt::File(&file))?;
                }
                let a = add_systems(
                    &mut f,
                    meta.len(),
                    &name,
                    &mut opened,
                    loader,
                    fallback,
                    verify,
                )?;
                f.sync_all()?;
                emit(HelperEvent::Added {
                    target: name,
                    menu: a.menu,
                });
            } else if let Some(target_id) = target {
                let drives = list_drives()?;
                let d = check_target(&drives, &target_id, 0)?;
                check_sector_size(d)?;
                for path in &systems {
                    check_not_holding(d, &std::fs::canonicalize(path)?)?;
                }
                // Windows' own shrink needs the volumes online: before they are locked.
                #[cfg(windows)]
                if make_room {
                    let f = OpenOptions::new().read(true).open(&d.id.0)?;
                    let len = disk_len(&f)?;
                    let mut io = sectors::SectorIo::new(f, len);
                    make_room_on(&mut io, len, &opened, &RoomAt::Disk(d))?;
                }
                let a = {
                    let _prepared = prepare(d)?;
                    #[cfg(not(windows))]
                    if make_room {
                        let mut f = OpenOptions::new().read(true).write(true).open(&d.id.0)?;
                        let len = disk_len(&f)?;
                        make_room_on(&mut f, len, &opened, &RoomAt::Disk(d))?;
                        f.sync_all()?;
                        reread_partitions(d);
                    }
                    let f = OpenOptions::new().read(true).write(true).open(&d.id.0)?;
                    let len = disk_len(&f)?;
                    let mut io = sectors::SectorIo::new(f, len);
                    let a =
                        add_systems(&mut io, len, &d.id.0, &mut opened, loader, fallback, verify)?;
                    io.into_inner().sync_all()?;
                    a
                };
                reread_partitions(d);
                if let Some(label) = boot_label.as_deref() {
                    register_uefi_boot_entry(d, label, a.menu_partition, MENU_LOADER);
                }
                emit(HelperEvent::Added {
                    target: d.id.0.clone(),
                    menu: a.menu,
                });
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Personalize {
            image_file,
            target,
            firstboot,
            boot_label,
        } => {
            let conf = firstboot.as_deref().map(read_conf).transpose()?;
            if let Some(image_file) = image_file {
                let meta = std::fs::metadata(&image_file)?;
                if !meta.file_type().is_file() {
                    bail!(
                        "{} is not a regular file; use --target for a drive",
                        image_file.display()
                    );
                }
                let mut f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&image_file)?;
                let p = personalize::personalize(&mut f, conf.as_ref())?;
                f.sync_all()?;
                emit_personalized(&image_file.display().to_string(), p);
                Ok(ExitCode::SUCCESS)
            } else if let Some(target_id) = target {
                let drives = list_drives()?;
                let d = check_target(&drives, &target_id, 0)?;
                check_sector_size(d)?;
                let p = {
                    let _prepared = prepare(d)?;
                    let f = OpenOptions::new().read(true).write(true).open(&d.id.0)?;
                    let mut io = sectors::SectorIo::new(f, d.size_bytes);
                    let p = personalize::personalize(&mut io, conf.as_ref())
                        .with_context(|| format!("personalizing {}", d.id.0))?;
                    io.into_inner().sync_all()?;
                    p
                };
                reread_partitions(d);
                if let Some(label) = boot_label.as_deref() {
                    register_uefi_boot_entry(d, label, 1, FALLBACK_LOADER);
                }
                emit_personalized(&d.id.0, p);
                Ok(ExitCode::SUCCESS)
            } else {
                bail!("pass either --image-file or --target to personalize");
            }
        }
    }
}

/// Where the partition to shrink is: a drive file (tests) or a drive.
enum RoomAt<'a> {
    // Windows makes room on drives only (its own Resize-Partition).
    #[cfg_attr(windows, allow(dead_code))]
    File(&'a Path),
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    Disk(&'a Drive),
}

/// When the systems don't fit in the free space, shrink the partition before it.
fn make_room_on<D: std::io::Read + std::io::Write + std::io::Seek>(
    disk: &mut D,
    len: u64,
    systems: &[multiboot::NewSystem<std::fs::File>],
    at: &RoomAt,
) -> Result<()> {
    let sectors = len / 512;
    let Some(need) = multiboot::room_needed(disk, sectors, systems)? else {
        return Ok(());
    };
    let mut table = multiboot::open_table(disk, sectors)?;
    table.reach_end(sectors)?;
    // Only systems without a size grow into extra room.
    let growing = systems.iter().filter(|s| s.size.is_none()).count();
    let (need, want) = room::amounts(need, growing);
    let mut fs = std::collections::HashMap::new();
    for p in table.partitions() {
        fs.insert(p.number, room::detect(disk, &p)?);
    }
    let parts = table.partitions();
    let s = room::choose(&table, need, want, |p| min_fs(at, p, fs[&p.number]))?;
    let kind = fs[&s.number].expect("only file systems Hitch can shrink are chosen");
    let p = parts
        .iter()
        .find(|p| p.number == s.number)
        .expect("chosen from the table");
    emit(HelperEvent::Log {
        line: format!(
            "making room: shrinking partition {} ({}) from {:.1} GiB to {:.1} GiB",
            s.number,
            kind.name(),
            p.len_bytes() as f64 / (1u64 << 30) as f64,
            s.new_bytes as f64 / (1u64 << 30) as f64
        ),
    });
    shrink_fs(at, p, kind, &s)?;
    // Windows' Resize-Partition changes the table itself.
    if !cfg!(windows) || matches!(at, RoomAt::File(_)) {
        table.shrink(s.number, s.new_last)?;
        table.write(disk)?;
        disk.flush()?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn room_at<'a>(at: &'a RoomAt) -> room::linux::At<'a> {
    match at {
        RoomAt::File(f) => room::linux::At::File(f),
        RoomAt::Disk(d) => room::linux::At::Disk(&d.id.0),
    }
}

#[cfg(target_os = "linux")]
fn min_fs(
    at: &RoomAt,
    p: &hitch_core::gpt::Partition,
    fs: Option<room::Fs>,
) -> Result<Option<u64>> {
    room::linux::min_bytes(&room_at(at), p, fs)
}

#[cfg(target_os = "linux")]
fn shrink_fs(
    at: &RoomAt,
    p: &hitch_core::gpt::Partition,
    fs: room::Fs,
    s: &room::Shrink,
) -> Result<()> {
    room::linux::shrink_fs(&room_at(at), p, fs, s)
}

#[cfg(windows)]
fn min_fs(
    at: &RoomAt,
    p: &hitch_core::gpt::Partition,
    fs: Option<room::Fs>,
) -> Result<Option<u64>> {
    match at {
        RoomAt::Disk(d) => room::windows::min_bytes(disk_number(d)?, p, fs),
        RoomAt::File(_) => bail!("making room in a drive file needs Linux"),
    }
}

#[cfg(windows)]
fn shrink_fs(
    at: &RoomAt,
    _p: &hitch_core::gpt::Partition,
    _fs: room::Fs,
    s: &room::Shrink,
) -> Result<()> {
    match at {
        RoomAt::Disk(d) => room::windows::shrink(disk_number(d)?, s),
        RoomAt::File(_) => bail!("making room in a drive file needs Linux"),
    }
}

#[cfg(windows)]
fn disk_number(d: &Drive) -> Result<u32> {
    d.id.0
        .strip_prefix(r"\\.\PhysicalDrive")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("{} is not a physical drive", d.id.0))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn min_fs(_: &RoomAt, _: &hitch_core::gpt::Partition, _: Option<room::Fs>) -> Result<Option<u64>> {
    bail!("making room is not implemented on this platform")
}

#[cfg(not(any(target_os = "linux", windows)))]
fn shrink_fs(
    _: &RoomAt,
    _: &hitch_core::gpt::Partition,
    _: room::Fs,
    _: &room::Shrink,
) -> Result<()> {
    bail!("making room is not implemented on this platform")
}

/// Add the systems to an opened drive, reporting progress as a write.
fn add_systems<D: std::io::Read + std::io::Write + std::io::Seek>(
    disk: &mut D,
    len: u64,
    target: &str,
    systems: &mut [multiboot::NewSystem<std::fs::File>],
    loader: Option<multiboot::Loader>,
    fallback: Option<multiboot::Loader>,
    verify: bool,
) -> Result<multiboot::Added> {
    let start = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    let mut started = false;
    let a = multiboot::add(
        disk,
        len / 512,
        systems,
        loader,
        fallback,
        verify,
        &mut |done, total| {
            if !started {
                emit(HelperEvent::Started {
                    target: target.into(),
                    total_bytes: total,
                });
                started = true;
            }
            if last.elapsed().as_millis() >= 500 || done == total {
                let secs = start.elapsed().as_secs_f64().max(0.001);
                emit(HelperEvent::Progress {
                    target: target.into(),
                    phase: hitch_core::protocol::Phase::Writing,
                    done_bytes: done,
                    total_bytes: total,
                    bytes_per_sec: (done as f64 / secs) as u64,
                });
                last = std::time::Instant::now();
            }
        },
    )
    .with_context(|| format!("adding systems to {target}"))?;
    emit(HelperEvent::Finished {
        target: target.into(),
        verified: verify,
    });
    Ok(a)
}

/// `N=VALUE` arguments for systems 1..=count, each at most once.
fn indexed_args(args: &[String], count: usize, flag: &str) -> Result<HashMap<usize, String>> {
    let mut out = HashMap::new();
    for a in args {
        let Some((n, v)) = a.split_once('=') else {
            bail!("{flag} takes N=VALUE, got {a:?}");
        };
        let n: usize = n
            .parse()
            .map_err(|_| anyhow!("{flag}: {n:?} is not a system number"))?;
        if n == 0 || n > count {
            bail!("{flag} names system {n}; there are {count}");
        }
        if out.insert(n, v.to_string()).is_some() {
            bail!("{flag} names system {n} twice");
        }
    }
    Ok(out)
}

/// The menu's loader from a folder (its files are checked by the firmware's Secure Boot, not
/// here; a wrong file only means the menu does not start).
fn read_loader(dir: &Path) -> Result<multiboot::Loader> {
    let get = |n: &str| -> Result<Vec<u8>> {
        let p = dir.join(n);
        let len = std::fs::metadata(&p)
            .with_context(|| format!("reading {}", p.display()))?
            .len();
        if len > 16 << 20 {
            bail!("{} is larger than 16 MiB", p.display());
        }
        Ok(std::fs::read(&p)?)
    };
    Ok(multiboot::Loader {
        shim: get("shimx64.efi")?,
        grub: get("grubx64.efi")?,
        mm: get("mmx64.efi").ok(),
        fixed_folder: None,
    })
}

/// Drives written at once. USB hubs share their bandwidth, and every write reads the image
/// again; past this many, more threads do not finish sooner.
const MAX_PARALLEL: usize = 8;

/// Lock, write, verify and personalize one drive, then report it.
fn write_one(
    d: &Drive,
    image: &Path,
    verify: bool,
    conf: Option<&FirstbootConf>,
    boot_label: Option<&str>,
    exact: bool,
) -> Result<()> {
    let p = {
        #[cfg(target_os = "linux")]
        let dev = if !linux::is_root() {
            let fd = udisks2::unmount_and_open(d)?;
            write::write_image_to(image, fd, &d.id.0, verify, &mut emit)?
        } else {
            let _prepared = prepare(d)?;
            let path = Path::new(&d.id.0);
            write::write_image(image, path, verify, &mut emit)?
        };
        #[cfg(not(target_os = "linux"))]
        let (_prepared, dev) = {
            // Held to the end of this block (Windows keeps the volumes locked meanwhile).
            let prepared = prepare(d)?;
            let path = Path::new(&d.id.0);
            let dev = write::write_image(image, path, verify, &mut emit)?;
            (prepared, dev)
        };
        if exact {
            dev.sync_all()?;
            None
        } else {
            let len = disk_len(&dev)?;
            // Whole sectors only: raw disks on Windows take nothing else.
            let mut io = sectors::SectorIo::new(dev, len);
            let p = personalize::personalize(&mut io, conf)
                .with_context(|| format!("personalizing {}", d.id.0))?;
            io.into_inner().sync_all()?;
            Some(p)
        }
    }; // the device is closed and the volumes unlocked here
    reread_partitions(d);
    let Some(p) = p else {
        return Ok(()); // an exact copy: Finished (from the write) was its last word
    };
    if let Some(label) = boot_label {
        register_uefi_boot_entry(d, label, 1, FALLBACK_LOADER);
    }
    emit_personalized(&d.id.0, p);
    Ok(())
}

/// The EFI fallback loader a single system starts from.
const FALLBACK_LOADER: &str = r"\EFI\BOOT\BOOTX64.EFI";
/// The start menu's loader (`add` puts it there on every drive).
const MENU_LOADER: &str = r"\EFI\hitch\shimx64.efi";

/// Best-effort UEFI firmware NVRAM boot-menu entry ("This PC only" mode): `loader` on partition
/// `part` of the drive, added last to the motherboard's boot menu without replacing the host
/// PC's default OS or touching the host's EFI partition. None is added when an entry with the
/// label is already there.
fn register_uefi_boot_entry(d: &Drive, raw_label: &str, part: u32, loader: &str) {
    let label: String = raw_label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')'))
        .take(48)
        .collect();
    let label = label.trim();
    if label.is_empty() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        if !Path::new("/sys/firmware/efi").exists() {
            return;
        }
        let listed = std::process::Command::new("efibootmgr")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if efibootmgr_has_label(&listed, label) {
            return;
        }
        let ok = std::process::Command::new("efibootmgr")
            .args(["--create-only", "--disk", &d.id.0, "--part"])
            .arg(part.to_string())
            .args(["--label", label, "--loader", loader])
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        emit(HelperEvent::Log {
            line: if ok {
                format!("firmware boot entry '{label}' added")
            } else {
                format!(
                    "could not add the firmware boot entry '{label}' (efibootmgr missing, or the firmware refused)"
                )
            },
        });
    }
    #[cfg(windows)]
    {
        let lower = d.id.0.to_ascii_lowercase();
        let Some(disk_num) = lower
            .strip_prefix(r"\\.\physicaldrive")
            .and_then(|s| s.parse::<u32>().ok())
        else {
            return;
        };
        let escaped_label = label.replace('\'', "''");
        let ps = format!(
            "$ErrorActionPreference = 'Stop'; \
             if ((bcdedit /enum firmware) -match [regex]::Escape('{escaped_label}')) {{ exit 0 }}; \
             $part = Get-Partition -DiskNumber {disk_num} -PartitionNumber {part}; \
             $used = (Get-PSDrive -PSProvider FileSystem).Name; \
             $letter = ([char[]]([char]'Z'..[char]'K') | Where-Object {{ $used -notcontains $_ }} | Select-Object -First 1); \
             if (-not $letter) {{ exit 0 }}; \
             $part | Add-PartitionAccessPath -AccessPath \"${{letter}}:\\\"; \
             try {{ \
               $out = (bcdedit /copy '{{bootmgr}}' /d '{escaped_label}') -join ' '; \
               if ($out -match '\\{{[0-9a-fA-F-]+\\}}') {{ \
                 $id = $Matches[0]; \
                 bcdedit /set $id device \"partition=${{letter}}:\" | Out-Null; \
                 bcdedit /set $id path '{loader}' | Out-Null; \
                 bcdedit /set '{{fwbootmgr}}' displayorder $id /addlast | Out-Null; \
               }} \
             }} finally {{ \
               $part | Remove-PartitionAccessPath -AccessPath \"${{letter}}:\\\" -ErrorAction SilentlyContinue \
             }}"
        );
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .status();
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = (d, label, part, loader);
}

/// Whether `efibootmgr`'s listing has an entry named exactly `label` ("Boot0003* NAME\tHD(...)").
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn efibootmgr_has_label(listing: &str, label: &str) -> bool {
    listing.lines().any(|l| {
        l.strip_prefix("Boot")
            .filter(|r| r.len() > 4 && r[..4].chars().all(|c| c.is_ascii_hexdigit()))
            .map(|r| r[4..].trim_start_matches('*').trim_start())
            .is_some_and(|r| r.split('\t').next().unwrap_or("").trim_end() == label)
    })
}

fn emit_personalized(target: &str, p: personalize::Personalized) {
    let (fs_uuid, fs_uuid_kept) = match p.fs_uuid {
        Ok(u) => (Some(u), None),
        Err(why) => (None, Some(why.to_string())),
    };
    emit(HelperEvent::Personalized {
        target: target.to_string(),
        disk_guid: p.disk_guid,
        firstboot_conf: p.firstboot_conf,
        fs_uuid,
        fs_uuid_kept,
    });
}

/// Read and strictly check a firstboot.conf (the GUI's rendering is not trusted).
fn read_conf(path: &Path) -> Result<FirstbootConf> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if meta.len() > 4096 {
        bail!("{} is larger than 4 KiB", path.display());
    }
    let text = std::fs::read_to_string(path)?;
    FirstbootConf::parse(&text).map_err(|e| anyhow!("{}: {e}", path.display()))
}

/// `DRIVE=FILE` pairs: each drive must be a target, at most once.
fn parse_firstboot_args(
    args: &[String],
    targets: &[String],
) -> Result<HashMap<String, FirstbootConf>> {
    let mut out = HashMap::new();
    for a in args {
        let Some((drive, file)) = a.split_once('=') else {
            bail!("--firstboot takes DRIVE=FILE, got {a:?}");
        };
        if !targets.iter().any(|t| t == drive) {
            bail!("--firstboot names {drive}, which is not a --target");
        }
        if out
            .insert(drive.to_string(), read_conf(Path::new(file))?)
            .is_some()
        {
            bail!("--firstboot names {drive} twice");
        }
    }
    Ok(out)
}

/// Tell the OS the partition table changed (new GUIDs). Best effort.
fn reread_partitions(_d: &Drive) {
    #[cfg(target_os = "linux")]
    {
        if !linux::is_root() {
            udisks2::rescan(_d);
        } else {
            let _ = std::process::Command::new("blockdev")
                .args(["--rereadpt", &_d.id.0])
                .status();
        }
    }
    #[cfg(windows)]
    windows::reread_partitions(&_d.id.0);
}

/// Refuse a target that holds the image being written (it would be overwritten mid-copy).
/// The system disk is refused anyway, so its root mount is not looked at.
fn check_not_holding(d: &Drive, image: &Path) -> Result<()> {
    let image = image.to_string_lossy().replace('\\', "/").to_lowercase();
    // Windows' canonical paths start with \\?\.
    let image = image.trim_start_matches("//?/").to_string();
    for m in &d.mountpoints {
        let m = m.replace('\\', "/").to_lowercase();
        if m == "/" || m == "[swap]" {
            continue;
        }
        let m = if m.ends_with('/') { m } else { format!("{m}/") };
        if image.starts_with(&m) {
            bail!(
                "{} holds the image being written ({}); keep the work folder on another drive",
                d.id.0,
                image
            );
        }
    }
    Ok(())
}

/// The size of the open disk.
fn disk_len(f: &std::fs::File) -> Result<u64> {
    #[cfg(windows)]
    {
        windows::disk_len(f)
    }
    #[cfg(not(windows))]
    {
        use std::io::Seek;
        let mut f = f;
        Ok(f.seek(std::io::SeekFrom::End(0))?)
    }
}

/// The helper re-checks safety itself: the GUI's checks are not trusted.
fn check_target<'a>(drives: &'a [Drive], target: &str, image_len: u64) -> Result<&'a Drive> {
    let Some(d) = drives.iter().find(|d| d.id.0 == target) else {
        bail!("{target} is not a whole disk Hitch can see (was it unplugged?)");
    };
    if d.is_system_disk {
        bail!("{target} holds the running system and can never be written");
    }
    if d.size_bytes < MIN_TARGET_BYTES {
        bail!(
            "{target} is too small ({} bytes); Hitch needs at least {MIN_TARGET_BYTES}",
            d.size_bytes
        );
    }
    if d.size_bytes < image_len {
        bail!(
            "{target} is smaller than the image ({} < {image_len} bytes)",
            d.size_bytes
        );
    }
    Ok(d)
}

#[cfg(target_os = "linux")]
fn list_drives() -> Result<Vec<Drive>> {
    linux::list_drives()
}

#[cfg(target_os = "linux")]
fn check_sector_size(d: &Drive) -> Result<()> {
    linux::check_sector_size(d)
}

/// Kept while a drive is written. Windows holds its volume locks in it; elsewhere it is empty.
#[cfg(not(windows))]
struct Prepared;

#[cfg(target_os = "linux")]
fn prepare(d: &Drive) -> Result<Prepared> {
    linux::unmount_all(d)?;
    Ok(Prepared)
}

#[cfg(windows)]
fn list_drives() -> Result<Vec<Drive>> {
    windows::list_drives()
}

#[cfg(windows)]
fn check_sector_size(d: &Drive) -> Result<()> {
    windows::check_sector_size(d)
}

#[cfg(windows)]
fn prepare(d: &Drive) -> Result<windows::Locked> {
    windows::prepare(d)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn list_drives() -> Result<Vec<Drive>> {
    bail!("drive listing is not implemented on this platform")
}

#[cfg(not(any(target_os = "linux", windows)))]
fn check_sector_size(_d: &Drive) -> Result<()> {
    bail!("writing is not implemented on this platform")
}

#[cfg(not(any(target_os = "linux", windows)))]
fn prepare(_d: &Drive) -> Result<Prepared> {
    bail!("writing is not implemented on this platform")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hitch_core::{Bus, DriveId};

    #[test]
    fn an_existing_firmware_entry_is_found_by_its_exact_name() {
        let listing = "BootCurrent: 0001\nBootOrder: 0001,0003\nBoot0001* Windows Boot Manager\tHD(1,GPT,..)\n\
            Boot0003* hitch start menu\tHD(4,GPT,..)/\\EFI\\hitch\\shimx64.efi\n";
        assert!(efibootmgr_has_label(listing, "hitch start menu"));
        assert!(efibootmgr_has_label(listing, "Windows Boot Manager"));
        assert!(!efibootmgr_has_label(listing, "hitch start"));
        assert!(!efibootmgr_has_label(listing, "0001"));
    }

    fn drive(path: &str, system: bool, size: u64) -> Drive {
        Drive {
            id: DriveId(path.into()),
            model: "Test".into(),
            size_bytes: size,
            bus: Bus::Usb,
            removable: true,
            is_system_disk: system,
            mountpoints: vec![],
            warnings: vec![],
            layout: None,
        }
    }

    #[test]
    fn firstboot_args_must_match_targets() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.conf");
        std::fs::write(&good, "hostname=lab-1\n").unwrap();
        let bad = dir.path().join("bad.conf");
        std::fs::write(&bad, "evil=$(reboot)\n").unwrap();
        let targets = vec!["/dev/sdb".to_string()];
        let arg = |drive: &str, f: &Path| format!("{drive}={}", f.display());

        let m = parse_firstboot_args(&[arg("/dev/sdb", &good)], &targets).unwrap();
        assert_eq!(m["/dev/sdb"].hostname.as_deref(), Some("lab-1"));
        assert!(parse_firstboot_args(&[arg("/dev/sdc", &good)], &targets).is_err());
        assert!(parse_firstboot_args(&[arg("/dev/sdb", &bad)], &targets).is_err());
        assert!(
            parse_firstboot_args(&[arg("/dev/sdb", &good), arg("/dev/sdb", &good)], &targets)
                .is_err()
        );
        assert!(parse_firstboot_args(&["/dev/sdb".into()], &targets).is_err());
    }

    #[test]
    fn a_drive_holding_the_image_is_refused() {
        let mut stick = drive("/dev/sdb", false, 64_000_000_000);
        stick.mountpoints = vec!["/media/me/STICK".into()];
        assert!(check_not_holding(&stick, Path::new("/media/me/STICK/hitch/os.img")).is_err());
        assert!(check_not_holding(&stick, Path::new("/media/me/STICK2/os.img")).is_ok());
        let mut win = drive(r"\\.\PhysicalDrive1", false, 64_000_000_000);
        win.mountpoints = vec!["H:\\".into()];
        assert!(check_not_holding(&win, Path::new(r"\\?\H:\hitch\os.img")).is_err());
        assert!(check_not_holding(&win, Path::new(r"C:\Temp\hitch\os.img")).is_ok());
    }

    #[test]
    fn helper_refuses_unsafe_targets() {
        let drives = [
            drive("/dev/nvme0n1", true, 512_000_000_000),
            drive("/dev/sdb", false, 8_000_000_000),
            drive("/dev/sdc", false, 64_000_000_000),
        ];
        assert!(check_target(&drives, "/dev/nvme0n1", 1).is_err());
        assert!(check_target(&drives, "/dev/sdb", 1).is_err());
        assert!(check_target(&drives, "/dev/sdz", 1).is_err());
        assert!(check_target(&drives, "/dev/sdc", 70_000_000_000).is_err());
        assert!(check_target(&drives, "/dev/sdc", 12_000_000_000).is_ok());
    }
}
