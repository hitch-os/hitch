//! After a drive is written and verified: give it its own GPT GUIDs and root filesystem UUID,
//! and put its `hitch/firstboot.conf` on the EFI partition. Works on the raw device, no
//! mounting, so it is the same on Windows and Linux.

use crate::ext4;
use anyhow::{Context, Result, anyhow, bail};
use hitch_core::firstboot::{CONF_PATH, FirstbootConf};
use hitch_core::gpt;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// What happened to one drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Personalized {
    pub disk_guid: String,
    pub firstboot_conf: bool,
    /// The root filesystem's new UUID, or why it kept the image's.
    pub fs_uuid: Result<String, &'static str>,
}

/// GPT name of the root partition (the builder's `togo::ROOT_LABEL`).
const ROOT_PARTITION: &str = "hitch-root";

/// Rewrite the GUIDs, then (if given) write the config. `conf` was already parsed with
/// [`FirstbootConf::parse`], and is rendered again here, so only checked content lands.
pub fn personalize<D: Read + Write + Seek>(
    disk: &mut D,
    conf: Option<&FirstbootConf>,
) -> Result<Personalized> {
    let before = gpt::read(disk).context("reading the partition table")?;
    let r =
        gpt::rewrite_guids(disk, &mut gpt::random_guid).context("giving the drive new GUIDs")?;
    follow_in_bcd(disk, &before).context("giving the Windows boot store the new GUIDs")?;
    let fs_uuid = new_fs_uuid(disk).context("giving the root filesystem a new UUID")?;
    if let Some(c) = conf {
        let text = c.render().map_err(|e| anyhow!("{e}"))?;
        write_esp_file(disk, CONF_PATH, text.as_bytes()).context("writing firstboot.conf")?;
    }
    Ok(Personalized {
        disk_guid: gpt::guid_string(&r.disk_guid),
        firstboot_conf: conf.is_some(),
        fs_uuid,
    })
}

/// Windows's boot store names its partitions by GPT GUID and the disk by the disk GUID: swap
/// in the new ones, in `EFI/Microsoft/Boot/BCD` and its logs. A drive without one is left as
/// it is.
fn follow_in_bcd<D: Read + Write + Seek>(disk: &mut D, before: &gpt::Gpt) -> Result<()> {
    let after = gpt::read(disk)?;
    let mut pairs = vec![(before.disk_guid, after.disk_guid)];
    for p in &before.partitions {
        if let Some(q) = after.partitions.iter().find(|q| q.number == p.number) {
            pairs.push((p.unique_guid, q.unique_guid));
        }
    }
    let Some(esp) = after.esp().cloned() else {
        return Ok(());
    };
    let part = Slice::new(disk, esp.offset_bytes(), esp.len_bytes())?;
    let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new())
        .context("the EFI partition is not a FAT filesystem")?;
    if let Ok(dir) = fs.root_dir().open_dir("EFI/Microsoft/Boot") {
        for entry in dir.iter() {
            let entry = entry?;
            if !entry.is_file() || !entry.file_name().to_ascii_uppercase().starts_with("BCD") {
                continue;
            }
            let mut file = entry.to_file();
            let mut data = Vec::new();
            file.read_to_end(&mut data)?;
            let mut hit = false;
            for (old, new) in &pairs {
                let mut i = 0;
                while let Some(pos) = data[i..].windows(16).position(|w| w == old) {
                    let at = i + pos;
                    data[at..at + 16].copy_from_slice(new);
                    i = at + 16;
                    hit = true;
                }
            }
            if hit {
                file.seek(SeekFrom::Start(0))?;
                file.write_all(&data)?;
                file.flush()?;
            }
        }
    }
    fs.unmount()?;
    Ok(())
}

/// A new UUID for the root filesystem, also where the EFI partition names the old one
/// (GRUB's `search.fs_uuid` in `EFI/*/grub.cfg`, or built into an unsigned GRUB).
fn new_fs_uuid<D: Read + Write + Seek>(disk: &mut D) -> Result<Result<String, &'static str>> {
    let table = gpt::read(disk)?;
    let Some(root) = table.partitions.iter().find(|p| p.name == ROOT_PARTITION) else {
        return Ok(Err("the drive has no hitch-root partition"));
    };
    let new = ext4::random_uuid()?;
    match ext4::set_uuid(disk, root.offset_bytes(), root.len_bytes(), new)? {
        ext4::Outcome::Kept(why) => Ok(Err(why)),
        ext4::Outcome::Changed { old, .. } => {
            let (old, new) = (ext4::uuid_string(&old), ext4::uuid_string(&new));
            replace_on_esp(disk, old.as_bytes(), new.as_bytes())?;
            Ok(Ok(new))
        }
    }
}

/// Replace `old` with `new` (same length) in every file under `EFI/` and `loader/` on the EFI
/// partition, and rename any `EFI/` subdirectory whose name embeds `old` (e.g. Pop!_OS's
/// `EFI/Pop_OS-<uuid>`). Returns how many files changed.
pub fn replace_on_esp<D: Read + Write + Seek>(
    disk: &mut D,
    old: &[u8],
    new: &[u8],
) -> Result<usize> {
    if old.len() != new.len() || old.is_empty() {
        bail!("replacement must keep the length");
    }
    let table = gpt::read(disk)?;
    let Some(esp) = table.esp().cloned() else {
        return Ok(0);
    };
    replace_in_fat(disk, &esp, old, new)
}

