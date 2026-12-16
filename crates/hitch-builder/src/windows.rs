//! Build a portable Windows To Go UEFI disk image (`os.img`) from an official Windows 10/11 ISO.
//!
//! Layout (GPT, UEFI, Microsoft-signed Secure Boot):
//! - Partition 1: 512 MiB FAT32 EFI System Partition (`ef00`, `hitch-esp`)
//! - Partition 2: 16 MiB Microsoft Reserved (`0c01`, MSR)
//! - Partition 3: NTFS Windows partition (`0700`, `hitch-win`)
//!
//! Portable Windows To Go settings (following standard Microsoft WTG & Rufus practices):
//! - `PortableOperatingSystem = 1` in `HKLM\SYSTEM\ControlSet001\Control`
//! - `SanPolicy = 4` (`OfflineInternal`) in `HKLM\SYSTEM\ControlSet001\Services\partmgr\Parameters`
//!   (portable drives; the unattend.xml's `offlineServicing` pass never runs from Panther)
//!   so the host PC's internal disks stay offline and untouched
//! - `BypassNRO = 1` and `LabConfig` checks in `specialize` so Windows 11 boots on any host PC
//!   and lets the user create an offline local account
//! - OOBE behavior follows Hitch's Accounts choice:
//!   - `AskOnFirstBoot`: keeps Windows OOBE active (with `BypassNRO = 1`)
//!   - Preset account: skips OOBE (`SkipUserOOBE` / `SkipMachineOOBE`) and pre-creates the local
//!     account, hostname, and locale so the drive boots straight to the desktop.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use hitch_core::protocol::BuildEvent;

use crate::host::{Cmd, Host};
use crate::{bcd, togo};

pub const STEPS: &[&str] = &[
    "Reading the Windows ISO",
    "Creating the disk image",
    "Applying the Windows image",
    "Configuring Windows To Go",
    "Installing UEFI bootloader",
    "Finishing the disk image",
];

/// Default sparse/fixed image size (24 GiB — fits Windows 11 Pro with headroom for first boot).
pub const DEFAULT_IMAGE_SIZE_MIB: u64 = 24 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WimEdition {
    pub index: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetAccount {
    pub username: String,
    pub full_name: Option<String>,
    pub password: String,
    pub admin: bool,
    pub force_password_change: bool,
}

#[derive(Debug, Clone)]
pub struct WindowsBuild {
    pub iso: PathBuf,
    pub out: PathBuf,
    pub work: PathBuf,
    /// WIM/ESD edition index (1-based). `None` picks Pro if present, otherwise 1.
    pub edition_index: Option<u32>,
    /// Locale such as `en_US` or `de_DE`.
    pub lang: String,
    /// Optional computer name (sanitized to <= 15 NetBIOS chars).
    pub hostname: Option<String>,
    /// Optional Windows timezone name (e.g. `Bangladesh Standard Time`).
    pub timezone: Option<String>,
    /// `Some(...)` skips OOBE and pre-creates the account; `None` keeps OOBE with `BypassNRO=1`.
    pub preset_account: Option<PresetAccount>,
    /// When true ("This PC only"), skips `PortableOperatingSystem=1` so Windows Update allows
    /// major in-place feature upgrades (e.g. 23H2 -> 24H2).
    pub this_pc: bool,
    /// Image size in MiB (defaults to `DEFAULT_IMAGE_SIZE_MIB`).
    pub size_mib: u64,
}

#[derive(Debug, Clone)]
pub struct Built {
    pub image: PathBuf,
    pub size_bytes: u64,
    pub system: String,
}

pub fn build(
    req: &WindowsBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    let mut cx = Ctx {
        host,
        emit,
        step: 0,
        undo: Undo::default(),
    };
    let result = if cfg!(windows) {
        build_on_windows(req, &mut cx)
    } else {
        build_on_linux(req, &mut cx)
    };
    if result.is_err() {
        let _ = cx.undo.unwind_to(0, cx.host, cx.emit, false);
        if parse_physical_drive_number(&req.out).is_none() && !is_linux_block_device(&req.out) {
            let _ = cx.host.remove_file(&req.out);
        }
    }
    result
}

struct Ctx<'a> {
    host: &'a mut dyn Host,
    emit: &'a mut dyn FnMut(BuildEvent),
    step: usize,
    undo: Undo,
}

