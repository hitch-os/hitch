//! After a drive is written and verified: give it its own GPT GUIDs and put its
//! `hitch/firstboot.conf` on the EFI partition. Works on the raw device, no mounting, so it
//! is the same on Windows and Linux.

use anyhow::{Context, Result, anyhow, bail};
use hitch_core::firstboot::{CONF_PATH, FirstbootConf};
use hitch_core::gpt;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// What happened to one drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Personalized {
    pub disk_guid: String,
    pub firstboot_conf: bool,
}

/// Rewrite the GUIDs, then (if given) write the config. `conf` was already parsed with
/// [`FirstbootConf::parse`], and is rendered again here, so only checked content lands.
pub fn personalize<D: Read + Write + Seek>(
    disk: &mut D,
    conf: Option<&FirstbootConf>,
) -> Result<Personalized> {
    let r =
        gpt::rewrite_guids(disk, &mut gpt::random_guid).context("giving the drive new GUIDs")?;
    if let Some(c) = conf {
        let text = c.render().map_err(|e| anyhow!("{e}"))?;
        write_esp_file(disk, CONF_PATH, text.as_bytes()).context("writing firstboot.conf")?;
    }
    Ok(Personalized {
        disk_guid: gpt::guid_string(&r.disk_guid),
        firstboot_conf: conf.is_some(),
    })
}

/// Create or replace `path` (folders separated by `/`) on the disk's EFI partition.
pub fn write_esp_file<D: Read + Write + Seek>(disk: &mut D, path: &str, data: &[u8]) -> Result<()> {
    let table = gpt::read(disk)?;
    let esp = table
        .esp()
        .ok_or_else(|| anyhow!("the drive has no EFI system partition"))?
        .clone();
    let part = Slice::new(disk, esp.offset_bytes(), esp.len_bytes())?;
    let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new())
        .context("the EFI partition is not a FAT filesystem")?;
    {
        let mut dir = fs.root_dir();
        let (folders, name) = match path.rsplit_once('/') {
            Some((f, n)) => (f, n),
            None => ("", path),
        };
        for f in folders.split('/').filter(|f| !f.is_empty()) {
            dir = dir.create_dir(f)?;
        }
        let mut file = dir.create_file(name)?;
        file.truncate()?;
        file.write_all(data)?;
        file.flush()?;
    }
    fs.unmount()?;
    Ok(())
}

/// A window onto part of a disk, so the FAT driver sees only the partition.
struct Slice<'a, D> {
    disk: &'a mut D,
    start: u64,
    len: u64,
    pos: u64,
}

impl<'a, D: Seek> Slice<'a, D> {
    fn new(disk: &'a mut D, start: u64, len: u64) -> Result<Self> {
        let end = disk.seek(SeekFrom::End(0))?;
        if start.checked_add(len).is_none_or(|e| e > end) {
            bail!("the EFI partition reaches past the end of the drive");
        }
        Ok(Slice {
            disk,
            start,
            len,
            pos: 0,
        })
    }

    fn room(&self, want: usize) -> usize {
        want.min(self.len.saturating_sub(self.pos) as usize)
    }
}

impl<D: Read + Seek> Read for Slice<'_, D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.room(buf.len());
        if n == 0 {
            return Ok(0);
        }
        self.disk.seek(SeekFrom::Start(self.start + self.pos))?;
        let n = self.disk.read(&mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<D: Write + Seek> Write for Slice<'_, D> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.room(buf.len());
        if n == 0 && !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write past the end of the EFI partition",
            ));
        }
        self.disk.seek(SeekFrom::Start(self.start + self.pos))?;
        let n = self.disk.write(&buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.disk.flush()
    }
}