/// [`replace_on_esp`] on a given FAT partition (a system's own EFI partition on a drive it
/// shares, where it has the basic data type).
pub fn replace_in_fat<D: Read + Write + Seek>(
    disk: &mut D,
    esp: &gpt::Partition,
    old: &[u8],
    new: &[u8],
) -> Result<usize> {
    if old.len() != new.len() || old.is_empty() {
        bail!("replacement must keep the length");
    }
    let part = Slice::new(disk, esp.offset_bytes(), esp.len_bytes())?;
    let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new())
        .context("the EFI partition is not a FAT filesystem")?;
    let mut changed = 0;
    for top in ["EFI", "loader"] {
        if let Ok(root_sub) = fs.root_dir().open_dir(top) {
            let mut dirs = vec![root_sub];
            while let Some(dir) = dirs.pop() {
                for entry in dir.iter() {
                    let entry = entry?;
                    let name = entry.file_name();
                    if name == "." || name == ".." {
                        continue;
                    }
                    if entry.is_dir() {
                        dirs.push(entry.to_dir());
                        continue;
                    }
                    let mut file = entry.to_file();
                    let mut data = Vec::new();
                    file.read_to_end(&mut data)?;
                    let mut hit = false;
                    let mut i = 0;
                    while let Some(pos) = data[i..].windows(old.len()).position(|w| w == old) {
                        let at = i + pos;
                        data[at..at + old.len()].copy_from_slice(new);
                        i = at + old.len();
                        hit = true;
                    }
                    if hit {
                        file.seek(SeekFrom::Start(0))?;
                        file.write_all(&data)?;
                        file.flush()?;
                        changed += 1;
                    }
                }
            }
        }
    }
    // Rename `EFI/Pop_OS-<old>` -> `EFI/Pop_OS-<new>` (or any EFI/ subdir embedding the old UUID).
    if let (Ok(old_s), Ok(new_s)) = (std::str::from_utf8(old), std::str::from_utf8(new))
        && let Ok(efi) = fs.root_dir().open_dir("EFI")
    {
        let mut to_rename = Vec::new();
        for entry in efi.iter() {
            let entry = entry?;
            let name = entry.file_name();
            if entry.is_dir() && name.contains(old_s) {
                to_rename.push((name.clone(), name.replace(old_s, new_s)));
            }
        }
        for (from, to) in to_rename {
            efi.rename(&from, &efi, &to)?;
        }
    }
    fs.unmount()?;
    Ok(changed)
}

/// Create or replace `path` (folders separated by `/`) on the disk's EFI partition.
pub fn write_esp_file<D: Read + Write + Seek>(disk: &mut D, path: &str, data: &[u8]) -> Result<()> {
    let table = gpt::read(disk)?;
    let esp = table
        .esp()
        .ok_or_else(|| anyhow!("the drive has no EFI system partition"))?
        .clone();
    write_fat_file(disk, &esp, path, data)
}

/// [`write_esp_file`] on a given FAT partition.
pub fn write_fat_file<D: Read + Write + Seek>(
    disk: &mut D,
    esp: &gpt::Partition,
    path: &str,
    data: &[u8],
) -> Result<()> {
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
pub(crate) struct Slice<'a, D> {
    disk: &'a mut D,
    start: u64,
    len: u64,
    pos: u64,
}