impl Ctx<'_> {
    fn next_step(&mut self) {
        self.step += 1;
        let label = STEPS
            .get(self.step - 1)
            .copied()
            .unwrap_or("Working")
            .to_string();
        (self.emit)(BuildEvent::Step {
            index: self.step as u32,
            total: STEPS.len() as u32,
            label,
        });
    }

    fn log(&mut self, line: impl Into<String>) {
        (self.emit)(BuildEvent::Log { line: line.into() });
    }

    fn run(&mut self, cmd: Cmd) -> Result<String> {
        (self.emit)(BuildEvent::Log {
            line: format!("$ {}", cmd.line()),
        });
        self.host.run(&cmd)
    }

    fn run_dism_progress(&mut self, cmd: Cmd) -> Result<String> {
        (self.emit)(BuildEvent::Log {
            line: format!("$ {}", cmd.line()),
        });
        let emit = &mut *self.emit;
        let mut last: Option<u8> = None;
        let mut buf = String::new();
        self.host.run_with_progress(&cmd, &mut |chunk| {
            buf.push_str(chunk);
            while let Some(pos) = buf.find(['\r', '\n']) {
                let line = &buf[..pos];
                if let Some(pct) = parse_dism_percent(line)
                    && last.is_none_or(|prev| pct > prev)
                {
                    last = Some(pct);
                    emit(BuildEvent::Progress { percent: pct });
                }
                buf.drain(..=pos);
            }
            if let Some(pct) = parse_dism_percent(&buf)
                && last.is_none_or(|prev| pct > prev)
            {
                last = Some(pct);
                emit(BuildEvent::Progress { percent: pct });
            }
        })
    }

    fn mount(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo.push(Cmd::new("umount").arg(s(target)));
        Ok(())
    }
}

#[derive(Default)]
struct Undo {
    actions: Vec<Cmd>,
}

impl Undo {
    fn push(&mut self, cmd: Cmd) {
        self.actions.push(cmd);
    }

