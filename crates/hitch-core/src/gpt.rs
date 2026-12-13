//! Reading a GPT and giving a freshly written drive its own GUIDs.
//!
//! Every drive in a batch is a byte-for-byte copy of one image, so without this they would
//! share a disk GUID and partition GUIDs. Windows takes a second disk with the same GUID
//! offline, and Linux can mount the wrong drive. Hitch's images never name a GUID (see the
//! builder's `togo` module), so new ones can be written freely after the copy.
//!
//! Only 512-byte logical sectors are handled: that is what Hitch's images use.

use std::io::{Read, Seek, SeekFrom, Write};

pub const SECTOR: u64 = 512;
const SIGNATURE: &[u8; 8] = b"EFI PART";
const MIN_HEADER: usize = 92;

/// The EFI system partition's type GUID, C12A7328-F81F-11D2-BA4B-00A0C93EC93B, as stored.
pub const ESP_TYPE: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];

pub type Guid = [u8; 16];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    /// 1-based, as Linux numbers partitions.
    pub number: u32,
    pub type_guid: Guid,
    pub unique_guid: Guid,
    pub first_lba: u64,
    pub last_lba: u64,
    pub name: String,
}

impl Partition {
    pub fn offset_bytes(&self) -> u64 {
        self.first_lba * SECTOR
    }
    pub fn len_bytes(&self) -> u64 {
        (self.last_lba + 1 - self.first_lba) * SECTOR
    }
    pub fn is_esp(&self) -> bool {
        self.type_guid == ESP_TYPE
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpt {
    pub disk_guid: Guid,
    pub partitions: Vec<Partition>,
    /// Where the backup header is, as the primary header records it.
    pub backup_lba: u64,
}

impl Gpt {
    pub fn esp(&self) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.is_esp())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GptError {
    #[error("no GPT on this disk")]
    NotGpt,
    #[error("the GPT header is damaged (checksum mismatch)")]
    HeaderCrc,
    #[error("the GPT partition table is damaged (checksum mismatch)")]
    EntriesCrc,
    #[error("unsupported GPT layout: {0}")]
    Unsupported(String),
    #[error("could not make random GUIDs: {0}")]
    Random(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// What [`rewrite_guids`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewritten {
    pub disk_guid: Guid,
    pub partitions: usize,
    /// False when the backup header could not be found (it is rebuilt on first boot).
    pub backup_updated: bool,
}

struct Header {
    raw: Vec<u8>,
    backup_lba: u64,
    entries_lba: u64,
    count: u32,
    entry_size: u32,
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

fn read_header<D: Read + Seek>(d: &mut D, lba: u64) -> Result<Header, GptError> {
    let mut sector = vec![0u8; SECTOR as usize];
    d.seek(SeekFrom::Start(lba * SECTOR))?;
    d.read_exact(&mut sector)?;
    if &sector[..8] != SIGNATURE {
        return Err(GptError::NotGpt);
    }
    let size = le32(&sector, 12) as usize;
    if !(MIN_HEADER..=SECTOR as usize).contains(&size) {
        return Err(GptError::Unsupported(format!("header size {size}")));
    }
    let raw = sector[..size].to_vec();
    let mut check = raw.clone();
    check[16..20].fill(0);
    if crc32(&check) != le32(&raw, 16) {
        return Err(GptError::HeaderCrc);
    }
    let entry_size = le32(&raw, 84);
    let count = le32(&raw, 80);
    if entry_size < 128 || !entry_size.is_multiple_of(8) || count == 0 || count > 1024 {
        return Err(GptError::Unsupported(format!(
            "{count} entries of {entry_size} bytes"
        )));
    }
    Ok(Header {
        backup_lba: le64(&raw, 32),
        entries_lba: le64(&raw, 72),
        count,
        entry_size,
        raw,
    })
}

fn read_entries<D: Read + Seek>(d: &mut D, h: &Header) -> Result<Vec<u8>, GptError> {
    let mut buf = vec![0u8; h.count as usize * h.entry_size as usize];
    d.seek(SeekFrom::Start(h.entries_lba * SECTOR))?;
    d.read_exact(&mut buf)?;
    if crc32(&buf) != le32(&h.raw, 88) {
        return Err(GptError::EntriesCrc);
    }
    Ok(buf)
}

/// Read the primary GPT.
pub fn read<D: Read + Seek>(d: &mut D) -> Result<Gpt, GptError> {
    let h = read_header(d, 1)?;
    let entries = read_entries(d, &h)?;
    let mut partitions = Vec::new();
    for (i, e) in entries.chunks(h.entry_size as usize).enumerate() {
        let type_guid: Guid = e[..16].try_into().expect("16 bytes");
        if type_guid == [0; 16] {
            continue;
        }
        let name: Vec<u16> = e[56..128]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        partitions.push(Partition {
            number: i as u32 + 1,
            type_guid,
            unique_guid: e[16..32].try_into().expect("16 bytes"),
            first_lba: le64(e, 32),
            last_lba: le64(e, 40),
            name: String::from_utf16_lossy(&name),
        });
    }
    Ok(Gpt {
        disk_guid: h.raw[56..72].try_into().expect("16 bytes"),
        partitions,
        backup_lba: h.backup_lba,
    })
}

/// A random (version 4) GUID.
pub fn random_guid() -> Result<Guid, GptError> {
    let mut g = [0u8; 16];
    getrandom::fill(&mut g).map_err(|e| GptError::Random(e.to_string()))?;
    g[7] = (g[7] & 0x0f) | 0x40; // version 4 (stored little-endian in the third field)
    g[8] = (g[8] & 0x3f) | 0x80; // RFC 4122 variant
    Ok(g)
}

/// Give the disk and every partition new GUIDs, in the primary and the backup table.
/// `new_guid` is called once per GUID ([`random_guid`] in real use).
pub fn rewrite_guids<D: Read + Write + Seek>(
    d: &mut D,
    new_guid: &mut dyn FnMut() -> Result<Guid, GptError>,
) -> Result<Rewritten, GptError> {
    let primary = read_header(d, 1)?;
    let mut entries = read_entries(d, &primary)?;

    let disk_guid = new_guid()?;
    let mut partitions = 0;
    for e in entries.chunks_mut(primary.entry_size as usize) {
        if e[..16] != [0; 16] {
            e[16..32].copy_from_slice(&new_guid()?);
            partitions += 1;
        }
    }
    let entries_crc = crc32(&entries);

    // Backup first: if the primary write is interrupted, the old primary still matches it.
    let backup_updated = match read_header(d, primary.backup_lba) {
        Ok(b) if b.count == primary.count && b.entry_size == primary.entry_size => {
            write_table(d, b, &entries, disk_guid, entries_crc)?;
            true
        }
        _ => false,
    };
    write_table(d, primary, &entries, disk_guid, entries_crc)?;
    d.flush()?;
    Ok(Rewritten {
        disk_guid,
        partitions,
        backup_updated,
    })
}

fn write_table<D: Write + Seek>(
    d: &mut D,
    h: Header,
    entries: &[u8],
    disk_guid: Guid,
    entries_crc: u32,
) -> Result<(), GptError> {
    let current_lba = le64(&h.raw, 24);
    d.seek(SeekFrom::Start(h.entries_lba * SECTOR))?;
    d.write_all(entries)?;
    let mut raw = h.raw;
    raw[56..72].copy_from_slice(&disk_guid);
    raw[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    raw[16..20].fill(0);
    let crc = crc32(&raw);
    raw[16..20].copy_from_slice(&crc.to_le_bytes());
    d.seek(SeekFrom::Start(current_lba * SECTOR))?;
    d.write_all(&raw)?;
    Ok(())
}

/// CRC-32 (IEEE 802.3), as GPT uses.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// A GUID in its usual text form, e.g. `C12A7328-F81F-11D2-BA4B-00A0C93EC93B`.
pub fn guid_string(g: &Guid) -> String {
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g[3],
        g[2],
        g[1],
        g[0],
        g[5],
        g[4],
        g[7],
        g[6],
        g[8],
        g[9],
        g[10],
        g[11],
        g[12],
        g[13],
        g[14],
        g[15]
    )
}

#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod testdisk {
    //! Builds small GPT disks in memory, the way sgdisk lays them out.
    use super::*;
    use std::io::Cursor;

    pub const LINUX_ROOT: Guid = [
        0xe3, 0xbc, 0x68, 0x4f, 0xcd, 0xe8, 0xb1, 0x4d, 0x96, 0xe7, 0xfb, 0xca, 0xf9, 0x84, 0xb7,
        0x09,
    ];

    fn header(
        current: u64,
        backup: u64,
        entries_lba: u64,
        last_lba: u64,
        entries: &[u8],
    ) -> Vec<u8> {
        let mut h = vec![0u8; MIN_HEADER];
        h[..8].copy_from_slice(SIGNATURE);
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&(MIN_HEADER as u32).to_le_bytes());
        h[24..32].copy_from_slice(&current.to_le_bytes());
        h[32..40].copy_from_slice(&backup.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(last_lba - 33).to_le_bytes());
        h[56..72].copy_from_slice(&[0x11; 16]);
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&crc32(entries).to_le_bytes());
        let crc = crc32(&h);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    }

    /// A disk of `sectors` with an ESP at 2048..=4095 and a root partition after it.
    pub fn disk(sectors: u64) -> Cursor<Vec<u8>> {
        let mut entries = vec![0u8; 128 * 128];
        let parts: [(Guid, u64, u64, &str); 2] = [
            (ESP_TYPE, 2048, 4095, "hitch-esp"),
            (LINUX_ROOT, 4096, sectors - 34, "hitch-root"),
        ];
        for (i, (t, first, last, name)) in parts.iter().enumerate() {
            let e = &mut entries[i * 128..(i + 1) * 128];
            e[..16].copy_from_slice(t);
            e[16..32].copy_from_slice(&[0x22 + i as u8; 16]);
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&last.to_le_bytes());
            for (j, c) in name.encode_utf16().enumerate() {
                e[56 + 2 * j..58 + 2 * j].copy_from_slice(&c.to_le_bytes());
            }
        }
        let last = sectors - 1;
        let mut d = vec![0u8; (sectors * SECTOR) as usize];
        let put = |d: &mut Vec<u8>, lba: u64, b: &[u8]| {
            let at = (lba * SECTOR) as usize;
            d[at..at + b.len()].copy_from_slice(b);
        };
        put(&mut d, 1, &header(1, last, 2, last, &entries));
        put(&mut d, 2, &entries);
        put(&mut d, last - 32, &entries);
        put(&mut d, last, &header(last, 1, last - 32, last, &entries));
        Cursor::new(d)
    }
}

