//! Drives on Windows: listed with PowerShell's `Get-Disk` (which says which disk Windows boots
//! from), written as `\\.\PhysicalDriveN` after every volume on them is locked and dismounted.

use anyhow::{Context, Result, anyhow, bail};
use hitch_core::{Bus, Drive, DriveId, Layout, PartitionTable};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::File;
use std::process::Command;
use std::sync::Mutex;

/// One disk as the PowerShell script reports it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Disk {
    pub number: u32,
    #[serde(default)]
    pub name: Option<String>,
    pub size: u64,
    /// `MSFT_Disk.BusType`: a number, or its name, depending on how PowerShell renders it.
    #[serde(default)]
    pub bus: serde_json::Value,
    #[serde(default)]
    pub boot: bool,
    #[serde(default)]
    pub system: bool,
    #[serde(default)]
    pub sector: u32,
    #[serde(default)]
    pub partitions: u32,
    /// `MSFT_Disk.PartitionStyle`: RAW, MBR or GPT (a number or its name).
    #[serde(default)]
    pub style: serde_json::Value,
    /// `MSFT_Disk.LargestFreeExtent`, in bytes.
    #[serde(default)]
    pub free: u64,
    /// The largest NTFS partition's size, in bytes (0: none).
    #[serde(default)]
    pub ntfs: u64,
    /// What that partition's file system holds, in bytes.
    #[serde(default)]
    pub ntfs_used: Option<u64>,
    #[serde(default)]
    pub letters: Vec<String>,
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default)]
    pub file_systems: Vec<String>,
}

/// Disks, with what writing needs that `Drive` does not carry.
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$out = foreach ($d in Get-Disk) {
    $parts = @(Get-Partition -DiskNumber $d.Number -ErrorAction SilentlyContinue)
    $vols = @($parts | Get-Volume -ErrorAction SilentlyContinue)
    $ntfs = @($parts | ForEach-Object {
        $p = $_
        $v = $p | Get-Volume -ErrorAction SilentlyContinue
        if ($v -and $v.FileSystem -eq 'NTFS') {
            [pscustomobject]@{ Size = [uint64]$p.Size; Used = [uint64]($v.Size - $v.SizeRemaining) }
        }
    } | Sort-Object Size -Descending | Select-Object -First 1)
    [pscustomobject]@{
        Number      = [int]$d.Number
        Name        = [string]$d.FriendlyName
        Size        = [uint64]$d.Size
        Bus         = "$($d.BusType)"
        Boot        = [bool]$d.IsBoot
        System      = [bool]$d.IsSystem
        Sector      = [int]$d.LogicalSectorSize
        Partitions  = $parts.Count
        Style       = "$($d.PartitionStyle)"
        Free        = [uint64]$d.LargestFreeExtent
        Ntfs        = $(if ($ntfs) { $ntfs[0].Size } else { [uint64]0 })
        NtfsUsed    = $(if ($ntfs) { $ntfs[0].Used } else { $null })
        Letters     = @($parts | Where-Object { $_.DriveLetter } | ForEach-Object { [string]$_.DriveLetter })
        Volumes     = @($parts | ForEach-Object { $_.AccessPaths } | Where-Object { $_ -like '\\?\Volume*' })
        FileSystems = @($vols | ForEach-Object { [string]$_.FileSystem } | Where-Object { $_ })
    }
}
ConvertTo-Json -InputObject @($out) -Depth 3 -Compress
"#;

/// What the last listing said about each disk, for the checks before writing.
static LAST: Mutex<Option<HashMap<String, Disk>>> = Mutex::new(None);

pub fn drive_path(number: u32) -> String {
    format!(r"\\.\PhysicalDrive{number}")
}