    fn unwind_to(
        &mut self,
        mark: usize,
        host: &mut dyn Host,
        emit: &mut dyn FnMut(BuildEvent),
        strict: bool,
    ) -> Result<()> {
        let mut first_err = None;
        while self.actions.len() > mark {
            let cmd = self.actions.pop().unwrap();
            emit(BuildEvent::Log {
                line: format!("$ {}", cmd.line()),
            });
            if let Err(e) = host.run(&cmd)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        if strict && let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

/// Native Windows host build: mounts the ISO, creates a fixed VHD via `diskpart`, applies
/// `install.wim`/`install.esd` with `dism`, writes `PortableOperatingSystem = 1` + `unattend.xml`,
/// installs Microsoft-signed UEFI boot files via `bcdboot`, and strips the 512-byte VHD footer to
/// produce a raw `os.img`.
fn build_on_windows(req: &WindowsBuild, cx: &mut Ctx) -> Result<Built> {
    let size_mib = req.size_mib.max(16 * 1024);
    let vhd_path = req.work.join("wtg.vhd");
    cx.host.create_dir_all(&req.work)?;

    // 1. Reading the Windows ISO
    cx.next_step();
    let iso_s = req.iso.to_string_lossy().to_string();
    let mount_ps = format!(
        "$img = Mount-DiskImage -ImagePath '{}' -PassThru; \
         ($img | Get-Volume).DriveLetter",
        ps_escape(&iso_s)
    );
    let iso_letter = cx
        .run(Cmd::new("powershell").args(["-NoProfile", "-Command", &mount_ps]))?
        .trim()
        .to_string();
    if iso_letter.is_empty() {
        bail!("could not mount Windows ISO {}", req.iso.display());
    }
    cx.undo.push(Cmd::new("powershell").args([
        "-NoProfile",
        "-Command",
        &format!("Dismount-DiskImage -ImagePath '{}'", ps_escape(&iso_s)),
    ]));

    let wim_wim = PathBuf::from(format!("{iso_letter}:\\sources\\install.wim"));
    let wim_esd = PathBuf::from(format!("{iso_letter}:\\sources\\install.esd"));
    let wim_path = if cx.host.exists(&wim_wim) {
        wim_wim
    } else if cx.host.exists(&wim_esd) {
        wim_esd
    } else {
        bail!("Windows ISO does not contain sources\\install.wim or sources\\install.esd");
    };

    let info_out = cx.run(Cmd::new("dism").args([
        "/English",
        "/Get-WimInfo",
        &format!("/WimFile:{}", wim_path.display()),
    ]))?;
    let editions = parse_wim_editions(&info_out);
    let (index, edition_name) = pick_edition(&editions, req.edition_index);
    cx.log(format!(
        "selected Windows edition [{index}]: {edition_name}"
    ));

    // 2. Creating the disk image (direct to physical drive, or fixed VHD via diskpart)
    cx.next_step();
    let direct_disk = parse_physical_drive_number(&req.out);
    let (esp_letter, win_letter) = pick_free_drive_letters(cx)?;
    let dp_create = req.work.join("create.txt");
    let dp_detach = req.work.join("detach.txt");
    let vhd_s = vhd_path.to_string_lossy().to_string();
    if let Some(disk_num) = direct_disk {
        cx.log(format!(
            "writing Windows To Go directly to PhysicalDrive{disk_num} (no temp image)"
        ));
        cx.host.write_file(
            &dp_create,
            &format!(
                "select disk {disk_num}\r\n\
                 clean\r\n\
                 convert gpt\r\n\
                 create partition efi size=512\r\n\
                 format quick fs=fat32 label=\"HITCH-ESP\"\r\n\
                 assign letter={esp_letter}\r\n\
                 create partition msr size=16\r\n\
                 create partition primary\r\n\
                 format quick fs=ntfs label=\"HITCH-WIN\"\r\n\
                 assign letter={win_letter}\r\n"
            ),
            0o644,
        )?;
        cx.host.write_file(
            &dp_detach,
            &format!(
                "select volume {esp_letter}\r\nremove letter={esp_letter}\r\n\
                 select volume {win_letter}\r\nremove letter={win_letter}\r\n"
            ),
            0o644,
        )?;
    } else {
        let _ = cx.host.remove_file(&vhd_path);
        cx.host.write_file(
            &dp_create,
            &format!(
                "create vdisk file=\"{vhd_s}\" maximum={size_mib} type=fixed\r\n\
                 select vdisk file=\"{vhd_s}\"\r\n\
                 attach vdisk\r\n\
                 convert gpt\r\n\
                 create partition efi size=512\r\n\
                 format quick fs=fat32 label=\"HITCH-ESP\"\r\n\
                 assign letter={esp_letter}\r\n\
                 create partition msr size=16\r\n\
                 create partition primary\r\n\
                 format quick fs=ntfs label=\"HITCH-WIN\"\r\n\
                 assign letter={win_letter}\r\n"
            ),
            0o644,
        )?;
        cx.host.write_file(
            &dp_detach,
            &format!("select vdisk file=\"{vhd_s}\"\r\ndetach vdisk\r\n"),
            0o644,
        )?;
    }
    cx.run(Cmd::new("diskpart").args(["/s", &dp_create.to_string_lossy()]))?;
    cx.undo
        .push(Cmd::new("diskpart").args(["/s", &dp_detach.to_string_lossy()]));

    // 3. Applying the Windows image
    cx.next_step();
    cx.run_dism_progress(Cmd::new("dism").args([
        "/English",
        "/Apply-Image",
        &format!("/ImageFile:{}", wim_path.display()),
        &format!("/Index:{index}"),
        &format!("/ApplyDir:{win_letter}:\\"),
    ]))?;

    // 4. Configuring Windows To Go (PortableOperatingSystem unless This-PC mode + unattend.xml)
    cx.next_step();
    if !req.this_pc {
        let sys_hive = format!("{win_letter}:\\Windows\\System32\\config\\SYSTEM");
        cx.run(Cmd::new("reg").args(["load", "HKLM\\HITCH_WTG_SYS", &sys_hive]))?;
        let reg_res = cx
            .run(Cmd::new("reg").args([
                "add",
                "HKLM\\HITCH_WTG_SYS\\ControlSet001\\Control",
                "/v",
                "PortableOperatingSystem",
                "/t",
                "REG_DWORD",
                "/d",
                "1",
                "/f",
            ]))
            .and_then(|_| {
                // The host PC's own disks start offline (SanPolicy 4, OfflineInternal). The
                // unattend.xml's offlineServicing pass never runs from Panther, so it goes into
                // the registry directly, as `dism /Apply-Unattend` would put it.
                cx.run(Cmd::new("reg").args([
                    "add",
                    "HKLM\\HITCH_WTG_SYS\\ControlSet001\\Services\\partmgr\\Parameters",
                    "/v",
                    "SanPolicy",
                    "/t",
                    "REG_DWORD",
                    "/d",
                    "4",
                    "/f",
                ]))
            });
        let _ = cx.run(Cmd::new("reg").args(["unload", "HKLM\\HITCH_WTG_SYS"]));
        reg_res?;
    }

    let panther = PathBuf::from(format!("{win_letter}:\\Windows\\Panther"));
    cx.host.create_dir_all(&panther)?;
    let xml = unattend_xml(req);
    cx.host
        .write_file(&panther.join("unattend.xml"), &xml, 0o644)?;

    // 5. Installing UEFI bootloader (Microsoft-signed, Secure Boot on; /d keeps current default OS)
    cx.next_step();
    cx.run(Cmd::new("bcdboot").args([
        &format!("{win_letter}:\\Windows"),
        "/s",
        &format!("{esp_letter}:"),
        "/f",
        "UEFI",
        "/d",
    ]))?;

    // 6. Finishing the disk image: detach VHD (or unassign letters on direct drive)
    cx.next_step();
    cx.undo.unwind_to(0, cx.host, cx.emit, true)?;
    let raw_size = size_mib * 1024 * 1024;
    if direct_disk.is_none() {
        let strip_ps = format!(
            "$fs = [System.IO.File]::Open('{}', 'Open', 'ReadWrite'); \
             try {{ if ($fs.Length -gt {}) {{ $fs.SetLength({}) }} }} finally {{ $fs.Close() }}; \
             Move-Item -Force '{}' '{}'",
            ps_escape(&vhd_s),
            raw_size,
            raw_size,
            ps_escape(&vhd_s),
            ps_escape(&req.out.to_string_lossy()),
        );
        cx.run(Cmd::new("powershell").args(["-NoProfile", "-Command", &strip_ps]))?;
    }

    Ok(Built {
        image: req.out.clone(),
        size_bytes: raw_size,
        system: edition_name,
    })
}

/// Linux host build: uses `wimlib-imagex` + `mkfs.ntfs` + `ntfs-3g` to apply `install.wim` or
/// `install.esd`, install Microsoft-signed UEFI boot files, and inject `unattend.xml`.
fn build_on_linux(req: &WindowsBuild, cx: &mut Ctx) -> Result<Built> {
    let size_mib = req.size_mib.max(16 * 1024);
    let size_bytes = size_mib * 1024 * 1024;
    let iso_mnt = req.work.join("iso");
    let win_mnt = req.work.join("win");
    let esp_mnt = req.work.join("esp");

    // 1. Reading the Windows ISO
    cx.next_step();
    cx.mount(&["-o", "loop,ro", &s(&req.iso)], &iso_mnt)?;
    let wim_path = ["sources/install.wim", "sources/install.esd"]
        .into_iter()
        .map(|p| iso_mnt.join(p))
        .find(|p| cx.host.exists(p))
        .ok_or_else(|| {
            anyhow!("Windows ISO does not contain sources/install.wim or sources/install.esd")
        })?;
    let info_out = cx.run(Cmd::new("wimlib-imagex").args(["info", &s(&wim_path)]))?;
    let editions = parse_wim_editions(&info_out);
    let (index, edition_name) = pick_edition(&editions, req.edition_index);
    cx.log(format!(
        "selected Windows edition [{index}]: {edition_name}"
    ));

    // 2. Creating the disk image (GPT: ESP + MSR + NTFS)
    cx.next_step();
    let direct_dev = is_linux_block_device(&req.out);
    if direct_dev {
        cx.log(format!(
            "writing Windows To Go directly to {} (no temp image)",
            req.out.display()
        ));
    } else {
        cx.run(Cmd::new("truncate").args(["-s", &size_bytes.to_string(), &s(&req.out)]))?;
    }
    // The BCD names partitions by GUID, so they are chosen here (the writer swaps them in the
    // BCD too when it gives a drive new ones).
    let guid = || hitch_core::gpt::random_guid().map_err(|e| anyhow!("{e}"));
    let (disk_guid, esp_guid, win_guid) = (guid()?, guid()?, guid()?);
    let gs = hitch_core::gpt::guid_string;
    cx.run(Cmd::new("sgdisk").args([
        "--clear",
        &format!("--disk-guid={}", gs(&disk_guid)),
        &format!("--new=1:1MiB:+{}MiB", togo::ESP_SIZE_MIB),
        &format!("--partition-guid=1:{}", gs(&esp_guid)),
        "--typecode=1:ef00",
        &format!("--change-name=1:{}", togo::ESP_LABEL),
        "--new=2:0:+16MiB",
        "--typecode=2:0c01",
        "--change-name=2:Microsoft reserved partition",
        "--new=3:0:0",
        &format!("--partition-guid=3:{}", gs(&win_guid)),
        "--typecode=3:0700",
        "--change-name=3:hitch-win",
        &s(&req.out),
    ]))?;
    let (esp_part, win_part) = if direct_dev {
        let dev = s(&req.out);
        let _ = cx.run(Cmd::new("partprobe").arg(&dev));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        (linux_partition_path(&dev, 1), linux_partition_path(&dev, 3))
    } else {
        let loop_dev = cx
            .run(Cmd::new("losetup").args(["--find", "--show", "--partscan", &s(&req.out)]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &loop_dev]));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        (format!("{loop_dev}p1"), format!("{loop_dev}p3"))
    };
    cx.run(Cmd::new("mkfs.vfat").args(["-F", "32", "-n", togo::ESP_FAT_LABEL, &esp_part]))?;
    cx.run(Cmd::new("mkfs.ntfs").args(["-Q", "-F", "-L", "HITCH-WIN", &win_part]))?;

    // 3. Applying the Windows image
    cx.next_step();
    cx.run_dism_progress(Cmd::new("wimlib-imagex").args([
        "apply",
        &s(&wim_path),
        &index.to_string(),
        &win_part,
    ]))?;

    // 4. Configuring Windows To Go
    cx.next_step();
    cx.mount(&["-t", "ntfs-3g", &win_part], &win_mnt)?;
    let panther = win_mnt.join("Windows/Panther");
    cx.host.create_dir_all(&panther)?;
    let xml = unattend_xml(req);
    cx.host
        .write_file(&panther.join("unattend.xml"), &xml, 0o644)?;

    // Set PortableOperatingSystem = 1 in offline SYSTEM hive unless "This PC only" mode is chosen
    // (unattend.xml also reinforces it during the specialize pass).
    let sys_hive = win_mnt.join("Windows/System32/config/SYSTEM");
    if !req.this_pc && cx.host.exists(&sys_hive) {
        let reg_patch = req.work.join("wtg.reg");
        cx.host.write_file(
            &reg_patch,
            "Windows Registry Editor Version 5.00\r\n\r\n\
             [HKEY_LOCAL_MACHINE\\SYSTEM\\ControlSet001\\Control]\r\n\
             \"PortableOperatingSystem\"=dword:00000001\r\n\r\n\
             [HKEY_LOCAL_MACHINE\\SYSTEM\\ControlSet001\\Services\\partmgr\\Parameters]\r\n\
             \"SanPolicy\"=dword:00000004\r\n",
            0o644,
        )?;
        cx.run(Cmd::new("hivexregedit").args([
            "--merge",
            "--prefix=HKEY_LOCAL_MACHINE\\SYSTEM",
            &s(&sys_hive),
            &s(&reg_patch),
        ]))?;
    }

    // 5. Installing UEFI bootloader
    cx.next_step();
    cx.mount(&[&esp_part], &esp_mnt)?;
    let boot_efi_dir = esp_mnt.join("EFI/Boot");
    let ms_boot_dir = esp_mnt.join("EFI/Microsoft/Boot");
    cx.host.create_dir_all(&boot_efi_dir)?;
    cx.host.create_dir_all(&ms_boot_dir)?;

    // As bcdboot does: the whole Windows/Boot/EFI folder (boot manager, memtest, languages),
    // the fonts, and the boot manager again on the removable path.
    let boot_src = win_mnt.join("Windows/Boot/EFI");
    let bootmgfw = boot_src.join("bootmgfw.efi");
    if !cx.host.exists(&bootmgfw) {
        bail!("applied Windows image is missing Windows/Boot/EFI/bootmgfw.efi");
    }
    cx.run(Cmd::new("cp").args(["-r", &format!("{}/.", s(&boot_src)), &s(&ms_boot_dir)]))?;
    cx.run(Cmd::new("cp").args([&s(&bootmgfw), &s(&boot_efi_dir.join("bootx64.efi"))]))?;
    let fonts_src = win_mnt.join("Windows/Boot/Fonts");
    if cx.host.exists(&fonts_src) {
        let _ = cx.run(Cmd::new("cp").args(["-r", &s(&fonts_src), &s(&ms_boot_dir)]));
    }
    // The BCD: the image's own template with bcdboot's objects for this drive. (The ISO's BCD
    // is the installer's and stops at 0xc000000f.)
    let template = win_mnt.join("Windows/System32/config/BCD-Template");
    if !cx.host.exists(&template) {
        bail!("applied Windows image is missing Windows/System32/config/BCD-Template");
    }
    let locale = [windows_locale(&req.lang), "en-US".to_string()]
        .into_iter()
        .find(|l| cx.host.exists(&boot_src.join(l).join("bootmgfw.efi.mui")))
        .unwrap_or_else(|| "en-US".to_string())
        .to_lowercase();
    let store = bcd::BcdDrive {
        disk: disk_guid,
        esp: esp_guid,
        windows: win_guid,
        loader: guid()?,
        resume: guid()?,
        locale,
        description: bcd::menu_name(&edition_name),
    };
    let bcd_path = ms_boot_dir.join("BCD");
    let bcd_reg = req.work.join("bcd.reg");
    cx.host.write_file(&bcd_reg, &bcd::reg(&store), 0o644)?;
    cx.run(Cmd::new("cp").args([&s(&template), &s(&bcd_path)]))?;
    cx.run(Cmd::new("hivexregedit").args([
        "--merge",
        &format!("--prefix={}", bcd::PREFIX),
        &s(&bcd_path),
        &s(&bcd_reg),
    ]))?;

    // 6. Finishing the disk image
    cx.next_step();
    cx.undo.unwind_to(0, cx.host, cx.emit, true)?;

    Ok(Built {
        image: req.out.clone(),
        size_bytes,
        system: edition_name,
    })
}

/// Extract an integer percentage (`0..=100`) from a DISM progress line such as
/// `[========================== 45.3%                          ]`.
pub fn parse_dism_percent(text: &str) -> Option<u8> {
    let pct_pos = text.rfind('%')?;
    let before = &text[..pct_pos];
    let start = before
        .rfind(|c: char| !c.is_ascii_digit() && c != '.')
        .map_or(0, |i| i + 1);
    let num: f32 = before[start..].parse().ok()?;
    if (0.0..=100.0).contains(&num) {
        Some(num.floor() as u8)
    } else {
        None
    }
}

/// True when `path` is a Linux block device node such as `/dev/sdb` or `/dev/nvme0n1`.
pub fn is_linux_block_device(path: &Path) -> bool {
    path.to_string_lossy().starts_with("/dev/")
}

/// Partition device path for a Linux disk (`/dev/sdb` -> `/dev/sdb1`, `/dev/nvme0n1` -> `/dev/nvme0n1p1`).
pub fn linux_partition_path(dev: &str, part: u32) -> String {
    if dev.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        format!("{dev}p{part}")
    } else {
        format!("{dev}{part}")
    }
}

/// Extract disk number `N` from a Windows physical drive path like `\\.\PhysicalDrive2`.
pub fn parse_physical_drive_number(path: &Path) -> Option<u32> {
    let raw = path.to_string_lossy();
    let lower = raw.to_ascii_lowercase();
    let rest = lower.strip_prefix(r"\\.\physicaldrive")?;
    if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn pick_free_drive_letters(cx: &mut Ctx) -> Result<(String, String)> {
    let out = cx.run(Cmd::new("powershell").args([
        "-NoProfile",
        "-Command",
        "$used = (Get-PSDrive -PSProvider FileSystem).Name; \
         [char[]]([char]'Z'..[char]'K') | Where-Object { $used -notcontains $_ } | Select-Object -First 2",
    ]))?;
    let letters: Vec<String> = out
        .lines()
        .map(str::trim)
        .filter(|l| l.len() == 1 && l.chars().all(|c| c.is_ascii_alphabetic()))
        .map(|l| l.to_ascii_uppercase())
        .collect();
    if letters.len() < 2 {
        bail!("need two free Windows drive letters to build Windows To Go");
    }
    Ok((letters[0].clone(), letters[1].clone()))
}

/// Parse edition indices and names from `dism /Get-WimInfo` or `wimlib-imagex info`.
pub fn parse_wim_editions(output: &str) -> Vec<WimEdition> {
    let mut editions = Vec::new();
    let mut current_idx: Option<u32> = None;
    for line in output.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Index") {
            let val = rest.trim_start_matches([' ', ':']);
            current_idx = val.parse::<u32>().ok();
        } else if let Some(rest) = t.strip_prefix("Name")
            && let Some(idx) = current_idx
        {
            let name = rest.trim_start_matches([' ', ':']).trim();
            if !name.is_empty() {
                editions.push(WimEdition {
                    index: idx,
                    name: name.to_string(),
                });
                current_idx = None;
            }
        }
    }
    editions
}

