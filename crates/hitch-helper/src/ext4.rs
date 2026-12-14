//! A new filesystem UUID for a drive's ext4 root, so that drives written from one image
//! don't share it (GRUB finds its root by that UUID: with two drives in one PC it could start
//! the other drive's system).
//!
//! Only the superblocks change: every copy gets the new `s_uuid` and its own checksum. That
//! is all there is to it when the filesystem has `metadata_csum_seed` (the builder makes it
//! so): the other metadata checksums are seeded from `s_checksum_seed`, not from the UUID.
//! Filesystems whose checksums depend on the UUID are left as they are.

use anyhow::{Result, bail};
use std::io::{Read, Seek, SeekFrom, Write};

const SB_OFFSET: u64 = 1024;
const SB_LEN: usize = 1024;
const MAGIC: u16 = 0xEF53;

const COMPAT_SPARSE_SUPER2: u32 = 0x200;
const INCOMPAT_64BIT: u32 = 0x80;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
const RO_COMPAT_GDT_CSUM: u32 = 0x10;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

const UUID_AT: usize = 0x68;
const CHECKSUM_AT: usize = 0x3FC;

pub type Uuid = [u8; 16];

/// What [`set_uuid`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The superblocks now carry the new UUID.
    Changed { old: Uuid, copies: usize },
    /// Left alone, and why.
    Kept(&'static str),
}

/// Give the ext4 filesystem at `start` (a partition `len` bytes long) the UUID `new`.
pub fn set_uuid<D: Read + Write + Seek>(
    disk: &mut D,
    start: u64,
    len: u64,
    new: Uuid,
) -> Result<Outcome> {
    let primary = read_sb(disk, start + SB_OFFSET)?;
    if u16le(&primary, 0x38) != MAGIC {
        return Ok(Outcome::Kept("not an ext4 filesystem"));
    }
    let compat = u32le(&primary, 0x5C);
    let incompat = u32le(&primary, 0x60);
    let ro = u32le(&primary, 0x64);
    let metadata_csum = ro & RO_COMPAT_METADATA_CSUM != 0;
    if metadata_csum && incompat & INCOMPAT_CSUM_SEED == 0 {
        return Ok(Outcome::Kept(
            "its checksums depend on the UUID (no metadata_csum_seed)",
        ));
    }
    if !metadata_csum && ro & RO_COMPAT_GDT_CSUM != 0 {
        return Ok(Outcome::Kept("its group checksums depend on the UUID"));
    }
    if metadata_csum && u32le(&primary, CHECKSUM_AT) != sb_checksum(&primary) {
        bail!("the root filesystem's superblock checksum is wrong; the drive may be faulty");
    }
    let old: Uuid = primary[UUID_AT..UUID_AT + 16].try_into().unwrap();

    let block = 1024u64 << u32le(&primary, 0x18).min(6);
    let per_group = u64::from(u32le(&primary, 0x20));
    let first_data = u64::from(u32le(&primary, 0x14));
    let mut blocks = u64::from(u32le(&primary, 0x04));
    if incompat & INCOMPAT_64BIT != 0 {
        blocks |= u64::from(u32le(&primary, 0x150)) << 32;
    }
    if per_group == 0 || blocks <= first_data {
        bail!("the root filesystem's superblock makes no sense");
    }
    let groups = (blocks - first_data).div_ceil(per_group);
    let backups: Vec<u64> = if compat & COMPAT_SPARSE_SUPER2 != 0 {
        [u32le(&primary, 0x24C), u32le(&primary, 0x250)]
            .into_iter()
            .map(u64::from)
            .filter(|&g| g != 0 && g < groups)
            .collect()
    } else if ro & RO_COMPAT_SPARSE_SUPER != 0 {
        (1..groups).filter(|&g| has_sparse_backup(g)).collect()
    } else {
        (1..groups).collect()
    };

    let mut copies = vec![(start + SB_OFFSET, primary)];
    for g in backups {
        let at = start + (g * per_group + first_data) * block;
        if at + SB_LEN as u64 > start + len {
            continue;
        }
        let sb = read_sb(disk, at)?;
        // Only real copies of this filesystem's superblock.
        if u16le(&sb, 0x38) == MAGIC
            && sb[UUID_AT..UUID_AT + 16] == old
            && u64::from(u16le(&sb, 0x5A)) == g & 0xFFFF
        {
            copies.push((at, sb));
        }
    }
    for (at, sb) in &mut copies {
        sb[UUID_AT..UUID_AT + 16].copy_from_slice(&new);
        if metadata_csum {
            let c = sb_checksum(sb);
            sb[CHECKSUM_AT..CHECKSUM_AT + 4].copy_from_slice(&c.to_le_bytes());
        }
        disk.seek(SeekFrom::Start(*at))?;
        disk.write_all(sb)?;
    }
    disk.flush()?;
    Ok(Outcome::Changed {
        old,
        copies: copies.len(),
    })
}