#[cfg(test)]
mod tests {
    use super::testdisk::*;
    use super::*;

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn reads_partitions_and_finds_the_esp() {
        let mut d = disk(8192);
        let g = read(&mut d).unwrap();
        assert_eq!(g.partitions.len(), 2);
        let esp = g.esp().unwrap();
        assert_eq!(esp.number, 1);
        assert_eq!(esp.name, "hitch-esp");
        assert_eq!(esp.offset_bytes(), 2048 * 512);
        assert_eq!(esp.len_bytes(), 2048 * 512);
        assert_eq!(g.partitions[1].name, "hitch-root");
        assert_eq!(g.backup_lba, 8191);
        assert_eq!(
            guid_string(&ESP_TYPE),
            "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
        );
    }

    #[test]
    fn rewrites_every_guid_in_both_tables() {
        let mut d = disk(8192);
        let mut n = 0u8;
        let mut next = || {
            n += 1;
            Ok([n; 16])
        };
        let r = rewrite_guids(&mut d, &mut next).unwrap();
        assert_eq!(r.partitions, 2);
        assert!(r.backup_updated);

        // The primary reads back with valid checksums and the new GUIDs.
        let g = read(&mut d).unwrap();
        assert_eq!(g.disk_guid, [1; 16]);
        assert_eq!(g.partitions[0].unique_guid, [2; 16]);
        assert_eq!(g.partitions[1].unique_guid, [3; 16]);
        // Layout untouched.
        assert_eq!(g.partitions[1].first_lba, 4096);

        // The backup is valid and agrees.
        let b = read_header(&mut d, 8191).unwrap();
        assert_eq!(&b.raw[56..72], &[1; 16]);
        assert_eq!(le64(&b.raw, 24), 8191);
        let be = read_entries(&mut d, &b).unwrap();
        assert_eq!(&be[16..32], &[2; 16]);
    }