pub fn pick_edition(editions: &[WimEdition], requested: Option<u32>) -> (u32, String) {
    if let Some(idx) = requested {
        if let Some(e) = editions.iter().find(|e| e.index == idx) {
            return (e.index, e.name.clone());
        }
        return (idx, format!("Windows (edition {idx})"));
    }
    if let Some(pro) = editions.iter().find(|e| {
        e.name.contains("Pro") && !e.name.contains("Pro N") && !e.name.contains("Workstations")
    }) {
        return (pro.index, pro.name.clone());
    }
    if let Some(first) = editions.first() {
        return (first.index, first.name.clone());
    }
    (1, "Windows To Go".to_string())
}

/// Generate `Windows\Panther\unattend.xml` for Windows To Go.
///
/// - Always sets `SanPolicy = 4` (`OfflineInternal`), `PortableOperatingSystem = 1`, `BypassNRO = 1`,
///   and `LabConfig` hardware bypasses so Windows 11 boots on any host PC.
/// - When `preset_account` is `Some(_)`, skips OOBE (`SkipUserOOBE` + `SkipMachineOOBE`) and
///   pre-creates the local account.
/// - When `preset_account` is `None`, keeps Windows's own OOBE active (with `BypassNRO = 1`).
pub fn unattend_xml(req: &WindowsBuild) -> String {
    let locale = windows_locale(&req.lang);
    let computer_name = req
        .hostname
        .as_deref()
        .map(sanitize_netbios)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HITCH-WIN".to_string());
    let tz_xml = req
        .timezone
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(|tz| format!("      <TimeZone>{}</TimeZone>\n", xml_escape(tz)))
        .unwrap_or_default();

    let (oobe_block, accounts_block) = match &req.preset_account {
        Some(acc) => {
            let group = if acc.admin { "Administrators" } else { "Users" };
            let display = acc.full_name.as_deref().unwrap_or(&acc.username);
            let oobe = "\
      <OOBE>\n\
        <HideEULAPage>true</HideEULAPage>\n\
        <HideLocalAccountScreen>true</HideLocalAccountScreen>\n\
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>\n\
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>\n\
        <ProtectYourPC>3</ProtectYourPC>\n\
        <SkipMachineOOBE>true</SkipMachineOOBE>\n\
        <SkipUserOOBE>true</SkipUserOOBE>\n\
      </OOBE>\n";
            let first_logon = if acc.force_password_change {
                format!(
                    "\
      <FirstLogonCommands>\n\
        <SynchronousCommand wcm:action=\"add\">\n\
          <Order>1</Order>\n\
          <CommandLine>cmd /c net user \"{}\" /logonpasswordchg:yes</CommandLine>\n\
          <Description>Require password change on next login</Description>\n\
        </SynchronousCommand>\n\
      </FirstLogonCommands>\n",
                    xml_escape(&acc.username)
                )
            } else {
                String::new()
            };
            let acct = format!(
                "\
      <UserAccounts>\n\
        <LocalAccounts>\n\
          <LocalAccount wcm:action=\"add\">\n\
            <Name>{}</Name>\n\
            <DisplayName>{}</DisplayName>\n\
            <Group>{group}</Group>\n\
            <Password>\n\
              <Value>{}</Value>\n\
              <PlainText>true</PlainText>\n\
            </Password>\n\
          </LocalAccount>\n\
        </LocalAccounts>\n\
      </UserAccounts>\n\
{first_logon}",
                xml_escape(&acc.username),
                xml_escape(display),
                xml_escape(&acc.password),
            );
            (oobe.to_string(), acct)
        }
        None => {
            // Keep Windows's own OOBE active so the user creates their account on first start
            // (with BypassNRO=1 set in specialize so an offline local account is allowed).
            let oobe = "\
      <OOBE>\n\
        <HideEULAPage>true</HideEULAPage>\n\
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>\n\
      </OOBE>\n";
            (oobe.to_string(), String::new())
        }
    };

    let portable_cmd = if req.this_pc {
        String::new()
    } else {
        "\
        <RunSynchronousCommand wcm:action=\"add\">\n\
          <Order>1</Order>\n\
          <Path>reg add HKLM\\SYSTEM\\CurrentControlSet\\Control /v PortableOperatingSystem /t REG_DWORD /d 1 /f</Path>\n\
        </RunSynchronousCommand>\n"
            .to_string()
    };

    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<unattend xmlns=\"urn:schemas-microsoft-com:unattend\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n\
  <settings pass=\"offlineServicing\">\n\
    <component name=\"Microsoft-Windows-PartitionManager\" processorArchitecture=\"amd64\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
      <SanPolicy>4</SanPolicy>\n\
    </component>\n\
  </settings>\n\
  <settings pass=\"specialize\">\n\
    <component name=\"Microsoft-Windows-Shell-Setup\" processorArchitecture=\"amd64\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
      <ComputerName>{}</ComputerName>\n\
{tz_xml}\
    </component>\n\
    <component name=\"Microsoft-Windows-Deployment\" processorArchitecture=\"amd64\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
      <RunSynchronous>\n\
{portable_cmd}\
        <RunSynchronousCommand wcm:action=\"add\">\n\
          <Order>2</Order>\n\
          <Path>reg add HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path>\n\
        </RunSynchronousCommand>\n\
        <RunSynchronousCommand wcm:action=\"add\">\n\
          <Order>3</Order>\n\
          <Path>reg add HKLM\\SYSTEM\\Setup\\LabConfig /v BypassTPMCheck /t REG_DWORD /d 1 /f</Path>\n\
        </RunSynchronousCommand>\n\
        <RunSynchronousCommand wcm:action=\"add\">\n\
          <Order>4</Order>\n\
          <Path>reg add HKLM\\SYSTEM\\Setup\\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f</Path>\n\
        </RunSynchronousCommand>\n\
        <RunSynchronousCommand wcm:action=\"add\">\n\
          <Order>5</Order>\n\
          <Path>reg add HKLM\\SYSTEM\\Setup\\LabConfig /v BypassRAMCheck /t REG_DWORD /d 1 /f</Path>\n\
        </RunSynchronousCommand>\n\
      </RunSynchronous>\n\
    </component>\n\
  </settings>\n\
  <settings pass=\"oobeSystem\">\n\
    <component name=\"Microsoft-Windows-International-Core\" processorArchitecture=\"amd64\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
      <InputLocale>{locale}</InputLocale>\n\
      <SystemLocale>{locale}</SystemLocale>\n\
      <UILanguage>{locale}</UILanguage>\n\
      <UserLocale>{locale}</UserLocale>\n\
    </component>\n\
    <component name=\"Microsoft-Windows-Shell-Setup\" processorArchitecture=\"amd64\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
{oobe_block}\
{accounts_block}\
    </component>\n\
  </settings>\n\
</unattend>\n",
        xml_escape(&computer_name),
    )
}

