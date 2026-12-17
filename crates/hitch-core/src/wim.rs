//! Pure-Rust reader for Windows `install.wim` / `install.esd` edition metadata.
//!
//! Every `.wim` and `.esd` file starts with a 208-byte `MSWIM` header whose `rhXmlData`
//! resource points to an uncompressed UTF-16LE XML manifest listing every `<IMAGE INDEX="N">`
//! and its `<DISPLAYNAME>` / `<NAME>`. Reading it directly needs neither `dism` nor admin
//! privileges.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WimEdition {
    pub index: u32,
    pub name: String,
}

/// Read the edition list directly from a `.wim` or `.esd` file's uncompressed XML manifest.
pub fn read_wim_editions(path: &Path) -> std::io::Result<Vec<WimEdition>> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 96];
    f.read_exact(&mut hdr)?;
    if &hdr[0..8] != b"MSWIM\0\0\0" {
        return Ok(Vec::new());
    }
    // `rhXmlData` is a 24-byte `RESHDR_DISK_SHORT` at offset 72..96:
    // bytes 0..7 = 56-bit little-endian size (byte 7 = flags), bytes 8..16 = u64 offset.
    let mut size_bytes = [0u8; 8];
    size_bytes[..7].copy_from_slice(&hdr[72..79]);
    let xml_size = u64::from_le_bytes(size_bytes);
    let xml_offset = u64::from_le_bytes(hdr[80..88].try_into().unwrap());
    if xml_size == 0 || xml_size > 16 * 1024 * 1024 {
        return Ok(Vec::new());
    }
    f.seek(SeekFrom::Start(xml_offset))?;
    let mut raw = vec![0u8; xml_size as usize];
    f.read_exact(&mut raw)?;
    let xml = decode_utf16le(&raw);
    Ok(parse_wim_xml(&xml))
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for &chunk in bytes.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(chunk);
        if units.is_empty() && u == 0xFEFF {
            continue;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

/// Parse `<IMAGE INDEX="N">...<DISPLAYNAME>...</DISPLAYNAME></IMAGE>` (or `<NAME>`) entries.
pub fn parse_wim_xml(xml: &str) -> Vec<WimEdition> {
    let mut editions = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<IMAGE ") {
        rest = &rest[start + 7..];
        let Some(tag_end) = rest.find('>') else {
            break;
        };
        let attrs = &rest[..tag_end];
        let body_start = &rest[tag_end + 1..];
        let Some(img_end) = body_start.find("</IMAGE>") else {
            break;
        };
        let body = &body_start[..img_end];
        rest = &body_start[img_end + 8..];

        let Some(index) = extract_attr(attrs, "INDEX").and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let name = extract_tag(body, "DISPLAYNAME")
            .or_else(|| extract_tag(body, "NAME"))
            .map(xml_unescape)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Windows (edition {index})"));
        editions.push(WimEdition { index, name });
    }
    editions
}

fn extract_attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=\"");
    let pos = attrs.find(&pat)?;
    let val = &attrs[pos + pat.len()..];
    let end = val.find('"')?;
    Some(&val[..end])
}

fn extract_tag<'a>(body: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = body.find(&open)? + open.len();
    let e = body[s..].find(&close)?;
    Some(body[s..s + e].trim())
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Pick the default edition index: first "Pro" (excluding Pro N / Workstations), else first.
pub fn default_edition(editions: &[WimEdition]) -> Option<u32> {
    editions
        .iter()
        .find(|e| {
            e.name.contains("Pro") && !e.name.contains("Pro N") && !e.name.contains("Workstations")
        })
        .or_else(|| editions.first())
        .map(|e| e.index)
}

/// Whether `iso` looks like a Windows install disc, from its ISO 9660 volume label (no
/// mounting; reads a few KB). Microsoft's discs are labelled like `CCCOMA_X64FRE_EN-US_DV9`
/// (media creation tool, retail) or `ESD-ISO` (built from ESD files).
pub fn looks_like_windows_iso(iso: &Path) -> bool {
    File::open(iso).is_ok_and(|mut f| volume_label(&mut f).is_some_and(|l| is_windows_label(&l)))
}