impl<'a, D: Seek> Slice<'a, D> {
    pub(crate) fn new(disk: &'a mut D, start: u64, len: u64) -> Result<Self> {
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

    fn read_esp_bytes(d: &mut std::io::Cursor<Vec<u8>>, path: &str) -> Vec<u8> {
        let esp = gpt::read(d).unwrap().esp().unwrap().clone();
        let part = Slice::new(d, esp.offset_bytes(), esp.len_bytes()).unwrap();
        let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new()).unwrap();
        let mut b = Vec::new();
        fs.root_dir()
            .open_file(path)
            .unwrap()
            .read_to_end(&mut b)
            .unwrap();
        b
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
            boot_label: None,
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

    /// The test disk with a small ext4 root (superblocks only) whose UUID the ESP's GRUB
    /// config names, as grub-install writes it.
    fn disk_with_root(incompat: u32, ro: u32) -> std::io::Cursor<Vec<u8>> {
        let mut d = disk();
        let root = gpt::read(&mut d).unwrap().partitions[1].clone();
        let fs = ext4::tests::fs(0, incompat, ro).into_inner();
        assert!(fs.len() as u64 <= root.len_bytes());
        let at = root.offset_bytes() as usize;
        d.get_mut()[at..at + fs.len()].copy_from_slice(&fs);
        let old = ext4::uuid_string(&[0xAA; 16]);
        let cfg = format!("search.fs_uuid {old} root hd0,gpt2\nset prefix=($root)'/boot/grub'\n");
        write_esp_file(&mut d, "EFI/BOOT/grub.cfg", cfg.as_bytes()).unwrap();
        write_esp_file(&mut d, "EFI/ubuntu/grub.cfg", cfg.as_bytes()).unwrap();
        let mut bin = vec![0u8; 5000];
        bin[3000..3036].copy_from_slice(old.as_bytes());
        write_esp_file(&mut d, "EFI/BOOT/BOOTX64.EFI", &bin).unwrap();
        d
    }

    #[test]
    fn the_root_filesystem_gets_its_own_uuid_and_grub_follows() {
        let old = ext4::uuid_string(&[0xAA; 16]);
        let mut d = disk_with_root(0x2000, 0x401);
        let r = personalize(&mut d, None).unwrap();
        let new = r.fs_uuid.clone().unwrap();
        assert_ne!(new, old);
        for f in ["EFI/BOOT/grub.cfg", "EFI/ubuntu/grub.cfg"] {
            let cfg = read_esp_file(&mut d, f);
            assert!(
                cfg.starts_with(&format!("search.fs_uuid {new} root")),
                "{f}: {cfg}"
            );
        }
        // Unsigned GRUB keeps that config inside its binary: same length, same place.
        let esp = gpt::read(&mut d).unwrap().esp().unwrap().clone();
        let part = Slice::new(&mut d, esp.offset_bytes(), esp.len_bytes()).unwrap();
        let fs = fatfs::FileSystem::new(part, fatfs::FsOptions::new()).unwrap();
        let mut bin = Vec::new();
        fs.root_dir()
            .open_file("EFI/BOOT/BOOTX64.EFI")
            .unwrap()
            .read_to_end(&mut bin)
            .unwrap();
        assert_eq!(bin.len(), 5000);
        assert_eq!(&bin[3000..3036], new.as_bytes());
        drop(fs);
        // A second drive from the same image gets another one.
        let mut d2 = disk_with_root(0x2000, 0x401);
        assert_ne!(personalize(&mut d2, None).unwrap().fs_uuid.unwrap(), new);
    }

    #[test]
    fn without_a_checksum_seed_the_uuid_and_grub_stay() {
        let old = ext4::uuid_string(&[0xAA; 16]);
        let mut d = disk_with_root(0, 0x401);
        let r = personalize(&mut d, None).unwrap();
        assert!(r.fs_uuid.is_err());
        assert!(read_esp_file(&mut d, "EFI/BOOT/grub.cfg").contains(&old));
    }

    #[test]
    fn the_windows_boot_store_follows_the_new_guids() {
        let mut d = disk();
        let before = gpt::read(&mut d).unwrap();
        let (dg, pg) = (before.disk_guid, before.partitions[0].unique_guid);
        let mut store = b"regf....".to_vec();
        store.extend_from_slice(&pg);
        store.extend_from_slice(b"..");
        store.extend_from_slice(&dg);
        write_esp_file(&mut d, "EFI/Microsoft/Boot/BCD", &store).unwrap();
        write_esp_file(&mut d, "EFI/Microsoft/Boot/other.bin", &store).unwrap();
        personalize(&mut d, None).unwrap();
        let after = gpt::read(&mut d).unwrap();
        let mut want = b"regf....".to_vec();
        want.extend_from_slice(&after.partitions[0].unique_guid);
        want.extend_from_slice(b"..");
        want.extend_from_slice(&after.disk_guid);
        assert_ne!(want, store);
        assert_eq!(read_esp_bytes(&mut d, "EFI/Microsoft/Boot/BCD"), want);
        // Only the store and its logs are touched.
        assert_eq!(
            read_esp_bytes(&mut d, "EFI/Microsoft/Boot/other.bin"),
            store
        );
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

    #[test]
    fn systemd_boot_entries_and_pop_dir_follow_new_uuid() {
        let mut d = disk();
        let old = "11111111-2222-4333-8444-555555555555";
        let new = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        write_esp_file(
            &mut d,
            &format!("EFI/Pop_OS-{old}/vmlinuz.efi"),
            b"kernel-bytes",
        )
        .unwrap();
        write_esp_file(
            &mut d,
            "loader/entries/Pop_OS-current.conf",
            format!(
                "title Pop!_OS\nlinux /EFI/Pop_OS-{old}/vmlinuz.efi\noptions root=UUID={old} ro quiet\n"
            )
            .as_bytes(),
        )
        .unwrap();

        let changed = replace_on_esp(&mut d, old.as_bytes(), new.as_bytes()).unwrap();
        assert_eq!(changed, 1);

        let entry = read_esp_file(&mut d, "loader/entries/Pop_OS-current.conf");
        assert!(!entry.contains(old));
        assert!(entry.contains(&format!("/EFI/Pop_OS-{new}/vmlinuz.efi")));
        assert!(entry.contains(&format!("root=UUID={new}")));

        let kernel = read_esp_file(&mut d, &format!("EFI/Pop_OS-{new}/vmlinuz.efi"));
        assert_eq!(kernel, "kernel-bytes");
    }
}