fn windows_locale(lang: &str) -> String {
    if let Some(full) = hitch_core::lang::full_locale(lang) {
        full.replace('_', "-")
    } else if lang.contains('_') {
        lang.replace('_', "-")
    } else if lang.contains('-') {
        lang.to_string()
    } else {
        "en-US".to_string()
    }
}

fn sanitize_netbios(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(15)
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn ps_escape(s: &str) -> String {
    s.replace('\'', "''")
}

fn s(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dism_and_wimlib_editions() {
        let dism = "\
Details for image : D:\\sources\\install.wim

Index : 1
Name : Windows 11 Home
Description : Windows 11 Home

Index : 6
Name : Windows 11 Pro
Description : Windows 11 Pro
";
        let eds = parse_wim_editions(dism);
        assert_eq!(eds.len(), 2);
        assert_eq!(eds[1].index, 6);
        assert_eq!(eds[1].name, "Windows 11 Pro");
        assert_eq!(pick_edition(&eds, None), (6, "Windows 11 Pro".into()));
        assert_eq!(pick_edition(&eds, Some(1)), (1, "Windows 11 Home".into()));
    }

    #[test]
    fn unattend_keeps_oobe_when_ask_and_skips_when_preset() {
        let base = WindowsBuild {
            iso: PathBuf::from("/win11.iso"),
            out: PathBuf::from("/out/os.img"),
            work: PathBuf::from("/w"),
            edition_index: None,
            lang: "de_DE".into(),
            hostname: Some("lab-win-1".into()),
            timezone: None,
            preset_account: None,
            this_pc: false,
            size_mib: DEFAULT_IMAGE_SIZE_MIB,
        };
        let ask_xml = unattend_xml(&base);
        assert!(ask_xml.contains("<SanPolicy>4</SanPolicy>"));
        assert!(ask_xml.contains("PortableOperatingSystem"));
        assert!(ask_xml.contains("BypassNRO"));
        assert!(ask_xml.contains("<UILanguage>de-DE</UILanguage>"));
        assert!(!ask_xml.contains("<SkipUserOOBE>true</SkipUserOOBE>"));

        let mut preset = base;
        preset.preset_account = Some(PresetAccount {
            username: "ada".into(),
            full_name: Some("Ada Lovelace".into()),
            password: "s3cr3t<&>".into(),
            admin: true,
            force_password_change: true,
        });
        let preset_xml = unattend_xml(&preset);
        assert!(preset_xml.contains("<SkipUserOOBE>true</SkipUserOOBE>"));
        assert!(preset_xml.contains("<Name>ada</Name>"));
        assert!(preset_xml.contains("<Value>s3cr3t&lt;&amp;&gt;</Value>"));
        assert!(preset_xml.contains("<Group>Administrators</Group>"));
        assert!(preset_xml.contains("/logonpasswordchg:yes"));
    }
}