pub fn list_drives() -> Result<Vec<Drive>> {
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            SCRIPT,
        ])
        .output()
        .context("running PowerShell to list disks")?;
    if !out.status.success() {
        bail!(
            "listing disks failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let disks = parse(&String::from_utf8_lossy(&out.stdout))?;
    let drives = disks.iter().map(to_drive).collect();
    *LAST.lock().unwrap() = Some(
        disks
            .into_iter()
            .map(|d| (drive_path(d.number), d))
            .collect(),
    );
    Ok(drives)
}

pub fn parse(json: &str) -> Result<Vec<Disk>> {
    let json = json.trim();
    if json.is_empty() {
        return Ok(Vec::new());
    }
    let disks: Vec<Disk> = serde_json::from_str(json).context("reading the disk list")?;
    // Card readers without a card report no size.
    Ok(disks.into_iter().filter(|d| d.size > 0).collect())
}

fn bus(v: &serde_json::Value) -> Bus {
    let s = match v {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        _ => String::new(),
    };
    // MSFT_Disk.BusType: 3 ATA, 7 USB, 11 SATA, 12 SD, 13 MMC, 17 NVMe.
    match s.to_ascii_lowercase().as_str() {
        "7" | "usb" => Bus::Usb,
        "3" | "11" | "ata" | "sata" => Bus::Sata,
        "17" | "nvme" => Bus::Nvme,
        _ => Bus::Other,
    }
}

pub fn to_drive(d: &Disk) -> Drive {
    let bus = bus(&d.bus);
    let sd = matches!(
        &d.bus,
        serde_json::Value::String(s) if s.eq_ignore_ascii_case("sd") || s == "12" || s == "13"
    ) || matches!(&d.bus, serde_json::Value::Number(n) if n.as_u64() == Some(12) || n.as_u64() == Some(13));
    let mut warnings = Vec::new();
    if d.partitions > 0 {
        warnings.push(format!("{} partitions", d.partitions));
    }
    if d.file_systems
        .iter()
        .any(|f| f.eq_ignore_ascii_case("ntfs") || f.eq_ignore_ascii_case("refs"))
    {
        warnings.push("Contains Windows or NTFS data".into());
    }
    let mountpoints: Vec<String> = d.letters.iter().map(|l| format!("{l}:\\")).collect();
    Drive {
        id: DriveId(drive_path(d.number)),
        model: d
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("Unknown drive")
            .to_string(),
        size_bytes: d.size,
        bus,
        removable: bus == Bus::Usb || sd,
        // The disk Windows started from, or that holds its boot files.
        is_system_disk: d.boot || d.system,
        mountpoints,
        warnings,
        layout: layout_of(d),
    }
}

/// The partition table and the largest free stretch (whole MiB), as Windows reports them.
fn layout_of(d: &Disk) -> Option<Layout> {
    let s = match &d.style {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.to_ascii_lowercase(),
        _ => return None,
    };
    // MSFT_Disk.PartitionStyle: 0 RAW, 1 MBR, 2 GPT.
    let (table, free) = match s.as_str() {
        "0" | "raw" => (
            PartitionTable::None,
            hitch_core::drive::largest_free(d.size, &[]),
        ),
        "1" | "mbr" => (PartitionTable::Mbr, d.free),
        "2" | "gpt" => (PartitionTable::Gpt, d.free),
        _ => return None,
    };
    Some(Layout {
        table,
        largest_free_bytes: free / (1 << 20) * (1 << 20),
        shrinkable_bytes: d.ntfs,
        shrinkable_used_bytes: d.ntfs_used,
        shrinkable_fs: (d.ntfs > 0).then(|| "ntfs".into()),
    })
}

fn last(drive: &Drive) -> Result<std::sync::MutexGuard<'static, Option<HashMap<String, Disk>>>> {
    let g = LAST.lock().unwrap();
    if g.as_ref().is_none_or(|m| !m.contains_key(&drive.id.0)) {
        bail!("{} was not in the disk list", drive.id.0);
    }
    Ok(g)
}

pub fn check_sector_size(drive: &Drive) -> Result<()> {
    let g = last(drive)?;
    let d = &g.as_ref().unwrap()[&drive.id.0];
    match d.sector {
        512 => Ok(()),
        other => bail!(
            "{} uses {other}-byte sectors; Hitch can only write drives with 512-byte sectors",
            drive.id.0
        ),
    }
}

/// Volumes locked and dismounted for the write; they stay locked until this is dropped.
pub struct Locked {
    /// Never read: holding the handles is what keeps the volumes locked.
    _handles: Vec<Handle>,
}