impl<D> Seek for Slice<'_, D> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        match new {
            Some(n) if n <= self.len => {
                self.pos = n;
                Ok(n)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek outside the EFI partition",
            )),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hitch_core::firstboot::Account;

    /// The bytes of a test disk with a GPT and an empty FAT ESP (used by other tests).
    pub fn image_bytes() -> Vec<u8> {
        disk().into_inner()
    }
    use hitch_core::gpt::testdisk;

    /// A test disk whose ESP holds an empty FAT filesystem.
    fn disk() -> std::io::Cursor<Vec<u8>> {
        let mut d = testdisk::disk(8192);
        let esp = gpt::read(&mut d).unwrap().esp().unwrap().clone();
        let mut part = Slice::new(&mut d, esp.offset_bytes(), esp.len_bytes()).unwrap();
        fatfs::format_volume(&mut part, fatfs::FormatVolumeOptions::new()).unwrap();
        d
    }

    fn read_esp_file(d: &mut std::io::Cursor<Vec<u8>>, path: &str) -> String {
        let esp = gpt::read(d).unwrap().esp().unwrap().clone();
        let part = Slice::new(d, esp.offset_bytes(), esp.len_bytes()).unwrap();
        let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new()).unwrap();
        let mut s = String::new();
        fs.root_dir()
            .open_file(path)
            .unwrap()
            .read_to_string(&mut s)
            .unwrap();
        s
    }

    fn conf() -> FirstbootConf {
        FirstbootConf {
            ask_account: false,
            timezone: None,
            hostname: Some("lab-1".into()),
            account: Some(Account {
                username: "student".into(),
                full_name: None,
                password_hash: "$6$salt$hash".into(),
                admin: false,
                force_password_change: true,
            }),
        }
    }

    #[test]
    fn new_guids_and_the_config_on_the_esp() {
        let mut d = disk();
        let before = gpt::read(&mut d).unwrap();
        let r = personalize(&mut d, Some(&conf())).unwrap();
        assert!(r.firstboot_conf);

        let after = gpt::read(&mut d).unwrap();
        assert_ne!(after.disk_guid, before.disk_guid);
        assert_eq!(gpt::guid_string(&after.disk_guid), r.disk_guid);
        for (a, b) in after.partitions.iter().zip(&before.partitions) {
            assert_ne!(a.unique_guid, b.unique_guid);
            assert_eq!((a.first_lba, a.last_lba), (b.first_lba, b.last_lba));
        }
        let text = read_esp_file(&mut d, "hitch/firstboot.conf");
        assert_eq!(FirstbootConf::parse(&text).unwrap(), conf());
    }

    #[test]
    fn replacing_the_config_leaves_no_old_bytes() {
        let mut d = disk();
        write_esp_file(&mut d, CONF_PATH, &[b'x'; 900]).unwrap();
        personalize(&mut d, Some(&conf())).unwrap();
        let text = read_esp_file(&mut d, "hitch/firstboot.conf");
        assert!(!text.contains('x'), "file was truncated before writing");
    }

    #[test]
    fn without_a_config_only_guids_change() {
        let mut d = disk();
        let r = personalize(&mut d, None).unwrap();
        assert!(!r.firstboot_conf);
        let esp = gpt::read(&mut d).unwrap().esp().unwrap().clone();
        let part = Slice::new(&mut d, esp.offset_bytes(), esp.len_bytes()).unwrap();
        let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new()).unwrap();
        assert!(fs.root_dir().open_dir("hitch").is_err());
    }

    #[test]
    fn slice_stays_inside_the_partition() {
        let mut d = std::io::Cursor::new(vec![0u8; 4096]);
        assert!(Slice::new(&mut d, 4000, 200).is_err());
        let mut s = Slice::new(&mut d, 1024, 512).unwrap();
        assert!(s.seek(SeekFrom::Start(513)).is_err());
        s.seek(SeekFrom::End(-2)).unwrap();
        assert_eq!(s.write(&[1, 2, 3, 4]).unwrap(), 2);
        assert!(s.write(&[5]).is_err());
        assert_eq!(&d.get_ref()[1534..1537], &[1, 2, 0]);
    }
}