/// A random version-4 UUID.
pub fn random_uuid() -> Result<Uuid> {
    let mut u: Uuid = hitch_core::gpt::random_guid()?;
    u[6] = (u[6] & 0x0F) | 0x40;
    u[8] = (u[8] & 0x3F) | 0x80;
    Ok(u)
}

/// As `blkid` and GRUB write it: lowercase, in byte order.
pub fn uuid_string(u: &Uuid) -> String {
    let h: String = u.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// With sparse_super, groups 0, 1 and the powers of 3, 5 and 7 hold a superblock copy.
fn has_sparse_backup(g: u64) -> bool {
    if g <= 1 {
        return true;
    }
    [3u64, 5, 7].iter().any(|&b| {
        let mut n = b;
        while n < g {
            n *= b;
        }
        n == g
    })
}

fn read_sb<D: Read + Seek>(disk: &mut D, at: u64) -> Result<[u8; SB_LEN]> {
    let mut sb = [0u8; SB_LEN];
    disk.seek(SeekFrom::Start(at))?;
    disk.read_exact(&mut sb)?;
    Ok(sb)
}

/// The superblock's own checksum, as ext4 computes it: crc32c from ~0 over everything
/// before the checksum field, without the final inversion.
fn sb_checksum(sb: &[u8]) -> u32 {
    crc32c_raw(!0, &sb[..CHECKSUM_AT])
}

fn crc32c_raw(mut crc: u32, data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0x82F6_3B78
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    });
    for &b in data {
        crc = t[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn u16le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    const BLOCK: u64 = 1024;
    const PER_GROUP: u32 = 64;
    const GROUPS: u64 = 30;

    fn put16(b: &mut [u8], at: usize, v: u16) {
        b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// A small filesystem's superblocks (1 KiB blocks, 30 groups of 64), starting at `start`
    /// in a disk of zeros: the primary and the sparse_super copies.
    pub fn fs(start: u64, incompat: u32, ro: u32) -> Cursor<Vec<u8>> {
        let blocks = 1 + GROUPS * u64::from(PER_GROUP);
        let mut d = vec![0u8; (start + blocks * BLOCK) as usize];
        for g in 0..GROUPS {
            if !has_sparse_backup(g) {
                continue;
            }
            let mut sb = [0u8; SB_LEN];
            put32(&mut sb, 0x04, blocks as u32);
            put32(&mut sb, 0x14, 1);
            put32(&mut sb, 0x18, 0);
            put32(&mut sb, 0x20, PER_GROUP);
            put16(&mut sb, 0x38, MAGIC);
            put16(&mut sb, 0x5A, g as u16);
            put32(&mut sb, 0x60, incompat);
            put32(&mut sb, 0x64, ro);
            sb[UUID_AT..UUID_AT + 16].copy_from_slice(&[0xAA; 16]);
            let c = sb_checksum(&sb);
            put32(&mut sb, CHECKSUM_AT, c);
            let at = if g == 0 {
                start + SB_OFFSET
            } else {
                start + (g * u64::from(PER_GROUP) + 1) * BLOCK
            };
            d[at as usize..at as usize + SB_LEN].copy_from_slice(&sb);
        }
        Cursor::new(d)
    }

    const SEEDED: (u32, u32) = (
        INCOMPAT_CSUM_SEED,
        RO_COMPAT_METADATA_CSUM | RO_COMPAT_SPARSE_SUPER,
    );

    #[test]
    fn crc32c_is_castagnoli() {
        // The standard check value (with the final inversion that ext4 leaves out).
        assert_eq!(!crc32c_raw(!0, b"123456789"), 0xE306_9283);
    }

    #[test]
    fn every_superblock_copy_gets_the_uuid_and_a_valid_checksum() {
        let start = 4096;
        let mut d = fs(start, SEEDED.0, SEEDED.1);
        let len = d.get_ref().len() as u64 - start;
        let new = [0x11; 16];
        let out = set_uuid(&mut d, start, len, new).unwrap();
        // Groups 0, 1, 3, 5, 7, 9, 25, 27.
        assert_eq!(
            out,
            Outcome::Changed {
                old: [0xAA; 16],
                copies: 8
            }
        );
        let bytes = d.get_ref();
        let mut seen = 0;
        for at in (0..bytes.len() - SB_LEN).step_by(BLOCK as usize) {
            let sb = &bytes[at..at + SB_LEN];
            if u16le(sb, 0x38) == MAGIC {
                assert_eq!(sb[UUID_AT..UUID_AT + 16], new);
                assert_eq!(u32le(sb, CHECKSUM_AT), sb_checksum(sb));
                seen += 1;
            }
        }
        assert_eq!(seen, 8);
    }

    #[test]
    fn checksums_tied_to_the_uuid_are_left_alone() {
        for (incompat, ro) in [
            (0, RO_COMPAT_METADATA_CSUM | RO_COMPAT_SPARSE_SUPER),
            (0, RO_COMPAT_GDT_CSUM | RO_COMPAT_SPARSE_SUPER),
        ] {
            let mut d = fs(0, incompat, ro);
            let before = d.get_ref().clone();
            let len = before.len() as u64;
            assert!(matches!(
                set_uuid(&mut d, 0, len, [1; 16]).unwrap(),
                Outcome::Kept(_)
            ));
            assert_eq!(*d.get_ref(), before);
        }
    }

    #[test]
    fn a_damaged_superblock_is_not_touched() {
        let mut d = fs(0, SEEDED.0, SEEDED.1);
        d.get_mut()[1024 + 0x100] ^= 1;
        let before = d.get_ref().clone();
        let len = before.len() as u64;
        assert!(set_uuid(&mut d, 0, len, [1; 16]).is_err());
        assert_eq!(*d.get_ref(), before);
    }

    #[test]
    fn not_ext4_is_left_alone() {
        let mut d = Cursor::new(vec![0u8; 8192]);
        assert_eq!(
            set_uuid(&mut d, 0, 8192, [1; 16]).unwrap(),
            Outcome::Kept("not an ext4 filesystem")
        );
    }

    #[test]
    fn uuids_are_random_v4_and_print_like_blkid() {
        let u = random_uuid().unwrap();
        assert_eq!(u[6] >> 4, 4);
        assert_eq!(u[8] >> 6, 2);
        let mut b = [0u8; 16];
        for (i, x) in b.iter_mut().enumerate() {
            *x = i as u8;
        }
        assert_eq!(uuid_string(&b), "00010203-0405-0607-0809-0a0b0c0d0e0f");
    }

    /// Against real images: `HITCH_EXT4_SAMPLES=a.img;b.img cargo test -p hitch-helper --
    /// --ignored` (e.g. e2fsprogs' `tests/f_dir_bad_csum/image.gz`, unpacked). Their stored
    /// superblock checksum must match ours.
    #[test]
    #[ignore]
    fn checksums_match_real_filesystems() {
        let list = std::env::var("HITCH_EXT4_SAMPLES").expect("HITCH_EXT4_SAMPLES");
        for path in list.split(';') {
            let data = std::fs::read(path).unwrap();
            let sb = &data[1024..2048];
            assert_eq!(u16le(sb, 0x38), MAGIC, "{path}");
            assert_eq!(u32le(sb, CHECKSUM_AT), sb_checksum(sb), "{path}");
        }
    }

    #[test]
    fn sparse_groups() {
        let g: Vec<u64> = (0..50).filter(|&g| has_sparse_backup(g)).collect();
        assert_eq!(g, [0, 1, 3, 5, 7, 9, 25, 27, 49]);
    }
}