struct Handle(windows_sys::Win32::Foundation::HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: a handle from CreateFileW that nothing else closes.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Lock and dismount every volume on the drive, so Windows lets the whole disk be written.
pub fn prepare(drive: &Drive) -> Result<Locked> {
    let volumes = {
        let g = last(drive)?;
        g.as_ref().unwrap()[&drive.id.0].volumes.clone()
    };
    let mut handles = Vec::new();
    for v in volumes {
        // `\\?\Volume{…}\` opens the volume itself without the trailing slash.
        let path = v.trim_end_matches('\\');
        handles.push(lock_volume(path).with_context(|| {
            format!("could not take {path} away from Windows; close anything using the drive and try again")
        })?);
    }
    Ok(Locked { _handles: handles })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn lock_volume(path: &str) -> Result<Handle> {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME};
    let name = wide(path);
    // SAFETY: a NUL-terminated wide string; the handle is owned by the returned Handle.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error().into());
    }
    let h = Handle(h);
    // Something may hold the volume briefly (Explorer, an antivirus scan): try a few times.
    let mut locked = false;
    for _ in 0..20 {
        if ioctl(&h, FSCTL_LOCK_VOLUME).is_ok() {
            locked = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if !locked {
        bail!("the volume is in use");
    }
    ioctl(&h, FSCTL_DISMOUNT_VOLUME)?;
    Ok(h)
}

fn ioctl(h: &Handle, code: u32) -> Result<()> {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut returned = 0u32;
    // SAFETY: an open handle; the control codes used here take no buffers.
    let ok = unsafe {
        DeviceIoControl(
            h.0,
            code,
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

/// The disk's size in bytes (raw disks have no file length to seek to).
pub fn disk_len(f: &File) -> Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{GET_LENGTH_INFORMATION, IOCTL_DISK_GET_LENGTH_INFO};
    let mut info = GET_LENGTH_INFORMATION { Length: 0 };
    let mut returned = 0u32;
    // SAFETY: an open disk handle and an output buffer of the right size.
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            IOCTL_DISK_GET_LENGTH_INFO,
            std::ptr::null(),
            0,
            &mut info as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<GET_LENGTH_INFORMATION>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(anyhow!(
            "reading the drive's size: {}",
            std::io::Error::last_os_error()
        ));
    }
    u64::try_from(info.Length).map_err(|_| anyhow!("the drive reports a negative size"))
}

/// Tell Windows the partition table changed. Best effort.
pub fn reread_partitions(path: &str) {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::IOCTL_DISK_UPDATE_PROPERTIES;
    let name = wide(path);
    // SAFETY: as in lock_volume.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h != INVALID_HANDLE_VALUE {
        let h = Handle(h);
        let _ = ioctl(&h, IOCTL_DISK_UPDATE_PROPERTIES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[
      {"Number":0,"Name":"Samsung SSD 980","Size":1000204886016,"Bus":"NVMe","Boot":true,"System":true,"Sector":512,"Partitions":4,"Letters":["C"],"Volumes":["\\\\?\\Volume{a}\\"],"FileSystems":["NTFS","FAT32"]},
      {"Number":1,"Name":"SanDisk Ultra","Size":61530439680,"Bus":"7","Boot":false,"System":false,"Sector":512,"Partitions":1,"Letters":["E"],"Volumes":["\\\\?\\Volume{b}\\"],"FileSystems":["exFAT"]},
      {"Number":2,"Name":"Card reader","Size":0,"Bus":"USB","Boot":false,"System":false,"Sector":512,"Partitions":0,"Letters":[],"Volumes":[],"FileSystems":[]},
      {"Number":3,"Name":" ","Size":32000000000,"Bus":11,"Boot":false,"System":false,"Sector":4096,"Partitions":0,"Letters":[],"Volumes":[],"FileSystems":[]}
    ]"#;

    #[test]
    fn disks_from_powershell() {
        let disks = parse(SAMPLE).unwrap();
        assert_eq!(disks.len(), 3, "no card reader without a card");
        let drives: Vec<Drive> = disks.iter().map(to_drive).collect();

        assert_eq!(drives[0].id.0, r"\\.\PhysicalDrive0");
        assert!(drives[0].is_system_disk);
        assert_eq!(drives[0].bus, Bus::Nvme);
        assert!(drives[0].warnings.iter().any(|w| w.contains("NTFS")));

        assert!(!drives[1].is_system_disk);
        assert_eq!(drives[1].bus, Bus::Usb);
        assert!(drives[1].removable);
        assert_eq!(drives[1].mountpoints, vec!["E:\\".to_string()]);

        assert_eq!(drives[2].bus, Bus::Sata);
        assert_eq!(drives[2].model, "Unknown drive");
        assert_eq!(disks[2].sector, 4096);
    }

    #[test]
    fn a_single_disk_and_no_disks_parse() {
        assert!(parse("").unwrap().is_empty());
        assert_eq!(parse(r#"[{"Number":5,"Size":1}]"#).unwrap()[0].number, 5);
    }
}
