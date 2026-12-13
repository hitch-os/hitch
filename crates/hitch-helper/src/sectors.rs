//! [`SectorIo`]: byte-granular reads, writes and seeks over a whole disk, done in whole,
//! aligned blocks. Windows only lets a raw disk (`\\.\PhysicalDriveN`) be read and written
//! in whole sectors at sector-aligned offsets, and cannot seek from its end; the GPT and FAT
//! code wants neither restriction. Used on every platform, so it is tested everywhere.

use std::io::{self, Read, Seek, SeekFrom, Write};

/// Block size for every transfer: a multiple of every sector size in use.
const BLOCK: u64 = 4096;

pub struct SectorIo<D> {
    disk: D,
    len: u64,
    pos: u64,
}

impl<D: Read + Write + Seek> SectorIo<D> {
    /// `len` is the disk's size in bytes, a multiple of its sector size.
    pub fn new(disk: D, len: u64) -> Self {
        SectorIo { disk, len, pos: 0 }
    }

    pub fn into_inner(self) -> D {
        self.disk
    }

    /// The block holding `pos`: where it starts and how long it is (shorter at the end).
    fn block_at(&self, pos: u64) -> (u64, usize) {
        let start = pos / BLOCK * BLOCK;
        (start, (self.len - start).min(BLOCK) as usize)
    }

    fn read_block(&mut self, start: u64, buf: &mut [u8]) -> io::Result<()> {
        self.disk.seek(SeekFrom::Start(start))?;
        self.disk.read_exact(buf)
    }
}

impl<D: Read + Write + Seek> Read for SectorIo<D> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let (start, n) = self.block_at(self.pos);
        let mut block = vec![0u8; n];
        self.read_block(start, &mut block)?;
        let from = (self.pos - start) as usize;
        let take = (n - from).min(out.len());
        out[..take].copy_from_slice(&block[from..from + take]);
        self.pos += take as u64;
        Ok(take)
    }
}

impl<D: Read + Write + Seek> Write for SectorIo<D> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.len {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write past the end of the drive",
            ));
        }
        let (start, n) = self.block_at(self.pos);
        let from = (self.pos - start) as usize;
        let take = (n - from).min(data.len());
        let mut block = vec![0u8; n];
        if take < n {
            // Part of a block: keep the rest of it as it is.
            self.read_block(start, &mut block)?;
        }
        block[from..from + take].copy_from_slice(&data[..take]);
        self.disk.seek(SeekFrom::Start(start))?;
        self.disk.write_all(&block)?;
        self.pos += take as u64;
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.disk.flush()
    }
}

impl<D: Read + Write + Seek> Seek for SectorIo<D> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = new
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A disk that, like Windows' raw disks, refuses anything not in whole 512-byte sectors.
    struct Strict(Cursor<Vec<u8>>);

    fn aligned(pos: u64, len: usize) -> io::Result<()> {
        if !pos.is_multiple_of(512) || !len.is_multiple_of(512) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unaligned"));
        }
        Ok(())
    }

    impl Read for Strict {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            aligned(self.0.position(), b.len())?;
            self.0.read(b)
        }
    }
    impl Write for Strict {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            aligned(self.0.position(), b.len())?;
            self.0.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Seek for Strict {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            if let SeekFrom::End(_) = to {
                return Err(io::Error::other("raw disks cannot seek from the end"));
            }
            self.0.seek(to)
        }
    }

    fn disk(len: usize) -> SectorIo<Strict> {
        let data = (0..len).map(|i| (i % 251) as u8).collect();
        SectorIo::new(Strict(Cursor::new(data)), len as u64)
    }

    #[test]
    fn unaligned_reads_and_writes_land_where_asked() {
        let len = 3 * 4096 + 1024; // the last block is short
        let mut d = disk(len);
        let mut expect: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();

        d.seek(SeekFrom::Start(4000)).unwrap();
        d.write_all(&[7u8; 300]).unwrap(); // spans two blocks
        expect[4000..4300].fill(7);
        d.seek(SeekFrom::End(-10)).unwrap();
        d.write_all(&[9u8; 10]).unwrap(); // in the short last block
        expect[len - 10..].fill(9);

        let mut back = Vec::new();
        d.seek(SeekFrom::Start(0)).unwrap();
        d.read_to_end(&mut back).unwrap();
        assert_eq!(back, expect);
        assert_eq!(d.seek(SeekFrom::End(0)).unwrap(), len as u64);
        assert!(d.write(&[1]).is_err(), "nothing past the end");
    }

    #[test]
    fn the_after_write_steps_run_on_a_strict_disk() {
        // A real image layout (GPT + FAT ESP) on a disk that only takes whole sectors.
        let img = crate::personalize::tests::image_bytes();
        let len = img.len() as u64;
        let mut d = SectorIo::new(Strict(Cursor::new(img)), len);
        let conf = hitch_core::firstboot::FirstbootConf::parse("hostname=lab-1\n").unwrap();
        crate::personalize::personalize(&mut d, Some(&conf)).unwrap();
    }
}
