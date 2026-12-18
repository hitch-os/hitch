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

/// The basic data partition type, EBD0A0A2-B9E5-4433-87C0-68B6B72699C7, as stored. Hitch gives
/// it to the EFI partitions of systems that share a drive: the firmware then starts only the
/// drive's menu, and each system's own loader is started from there.
pub const BASIC_DATA_TYPE: Guid = [
    0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7,
];

/// A partition table being added to: the primary header and the entry array. Existing entries
/// keep their place and contents; [`Table::add`] only fills empty slots in free space, and
/// [`Table::shrink`] only moves one partition's end earlier (after its file system was shrunk).
#[derive(Debug, Clone)]
pub struct Table {
    header: Vec<u8>,
    entries: Vec<u8>,
    entry_size: usize,
    /// Where the old backup header was, when [`Table::reach_end`] moved it (to be cleared).
    moved_backup: Option<u64>,
    /// No table was on the drive: a protective MBR is written too.
    new: bool,
}

impl Table {
    /// Read the drive's table (both copies must agree on the layout of the entry array).
    pub fn read<D: Read + Seek>(d: &mut D) -> Result<Table, GptError> {
        let h = read_header(d, 1)?;
        let entries = read_entries(d, &h)?;
        Ok(Table {
            entry_size: h.entry_size as usize,
            header: h.raw,
            entries,
            moved_backup: None,
            new: false,
        })
    }

    /// A new, empty table for a drive of `sectors` (128 entries, as sgdisk makes them).
    pub fn new_empty(sectors: u64, disk_guid: Guid) -> Result<Table, GptError> {
        if sectors < 2048 + 34 {
            return Err(GptError::Unsupported(format!(
                "a drive of {sectors} sectors"
            )));
        }
        let mut h = vec![0u8; MIN_HEADER];
        h[..8].copy_from_slice(SIGNATURE);
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&(MIN_HEADER as u32).to_le_bytes());
        h[24..32].copy_from_slice(&1u64.to_le_bytes());
        h[32..40].copy_from_slice(&(sectors - 1).to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(sectors - 34).to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        Ok(Table {
            header: h,
            entries: vec![0u8; 128 * 128],
            entry_size: 128,
            moved_backup: None,
            new: true,
        })
    }

    fn entry_sectors(&self) -> u64 {
        (self.entries.len() as u64).div_ceil(SECTOR)
    }
    pub fn first_usable(&self) -> u64 {
        le64(&self.header, 40)
    }
    pub fn last_usable(&self) -> u64 {
        le64(&self.header, 48)
    }
    pub fn backup_lba(&self) -> u64 {
        le64(&self.header, 32)
    }
    pub fn disk_guid(&self) -> Guid {
        self.header[56..72].try_into().expect("16 bytes")
    }