/// The primary volume descriptor's volume identifier (sector 16 onwards).
fn volume_label(r: &mut (impl Read + Seek)) -> Option<String> {
    let mut sector = [0u8; 2048];
    for n in 16..32u64 {
        r.seek(SeekFrom::Start(n * 2048)).ok()?;
        r.read_exact(&mut sector).ok()?;
        if &sector[1..6] != b"CD001" {
            return None;
        }
        match sector[0] {
            1 => {
                let id = String::from_utf8_lossy(&sector[40..72]);
                return Some(id.trim_end_matches([' ', '\0']).to_string());
            }
            255 => return None,
            _ => {}
        }
    }
    None
}

fn is_windows_label(label: &str) -> bool {
    let l = label.to_ascii_uppercase();
    ["_X64FRE", "_X86FRE", "_A64FRE", "_ARM64FRE"]
        .iter()
        .any(|m| l.contains(m))
        || l.starts_with("ESD-ISO")
        || l.starts_with("CCCOMA_")
}

/// Mount a Windows ISO read-only (no admin needed on Windows) and read its WIM/ESD editions.
/// Returns an empty list if the ISO isn't a Windows ISO or can't be mounted without elevation.
pub fn list_iso_editions(iso: &Path) -> Vec<WimEdition> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let escaped = iso.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "$img = Mount-DiskImage -ImagePath '{escaped}' -PassThru; \
             try {{ \
               $dl = ($img | Get-Volume | Select-Object -First 1 -ExpandProperty DriveLetter); \
               if ($dl) {{ Write-Output $dl }} \
             }} catch {{}}"
        );
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let letter = out.ok().filter(|o| o.status.success()).and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .find(|l| l.len() == 1 && l.chars().all(|c| c.is_ascii_alphabetic()))
                .map(|l| l.to_ascii_uppercase())
        });
        let editions = if let Some(dl) = letter {
            let candidates = [
                format!("{dl}:\\sources\\install.wim"),
                format!("{dl}:\\sources\\install.esd"),
            ];
            candidates
                .iter()
                .find_map(|p| {
                    read_wim_editions(Path::new(p))
                        .ok()
                        .filter(|v| !v.is_empty())
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let dismount =
            format!("Dismount-DiskImage -ImagePath '{escaped}' -ErrorAction SilentlyContinue");
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-Command", &dismount])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        editions
    }
    #[cfg(target_os = "linux")]
    {
        linux::editions(iso)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = iso;
        Vec::new()
    }
}

/// On Linux: attach the ISO read-only through udisks (no root: allowed for the desktop's
/// user), read the WIM from where it is mounted, then detach it again.
#[cfg(target_os = "linux")]
mod linux {
    use super::{WimEdition, read_wim_editions};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn editions(iso: &Path) -> Vec<WimEdition> {
        let Some(dev) = loop_setup(iso) else {
            return Vec::new();
        };
        // A desktop may mount it on its own as soon as it appears.
        let mut ours = false;
        let mut at = None;
        for _ in 0..20 {
            at = mountpoint(&dev);
            if at.is_some() {
                break;
            }
            if !ours {
                ours =
                    udisks(&["mount", "--no-user-interaction", "-o", "ro", "-b", &dev]).is_some();
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        let editions = at
            .and_then(|m| {
                ["sources/install.wim", "sources/install.esd"]
                    .iter()
                    .find_map(|p| read_wim_editions(&m.join(p)).ok().filter(|v| !v.is_empty()))
            })
            .unwrap_or_default();
        let _ = udisks(&["unmount", "--no-user-interaction", "-b", &dev]);
        let _ = udisks(&["loop-delete", "--no-user-interaction", "-b", &dev]);
        editions
    }

    fn udisks(args: &[&str]) -> Option<String> {
        let out = Command::new("udisksctl").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn loop_setup(iso: &Path) -> Option<String> {
        let iso = iso.to_str()?;
        let out = udisks(&["loop-setup", "--no-user-interaction", "-r", "-f", iso])?;
        parse_loop_device(&out)
    }

    /// `Mapped file /x.iso as /dev/loop7.` -> `/dev/loop7`
    pub fn parse_loop_device(out: &str) -> Option<String> {
        let dev = out.rsplit(" as ").next()?.trim().trim_end_matches('.');
        (dev.starts_with("/dev/loop") && !dev.contains(char::is_whitespace))
            .then(|| dev.to_string())
    }

    fn mountpoint(dev: &str) -> Option<PathBuf> {
        let out = Command::new("lsblk")
            .args(["-n", "-o", "MOUNTPOINT", dev])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with('/'))
            .map(PathBuf::from)
    }

    #[cfg(test)]
    #[test]
    fn reads_the_loop_device_udisks_names() {
        assert_eq!(
            parse_loop_device("Mapped file /home/a/Win11.iso as /dev/loop7.\n").as_deref(),
            Some("/dev/loop7")
        );
        assert_eq!(
            parse_loop_device("Mapped file /media/as the iso as x.iso as /dev/loop12.").as_deref(),
            Some("/dev/loop12")
        );
        assert_eq!(parse_loop_device("Error setting up loop device"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso_with_label(label: &str) -> std::io::Cursor<Vec<u8>> {
        let mut img = vec![0u8; 18 * 2048];
        let pvd = &mut img[16 * 2048..17 * 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[40..72].fill(b' ');
        pvd[40..40 + label.len()].copy_from_slice(label.as_bytes());
        let term = &mut img[17 * 2048..18 * 2048];
        term[0] = 255;
        term[1..6].copy_from_slice(b"CD001");
        std::io::Cursor::new(img)
    }

    #[test]
    fn tells_windows_discs_by_their_label() {
        for (label, windows) in [
            ("CCCOMA_X64FRE_EN-US_DV9", true),
            ("CPBA_A64FRE_DE-DE_DV9", true),
            ("ESD-ISO", true),
            ("Ubuntu 24.04 LTS amd64", false),
            ("Fedora-WS-Live-42", false),
            ("WINDOWS_TOOLS", false),
        ] {
            let got = volume_label(&mut iso_with_label(label));
            assert_eq!(got.as_deref(), Some(label));
            assert_eq!(is_windows_label(label), windows, "{label}");
        }
        // Not an ISO 9660 image at all.
        let mut junk = std::io::Cursor::new(vec![0u8; 40 * 2048]);
        assert_eq!(volume_label(&mut junk), None);
    }

    #[test]
    fn reads_editions_from_synthetic_wim_header() {
        let xml = "<WIM><IMAGE INDEX=\"1\"><NAME>Windows 11 Home</NAME><DISPLAYNAME>Windows 11 Home</DISPLAYNAME></IMAGE>\
                   <IMAGE INDEX=\"6\"><NAME>Windows 11 Pro</NAME><DISPLAYNAME>Windows 11 Pro</DISPLAYNAME></IMAGE></WIM>";
        let mut utf16 = vec![0xFFu8, 0xFE]; // UTF-16LE BOM
        for u in xml.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let mut wim = vec![0u8; 208];
        wim[0..8].copy_from_slice(b"MSWIM\0\0\0");
        let size = (utf16.len() as u64).to_le_bytes();
        wim[72..79].copy_from_slice(&size[..7]);
        let offset = (208u64).to_le_bytes();
        wim[80..88].copy_from_slice(&offset);
        wim.extend_from_slice(&utf16);

        let dir = std::env::temp_dir();
        let path = dir.join(format!("hitch-test-{}.wim", std::process::id()));
        std::fs::write(&path, &wim).unwrap();
        let editions = read_wim_editions(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(
            editions,
            vec![
                WimEdition {
                    index: 1,
                    name: "Windows 11 Home".into()
                },
                WimEdition {
                    index: 6,
                    name: "Windows 11 Pro".into()
                },
            ]
        );
        assert_eq!(default_edition(&editions), Some(6));
    }
}
