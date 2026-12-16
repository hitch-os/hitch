//! The Windows boot configuration (BCD) for a Windows To Go drive made on Linux.
//!
//! Windows makes it with `bcdboot`; Linux has no such tool, so this writes the same store:
//! `Windows\System32\config\BCD-Template` from the applied image (the file `bcdboot` itself
//! starts from) with its objects replaced by those `bcdboot W:\Windows /s S: /f UEFI` leaves
//! (read from a real run, `reg export` of the store), merged in with `hivexregedit`.
//!
//! Devices name the partition by its GPT GUID and the disk by the disk GUID, so the builder
//! sets those itself, and the writer swaps them in the BCD when it gives a drive new ones.

use hitch_core::gpt::Guid;

/// The registry path `hivexregedit --merge --prefix` maps onto the store's root key.
pub const PREFIX: &str = "HKEY_LOCAL_MACHINE\\BCD00000000";

// Well-known objects (`bcdedit /enum all` names in brackets).
const BOOTMGR: &str = "{9dea862c-5cdd-4e70-acc1-f32b344d4795}";
const MEMDIAG: &str = "{b2721d73-1db4-4c62-bf78-c548a880142d}";
const GLOBALSETTINGS: &str = "{7ea2e1ac-2e61-4728-aaa3-896d9d0a9f0e}";
const DBGSETTINGS: &str = "{4636856e-540f-4170-a130-a84776f4c654}";
const EMSSETTINGS: &str = "{0ce4991b-e6b3-4b16-b23c-5e0d9250e5d9}";
const BADMEMORY: &str = "{5189b25c-5558-4bf2-bca4-289b11bd29e2}";
const BOOTLOADERSETTINGS: &str = "{6efb52bf-1766-41db-a6b3-0ee5eff72bd7}";
const RESUMELOADERSETTINGS: &str = "{1afa9c49-16ab-4a5c-901b-212802da9460}";
const HYPERVISORSETTINGS: &str = "{7ff607e0-4395-11db-b0de-0800200c9a66}";

/// What the store needs to know about the drive.
#[derive(Debug, Clone)]
pub struct BcdDrive {
    pub disk: Guid,
    pub esp: Guid,
    pub windows: Guid,
    /// The OS loader's and the resume application's object IDs (new for each build).
    pub loader: Guid,
    pub resume: Guid,
    /// Boot menu language, e.g. `en-us` (a folder under `EFI\Microsoft\Boot`).
    pub locale: String,
    /// The OS entry's name in the boot menu.
    pub description: String,
}

enum Value {
    Bin(Vec<u8>),
    Str(String),
    Multi(Vec<String>),
}
use Value::*;