    /// The partitions, in slot order.
    pub fn partitions(&self) -> Vec<Partition> {
        let mut out = Vec::new();
        for (i, e) in self.entries.chunks(self.entry_size).enumerate() {
            let type_guid: Guid = e[..16].try_into().expect("16 bytes");
            if type_guid == [0; 16] {
                continue;
            }
            let name: Vec<u16> = e[56..128]
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&c| c != 0)
                .collect();
            out.push(Partition {
                number: i as u32 + 1,
                type_guid,
                unique_guid: e[16..32].try_into().expect("16 bytes"),
                first_lba: le64(e, 32),
                last_lba: le64(e, 40),
                name: String::from_utf16_lossy(&name),
            });
        }
        out
    }

    /// A drive written from a smaller image keeps the image's backup table in the middle of
    /// the drive, and the space after it unusable. Move the backup to the drive's last
    /// sector, so that space can hold partitions. Nothing happens if it is there already.
    pub fn reach_end(&mut self, sectors: u64) -> Result<(), GptError> {
        let last = sectors - 1;
        let old = self.backup_lba();
        if old == last {
            return Ok(());
        }
        if old > last {
            return Err(GptError::Unsupported(format!(
                "the table says the drive has {} sectors, it has {sectors}",
                old + 1
            )));
        }
        let last_usable = last - self.entry_sectors() - 1;
        self.header[32..40].copy_from_slice(&last.to_le_bytes());
        self.header[48..56].copy_from_slice(&last_usable.to_le_bytes());
        self.moved_backup = Some(old);
        Ok(())
    }

    /// Unused stretches between `first_usable` and `last_usable`, as (first, last) sectors,
    /// starting on a multiple of `align` sectors and at least `align` long.
    pub fn free(&self, align: u64) -> Vec<(u64, u64)> {
        let mut parts: Vec<(u64, u64)> = self
            .partitions()
            .iter()
            .map(|p| (p.first_lba, p.last_lba))
            .collect();
        parts.sort();
        let mut out = Vec::new();
        let mut at = self.first_usable();
        let end = self.last_usable();
        for (first, last) in parts.into_iter().chain([(end + 1, end + 1)]) {
            let start = at.div_ceil(align) * align;
            if first > start && first - start >= align {
                out.push((start, first - 1));
            }
            at = at.max(last + 1);
        }
        out
    }

    /// Add a partition in an empty slot. It must lie in the usable area and overlap no other.
    /// Returns its number.
    pub fn add(
        &mut self,
        type_guid: Guid,
        unique_guid: Guid,
        first: u64,
        last: u64,
        name: &str,
    ) -> Result<u32, GptError> {
        if type_guid == [0; 16] || first > last {
            return Err(GptError::Unsupported("an empty partition".into()));
        }
        if first < self.first_usable() || last > self.last_usable() {
            return Err(GptError::Unsupported(format!(
                "sectors {first}..={last} are outside the usable area {}..={}",
                self.first_usable(),
                self.last_usable()
            )));
        }
        if let Some(p) = self
            .partitions()
            .iter()
            .find(|p| first <= p.last_lba && p.first_lba <= last)
        {
            return Err(GptError::Unsupported(format!(
                "sectors {first}..={last} overlap partition {}",
                p.number
            )));
        }
        let name16: Vec<u16> = name.encode_utf16().collect();
        if name16.len() > 36 {
            return Err(GptError::Unsupported(format!(
                "the name {name:?} is too long"
            )));
        }
        let size = self.entry_size;
        let Some(slot) = self.entries.chunks(size).position(|e| e[..16] == [0; 16]) else {
            return Err(GptError::Unsupported("the partition table is full".into()));
        };
        let e = &mut self.entries[slot * size..(slot + 1) * size];
        e.fill(0);
        e[..16].copy_from_slice(&type_guid);
        e[16..32].copy_from_slice(&unique_guid);
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&last.to_le_bytes());
        for (j, c) in name16.iter().enumerate() {
            e[56 + 2 * j..58 + 2 * j].copy_from_slice(&c.to_le_bytes());
        }
        Ok(slot as u32 + 1)
    }

    /// Move partition `number`'s last sector to `new_last` (earlier, never later): the file
    /// system in it must already end before `new_last + 1`.
    pub fn shrink(&mut self, number: u32, new_last: u64) -> Result<(), GptError> {
        let p = self
            .partitions()
            .into_iter()
            .find(|p| p.number == number)
            .ok_or_else(|| GptError::Unsupported(format!("no partition {number}")))?;
        if new_last < p.first_lba || new_last >= p.last_lba {
            return Err(GptError::Unsupported(format!(
                "partition {number} ({}..={}) can't end at {new_last}",
                p.first_lba, p.last_lba
            )));
        }
        let size = self.entry_size;
        let e = &mut self.entries[(number as usize - 1) * size..number as usize * size];
        e[40..48].copy_from_slice(&new_last.to_le_bytes());
        Ok(())
    }

    /// Write both copies (backup first, so an interrupted write leaves the old primary
    /// valid), and for a new table a protective MBR; a moved backup's old header is cleared.
    pub fn write<D: Read + Write + Seek>(&self, d: &mut D) -> Result<(), GptError> {
        let crc = crc32(&self.entries);
        let backup_lba = self.backup_lba();
        let backup_entries = backup_lba - self.entry_sectors();

        let finish = |mut raw: Vec<u8>| {
            raw[88..92].copy_from_slice(&crc.to_le_bytes());
            raw[16..20].fill(0);
            let c = crc32(&raw);
            raw[16..20].copy_from_slice(&c.to_le_bytes());
            raw
        };
        let mut backup = self.header.clone();
        backup[24..32].copy_from_slice(&backup_lba.to_le_bytes());
        backup[32..40].copy_from_slice(&1u64.to_le_bytes());
        backup[72..80].copy_from_slice(&backup_entries.to_le_bytes());
        d.seek(SeekFrom::Start(backup_entries * SECTOR))?;
        d.write_all(&self.entries)?;
        d.seek(SeekFrom::Start(backup_lba * SECTOR))?;
        d.write_all(&finish(backup))?;

        d.seek(SeekFrom::Start(le64(&self.header, 72) * SECTOR))?;
        d.write_all(&self.entries)?;
        d.seek(SeekFrom::Start(SECTOR))?;
        d.write_all(&finish(self.header.clone()))?;

        if let Some(old) = self.moved_backup {
            d.seek(SeekFrom::Start(old * SECTOR))?;
            d.write_all(&[0u8; SECTOR as usize])?;
        }
        if self.new || self.moved_backup.is_some() {
            self.write_protective_mbr(d, backup_lba + 1)?;
        }
        d.flush()?;
        Ok(())
    }

    /// A protective MBR (one partition of type EE over the whole drive). An existing MBR is
    /// only touched if it is a plain protective one (never a hybrid MBR).
    fn write_protective_mbr<D: Read + Write + Seek>(
        &self,
        d: &mut D,
        sectors: u64,
    ) -> Result<(), GptError> {
        let mut entry = [0u8; 16];
        entry[2] = 0x02; // CHS of LBA 1
        entry[4] = 0xee;
        entry[5..8].copy_from_slice(&[0xff, 0xff, 0xff]);
        entry[8..12].copy_from_slice(&1u32.to_le_bytes());
        let size = u32::try_from(sectors - 1).unwrap_or(u32::MAX);
        entry[12..16].copy_from_slice(&size.to_le_bytes());
        let mut mbr = [0u8; SECTOR as usize];
        if self.new {
            mbr[446..462].copy_from_slice(&entry);
            mbr[510] = 0x55;
            mbr[511] = 0xaa;
        } else {
            d.seek(SeekFrom::Start(0))?;
            d.read_exact(&mut mbr)?;
            let plain = mbr[510..512] == [0x55, 0xaa]
                && mbr[446 + 4] == 0xee
                && mbr[462..510].iter().all(|&b| b == 0);
            if !plain {
                return Ok(());
            }
            mbr[446 + 12..446 + 16].copy_from_slice(&entry[12..16]);
        }
        d.seek(SeekFrom::Start(0))?;
        d.write_all(&mbr)?;
        Ok(())
    }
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
    fn table_adds_partitions_in_free_space_only() {
        let mut d = disk(65536); // root fills the rest: no free space yet
        let mut t = Table::read(&mut d).unwrap();
        assert!(t.free(2048).is_empty());
        // Shrink nothing; a bigger drive instead: the image was written to a larger disk.
        let mut big = d.get_ref().clone();
        big.resize(131072 * 512, 0);
        let mut d = std::io::Cursor::new(big);
        t.reach_end(131072).unwrap();
        assert_eq!(t.backup_lba(), 131071);
        assert_eq!(t.last_usable(), 131071 - 33);
        assert_eq!(t.free(2048), vec![(65536, 131071 - 33)]);
        // Overlapping an existing partition or leaving the usable area is refused.
        assert!(t.add(LINUX_ROOT, [9; 16], 60000, 70000, "x").is_err());
        assert!(t.add(LINUX_ROOT, [9; 16], 70000, 131071, "x").is_err());
        let n = t
            .add(BASIC_DATA_TYPE, [7; 16], 65536, 69631, "hitch-esp")
            .unwrap();
        assert_eq!(n, 3);
        assert!(t.add(LINUX_ROOT, [8; 16], 69000, 70000, "x").is_err());
        t.add(LINUX_ROOT, [8; 16], 69632, 100000, "hitch-root")
            .unwrap();
        t.write(&mut d).unwrap();

        // Both copies valid; the old partitions untouched; the old backup header cleared.
        let g = read(&mut d).unwrap();
        assert_eq!(g.partitions.len(), 4);
        assert_eq!(g.partitions[0].unique_guid, [0x22; 16]);
        assert_eq!(g.partitions[1].last_lba, 65536 - 34);
        assert_eq!(g.partitions[2].name, "hitch-esp");
        assert_eq!(g.partitions[3].first_lba, 69632);
        assert_eq!(g.backup_lba, 131071);
        let b = read_header(&mut d, 131071).unwrap();
        assert_eq!(
            read_entries(&mut d, &b).unwrap(),
            Table::read(&mut d).unwrap().entries
        );
        assert!(read_header(&mut d, 65535).is_err());
        let t = Table::read(&mut d).unwrap();
        assert_eq!(t.free(2048), vec![(100352, 131071 - 33)]);
    }

    #[test]
    fn a_partition_shrinks_and_frees_the_space_after_it() {
        let sectors = 1 << 16;
        let mut d = disk(sectors);
        let mut t = Table::new_empty(sectors, [7; 16]).unwrap();
        let n = t
            .add(BASIC_DATA_TYPE, [1; 16], 2048, 40_000, "Win")
            .unwrap();
        t.shrink(n, 20_479).unwrap();
        assert!(t.shrink(n, 30_000).is_err(), "never later");
        assert!(t.shrink(n, 100).is_err(), "never before its start");
        assert!(t.shrink(9, 100).is_err(), "no such partition");
        t.write(&mut d).unwrap();
        let back = Table::read(&mut d).unwrap();
        let p = &back.partitions()[0];
        assert_eq!(
            (p.first_lba, p.last_lba, p.name.as_str()),
            (2048, 20_479, "Win")
        );
        assert_eq!(p.unique_guid, [1; 16]);
        assert_eq!(back.free(2048).first(), Some(&(20_480, back.last_usable())));
    }

    #[test]
    fn a_new_table_has_a_protective_mbr() {
        let mut d = std::io::Cursor::new(vec![0u8; 16384 * 512]);
        let mut t = Table::new_empty(16384, [5; 16]).unwrap();
        assert_eq!(t.free(2048), vec![(2048, 16384 - 34)]);
        t.add(ESP_TYPE, [6; 16], 2048, 4095, "hitch-menu").unwrap();
        t.write(&mut d).unwrap();
        let g = read(&mut d).unwrap();
        assert_eq!(g.disk_guid, [5; 16]);
        assert_eq!(g.esp().unwrap().name, "hitch-menu");
        let mbr = &d.get_ref()[..512];
        assert_eq!(mbr[446 + 4], 0xee);
        assert_eq!(&mbr[510..], &[0x55, 0xaa]);
        assert_eq!(u32::from_le_bytes(mbr[458..462].try_into().unwrap()), 16383);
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