    #[test]
    fn missing_backup_is_reported_not_fatal() {
        let mut d = disk(8192);
        let at = (8191 * SECTOR) as usize;
        d.get_mut()[at..at + 8].fill(0);
        let r = rewrite_guids(&mut d, &mut random_guid).unwrap();
        assert!(!r.backup_updated);
        assert_eq!(read(&mut d).unwrap().disk_guid, r.disk_guid);
    }

    #[test]
    fn refuses_damaged_or_missing_tables() {
        let mut d = disk(8192);
        d.get_mut()[512 + 60] ^= 0xff; // inside the header
        assert!(matches!(read(&mut d), Err(GptError::HeaderCrc)));

        let mut d = disk(8192);
        d.get_mut()[1024 + 100] ^= 0xff; // inside the entries
        assert!(matches!(read(&mut d), Err(GptError::EntriesCrc)));

        let mut d = std::io::Cursor::new(vec![0u8; 8192 * 512]);
        assert!(matches!(read(&mut d), Err(GptError::NotGpt)));
    }

    #[test]
    fn random_guids_are_version_4_and_differ() {
        let a = random_guid().unwrap();
        let b = random_guid().unwrap();
        assert_ne!(a, b);
        assert_eq!(a[7] >> 4, 4);
        assert_eq!(a[8] >> 6, 0b10);
    }
}