/// An object: its ID, its type, and its elements by name.
type Object<'a> = (&'a str, u32, Vec<(&'static str, Value)>);

/// A BCD "device" element naming a GPT partition by its GUID and its disk's GUID, laid out
/// as `bcdboot` writes it (88 bytes).
pub fn partition_device(partition: &Guid, disk: &Guid) -> Vec<u8> {
    let mut d = vec![0u8; 16];
    d.extend_from_slice(&6u32.to_le_bytes()); // device type: partition
    d.extend_from_slice(&0u32.to_le_bytes());
    d.extend_from_slice(&0x48u32.to_le_bytes()); // length of what follows the first 16 bytes
    d.extend_from_slice(&0u32.to_le_bytes());
    d.extend_from_slice(partition);
    d.extend_from_slice(&[0u8; 8]); // partition style: GPT
    d.extend_from_slice(disk);
    d.extend_from_slice(&[0u8; 16]);
    d
}

/// A GUID as BCD object keys and references spell it: `{xxxxxxxx-...}`, lower case.
pub fn object_id(g: &Guid) -> String {
    format!("{{{}}}", hitch_core::gpt::guid_string(g).to_lowercase())
}

fn qword(n: u64) -> Value {
    Bin(n.to_le_bytes().to_vec())
}

/// The `.reg` text for `hivexregedit --merge`: drop the template's objects, then add
/// `bcdboot`'s.
pub fn reg(d: &BcdDrive) -> String {
    let loader = object_id(&d.loader);
    let resume = object_id(&d.resume);
    let win = partition_device(&d.windows, &d.disk);
    let esp = partition_device(&d.esp, &d.disk);
    let s = |v: &str| Str(v.to_string());
    let m = |v: &[&str]| Multi(v.iter().map(|x| x.to_string()).collect());
    let objects: Vec<Object> = vec![
        (EMSSETTINGS, 0x2010_0000, vec![("16000020", Bin(vec![1]))]),
        (
            RESUMELOADERSETTINGS,
            0x2020_0004,
            vec![("14000006", m(&[GLOBALSETTINGS]))],
        ),
        (DBGSETTINGS, 0x2010_0000, vec![("15000011", qword(4))]),
        (BADMEMORY, 0x2010_0000, vec![]),
        (
            BOOTLOADERSETTINGS,
            0x2020_0003,
            vec![("14000006", m(&[GLOBALSETTINGS, HYPERVISORSETTINGS]))],
        ),
        (
            GLOBALSETTINGS,
            0x2010_0000,
            vec![("14000006", m(&[DBGSETTINGS, EMSSETTINGS, BADMEMORY]))],
        ),
        (
            HYPERVISORSETTINGS,
            0x2020_0003,
            vec![
                ("250000f3", qword(0)),
                ("250000f4", qword(1)),
                ("250000f5", qword(0x1c200)),
            ],
        ),
        (
            BOOTMGR,
            0x1010_0002,
            vec![
                ("11000001", Bin(esp.clone())),
                ("12000002", s("\\EFI\\Microsoft\\Boot\\bootmgfw.efi")),
                ("12000004", s("Windows Boot Manager")),
                ("12000005", s(&d.locale)),
                ("14000006", m(&[GLOBALSETTINGS])),
                ("16000074", Bin(vec![1])),
                ("23000003", s(&loader)),
                ("23000006", s(&resume)),
                ("24000001", m(&[&loader])),
                ("24000010", m(&[MEMDIAG])),
                ("25000004", qword(30)),
            ],
        ),
        (
            MEMDIAG,
            0x1020_0005,
            vec![
                ("11000001", Bin(esp)),
                ("12000002", s("\\EFI\\Microsoft\\Boot\\memtest.efi")),
                ("12000004", s("Windows Memory Diagnostic")),
                ("12000005", s(&d.locale)),
                ("14000006", m(&[GLOBALSETTINGS])),
                ("1600000b", Bin(vec![1])),
            ],
        ),
        (
            &resume,
            0x1020_0004,
            vec![
                ("11000001", Bin(win.clone())),
                ("12000002", s("\\Windows\\system32\\winresume.efi")),
                ("12000004", s("Windows Resume Application")),
                ("12000005", s(&d.locale)),
                ("14000006", m(&[RESUMELOADERSETTINGS])),
                ("16000060", Bin(vec![1])),
                ("17000077", qword(0x1500_0075)),
                ("22000002", s("\\hiberfil.sys")),
            ],
        ),
        (
            &loader,
            0x1020_0003,
            vec![
                ("11000001", Bin(win.clone())),
                ("12000002", s("\\Windows\\system32\\winload.efi")),
                ("12000004", s(&d.description)),
                ("12000005", s(&d.locale)),
                ("14000006", m(&[BOOTLOADERSETTINGS])),
                ("16000060", Bin(vec![1])),
                ("17000077", qword(0x1500_0075)),
                ("21000001", Bin(win)),
                ("22000002", s("\\Windows")),
                ("23000003", s(&resume)),
                ("25000020", qword(1)),
            ],
        ),
    ];

    let mut out = String::from("Windows Registry Editor Version 5.00\r\n\r\n");
    let key = |out: &mut String, path: &str| {
        out.push_str(&format!("[{PREFIX}{path}]\r\n"));
    };
    out.push_str(&format!("[-{PREFIX}\\Objects]\r\n\r\n"));
    key(&mut out, "\\Description");
    out.push_str("\"System\"=dword:00000001\r\n\r\n");
    key(&mut out, "\\Objects");
    out.push_str("\r\n");
    for (id, kind, elements) in &objects {
        key(&mut out, &format!("\\Objects\\{id}"));
        out.push_str("\r\n");
        key(&mut out, &format!("\\Objects\\{id}\\Description"));
        out.push_str(&format!("\"Type\"=dword:{kind:08x}\r\n\r\n"));
        key(&mut out, &format!("\\Objects\\{id}\\Elements"));
        out.push_str("\r\n");
        for (name, value) in elements {
            key(&mut out, &format!("\\Objects\\{id}\\Elements\\{name}"));
            let (tag, bytes) = match value {
                Bin(b) => ("hex", b.clone()),
                // Strings as UTF-16LE with their terminator, as Windows stores them.
                Str(v) => ("hex(1)", utf16_sz(v)),
                Multi(v) => {
                    let parts: Vec<&str> = v.iter().map(String::as_str).collect();
                    ("hex(7)", utf16z(&parts))
                }
            };
            out.push_str(&format!("\"Element\"={tag}:{}\r\n\r\n", hex(&bytes)));
        }
    }
    out
}

/// A string UTF-16LE with its NUL (a REG_SZ).
fn utf16_sz(s: &str) -> Vec<u8> {
    let mut b: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    b.extend_from_slice(&[0, 0]);
    b
}

/// Each string UTF-16LE with a NUL after it, then one more NUL (a REG_MULTI_SZ).
fn utf16z(parts: &[&str]) -> Vec<u8> {
    let mut b = Vec::new();
    for p in parts {
        for u in p.encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b.extend_from_slice(&[0, 0]);
    }
    b.extend_from_slice(&[0, 0]);
    b
}

fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A boot menu name safe for the `.reg` file: printable ASCII, no quotes or backslashes.
pub fn menu_name(edition: &str) -> String {
    let s: String = edition
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .filter(|c| !matches!(c, '"' | '\\'))
        .collect();
    let s = s.trim();
    if s.is_empty() {
        "Windows".into()
    } else {
        s.chars().take(64).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From the probe: `bcdboot` on a GitHub runner, partition e871c140-... on disk 54dbdcb4-....
    #[test]
    fn device_matches_bcdboot() {
        let part = [
            0x40, 0xc1, 0x71, 0xe8, 0x54, 0x8e, 0x04, 0x49, 0x91, 0xf8, 0x2b, 0xe7, 0x9a, 0xb2,
            0x91, 0xa0,
        ];
        let disk = [
            0xb4, 0xdc, 0xdb, 0x54, 0x94, 0x9a, 0x75, 0x4d, 0xbf, 0xf6, 0x9e, 0xff, 0xc5, 0xf7,
            0x17, 0x07,
        ];
        let want = "00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,06,00,00,00,00,\
                    00,00,00,48,00,00,00,00,00,00,00,40,c1,71,e8,54,8e,04,49,91,f8,2b,e7,9a,b2,\
                    91,a0,00,00,00,00,00,00,00,00,b4,dc,db,54,94,9a,75,4d,bf,f6,9e,ff,c5,f7,17,\
                    07,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00,00";
        let want = want.replace(' ', "");
        assert_eq!(hex(&partition_device(&part, &disk)), want);
        assert_eq!(object_id(&part), "{e871c140-8e54-4904-91f8-2be79ab291a0}");
    }

    #[test]
    fn strings_and_lists_are_utf16_with_terminators() {
        assert_eq!(hex(&utf16z(&["{a}"])), "7b,00,61,00,7d,00,00,00,00,00");
        assert_eq!(hex(&utf16z(&["a", "b"])), "61,00,00,00,62,00,00,00,00,00");
        assert_eq!(hex(&utf16_sz("a")), "61,00,00,00");
        assert_eq!(menu_name("Windows 11 \"Pro\"\\"), "Windows 11 Pro");
        assert_eq!(menu_name("  "), "Windows");
    }

    #[test]
    fn the_store_boots_the_loader_on_this_drive() {
        let d = BcdDrive {
            disk: [1; 16],
            esp: [2; 16],
            windows: [3; 16],
            loader: [4; 16],
            resume: [5; 16],
            locale: "en-us".into(),
            description: "Windows 11 Pro".into(),
        };
        let r = reg(&d);
        assert!(r.starts_with("Windows Registry Editor Version 5.00\r\n"));
        assert!(r.contains("[-HKEY_LOCAL_MACHINE\\BCD00000000\\Objects]"));
        let loader = object_id(&[4; 16]);
        assert!(r.contains(&format!(
            "\\Objects\\{loader}\\Description]\r\n\"Type\"=dword:10200003"
        )));
        assert!(r.contains(&format!(
            "\\Objects\\{BOOTMGR}\\Description]\r\n\"Type\"=dword:10100002"
        )));
        // The boot manager's default (23000003) is the loader.
        let default = format!(
            "{BOOTMGR}\\Elements\\23000003]\r\n\"Element\"=hex(1):{}",
            hex(&utf16_sz(&loader))
        );
        assert!(r.contains(&default));
        // Every device names this drive's partitions.
        assert_eq!(
            r.matches(&hex(&partition_device(&[3; 16], &[1; 16])))
                .count(),
            3
        );
        assert_eq!(
            r.matches(&hex(&partition_device(&[2; 16], &[1; 16])))
                .count(),
            2
        );
    }
}
