//! Several systems on one drive, next to whatever is on it already (`hitch-helper add`).
//!
//! What is on the drive stays as it is: its partitions are never moved, resized or written,
//! and the partition table only gains entries. Each new system's partitions go into free
//! space, copied from its built image (new GUIDs, a new root filesystem UUID, its own
//! firstboot.conf); its EFI partition gets the basic data type, so the firmware starts only
//! the drive's menu. The menu goes into the drive's EFI partition (`\EFI\hitch\`, and
//! `\EFI\BOOT\` with what was there kept in `\EFI\hitch\previous-boot\`), or, on a drive
//! without one, into a new `hitch-menu` partition. Each menu entry starts a system's own
//! vendor loader: never its `\EFI\BOOT\` copy, whose shim would run its fallback and write
//! boot entries into the PC's firmware.
//!
//! The menu's loader must read its grub.cfg from the folder it was started from, so it can
//! live in `\EFI\hitch\` next to another OS's files: Fedora's signed shim + GRUB do (boot-tested
//! 2026-12-18); Ubuntu's always read `/EFI/ubuntu/`, so they are only used in a `hitch-menu`
//! partition Hitch owns.

use crate::ext4;
use crate::personalize::{self, Slice};
use anyhow::{Context, Result, anyhow, bail};
use hitch_core::firstboot::{CONF_PATH, FirstbootConf};
use hitch_core::gpt::{self, Gpt, Table};
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Partitions start on whole MiB.
pub const ALIGN: u64 = 2048;
/// A new menu partition: 256 MiB (FAT32, room for several loaders).
pub const MENU_SECTORS: u64 = 256 * 2048;
pub const MENU_PARTITION: &str = "hitch-menu";
const SYSTEM_ESP: &str = "hitch-esp";
const ROOT: &str = "hitch-root";
/// On a system's own EFI partition: its name in the menu.
pub const MENU_NAME_PATH: &str = "hitch/menu-name";
/// In `\EFI\BOOT\` while it holds Hitch's menu.
const MENU_MARK: &str = "hitch-menu.txt";
const PREVIOUS: &str = "previous-boot";
/// In every grub.cfg Hitch writes for a menu.
const MENU_HEADER: &str = "Written by hitch: this drive's start menu";

/// The menu's signed loader.
#[derive(Debug, Clone)]
pub struct Loader {
    pub shim: Vec<u8>,
    pub grub: Vec<u8>,
    pub mm: Option<Vec<u8>>,
    /// The vendor folder whose grub.cfg this GRUB reads, when it does not read the folder it
    /// was started from (Ubuntu's: "ubuntu"). Such a loader needs a partition of its own.
    pub fixed_folder: Option<String>,
}

impl Loader {
    fn bytes(&self) -> u64 {
        (self.shim.len() + self.grub.len() + self.mm.as_ref().map_or(0, Vec::len)) as u64
    }
}

/// A built system to add: its image, partition table, config and menu name.
pub struct NewSystem<R> {
    pub image: R,
    pub table: Gpt,
    pub conf: Option<FirstbootConf>,
    pub name: String,
    /// The space the system gets, in sectors (whole MiB): its root partition is made that much
    /// larger and it is placed where nothing follows it, so its first start grows only into
    /// that. `None`: an equal share of the free space, to grow into.
    pub size: Option<u64>,
}

impl<R: Read + Seek> NewSystem<R> {
    pub fn open(mut image: R, conf: Option<FirstbootConf>, name: String) -> Result<Self> {
        let table = gpt::read(&mut image).context("reading the image's partition table")?;
        if table.esp().is_none() {
            bail!("the image has no EFI partition");
        }
        if !table.partitions.iter().any(|p| p.name == ROOT) {
            bail!(
                "the image has no {ROOT} partition (only Linux systems built by Hitch can share a drive)"
            );
        }
        Ok(NewSystem {
            image,
            table,
            conf,
            name,
            size: None,
        })
    }

    /// The sectors the image's partitions take, each from a whole MiB.
    fn image_sectors(&self) -> u64 {
        self.table
            .partitions
            .iter()
            .map(|p| align_up(p.last_lba + 1 - p.first_lba))
            .sum()
    }

    /// The sectors the system takes on the drive.
    pub fn sectors(&self) -> u64 {
        self.size.unwrap_or_else(|| self.image_sectors())
    }
}

/// Where everything goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub menu: Option<(u64, u64)>,
    pub systems: Vec<Vec<Placed>>,
}

/// One partition of a new system: the image's partition and where it goes on the drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub src: gpt::Partition,
    pub first: u64,
    pub last: u64,
}

fn align_up(n: u64) -> u64 {
    n.div_ceil(ALIGN) * ALIGN
}

fn gib(sectors: u64) -> String {
    format!("{:.1} GB", (sectors * gpt::SECTOR) as f64 / 1e9)
}

/// Place the menu (if the drive needs one) and the systems in the drive's free space, all in
/// the largest free stretch. Systems without a size go first, each followed by an equal share
/// of what is left, for its root partition to grow into on its first start. Systems with a
/// size (`Some(sectors)`) go at the stretch's end, one after another with their root
/// partitions made that much larger: nothing free follows them, so they grow no further, and
/// what is left stays free before them.
pub fn plan(table: &Table, systems: &[(&Gpt, Option<u64>)], need_menu: bool) -> Result<Plan> {
    if systems.is_empty() {
        bail!("no systems to add");
    }
    let mut free = table.free(ALIGN);
    let menu = if need_menu {
        let Some(i) = free.iter().position(|(f, l)| l - f + 1 >= MENU_SECTORS) else {
            bail!(
                "not enough free space for the start menu ({} needed)",
                gib(MENU_SECTORS)
            );
        };
        let first = free[i].0;
        free[i].0 += MENU_SECTORS;
        if free[i].0 > free[i].1 {
            free.remove(i);
        }
        Some((first, first + MENU_SECTORS - 1))
    } else {
        None
    };
    let image = |g: &Gpt| -> u64 {
        g.partitions
            .iter()
            .map(|p| align_up(p.last_lba + 1 - p.first_lba))
            .sum()
    };
    for (i, (g, size)) in systems.iter().enumerate() {
        if let Some(s) = size
            && *s < image(g)
        {
            bail!(
                "system {} is given {}, less than its own size ({})",
                i + 1,
                gib(*s),
                gib(image(g))
            );
        }
    }
    let need: u64 = systems.iter().map(|(g, s)| s.unwrap_or(image(g))).sum();
    let (start, last) = free
        .iter()
        .copied()
        .max_by_key(|(f, l)| l - f)
        .unwrap_or((1, 0));
    let room = (last + 1).saturating_sub(start);
    if room < need {
        bail!(
            "not enough free space: the systems need {}, the largest free stretch on the drive is {}",
            gib(need),
            gib(room)
        );
    }
    let sized: u64 = systems.iter().filter_map(|(_, s)| *s).sum();
    let growing = systems.iter().filter(|(_, s)| s.is_none()).count() as u64;
    // The sized systems' block, from a whole MiB to the stretch's last sector.
    let sized_at = (last + 1 - sized) / ALIGN * ALIGN;
    let unsized_need = need - sized;
    if sized_at < start + unsized_need {
        bail!(
            "not enough free space: the systems need {}, the largest free stretch on the drive is {}",
            gib(need + ALIGN),
            gib(room)
        );
    }
    let share = (sized_at - start)
        .saturating_sub(unsized_need)
        .checked_div(growing)
        .unwrap_or(0)
        / ALIGN
        * ALIGN;
    let place = |g: &Gpt, size: Option<u64>, at: &mut u64, end: Option<u64>| -> Vec<Placed> {
        let mut parts = g.partitions.clone();
        parts.sort_by_key(|p| p.first_lba);
        // A sized system's root takes what its other partitions leave of its size.
        let others: u64 = parts
            .iter()
            .filter(|p| p.name != ROOT)
            .map(|p| align_up(p.last_lba + 1 - p.first_lba))
            .sum();
        let mut placed = Vec::new();
        for p in parts {
            let mut len = p.last_lba + 1 - p.first_lba;
            if let (Some(s), true) = (size, p.name == ROOT) {
                len = s - others;
            }
            placed.push(Placed {
                first: *at,
                last: *at + len - 1,
                src: p,
            });
            *at = align_up(*at + len);
        }
        // The last sized system reaches the stretch's end (less than a MiB more).
        if let (Some(end), Some(root)) = (end, placed.iter_mut().rfind(|p| p.src.name == ROOT))
            && root.last + 1 == *at
        {
            root.last = end;
            *at = end + 1;
        }
        placed
    };
    let mut at = start;
    let mut sized_next = sized_at;
    let last_sized = systems.iter().rposition(|(_, s)| s.is_some());
    let mut out = Vec::new();
    for (i, (g, size)) in systems.iter().enumerate() {
        if size.is_some() {
            let end = (Some(i) == last_sized).then_some(last);
            out.push(place(g, *size, &mut sized_next, end));
        } else {
            out.push(place(g, None, &mut at, None));
            at += share;
        }
    }
    Ok(Plan { menu, systems: out })
}

/// The drive's table, or a new one for a blank drive. A drive with an MBR partition table is
/// refused: converting it is not done (yet).
pub fn open_table<D: Read + Write + Seek>(disk: &mut D, sectors: u64) -> Result<Table> {
    match Table::read(disk) {
        Ok(t) => Ok(t),
        Err(gpt::GptError::NotGpt) => {
            let mut mbr = [0u8; 512];
            disk.seek(SeekFrom::Start(0))?;
            disk.read_exact(&mut mbr)?;
            let used = mbr[510..512] == [0x55, 0xaa] && (0..4).any(|i| mbr[446 + 16 * i + 4] != 0);
            if used {
                bail!(
                    "this drive has an MBR partition table; Hitch adds systems only to GPT drives"
                );
            }
            Ok(Table::new_empty(sectors, gpt::random_guid()?)?)
        }
        Err(e) => Err(anyhow!(e).context("reading the drive's partition table")),
    }
}

/// When the systems don't fit in the drive's free space: the sectors they need in one free
/// stretch (with the start menu's partition when the drive has no EFI partition).
pub fn room_needed<D: Read + Write + Seek, R: Read + Seek>(
    disk: &mut D,
    sectors: u64,
    systems: &[NewSystem<R>],
) -> Result<Option<u64>> {
    let mut table = open_table(disk, sectors)?;
    table.reach_end(sectors)?;
    let need_menu = !table.partitions().iter().any(|p| p.is_esp());
    let tables: Vec<(&Gpt, Option<u64>)> = systems.iter().map(|s| (&s.table, s.size)).collect();
    if plan(&table, &tables, need_menu).is_ok() {
        return Ok(None);
    }
    let need: u64 = systems.iter().map(NewSystem::sectors).sum();
    Ok(Some(
        need + if need_menu { MENU_SECTORS } else { 0 } + ALIGN,
    ))
}

/// What [`add`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// The menu's entries, in order.
    pub menu: Vec<String>,
    pub menu_partition: u32,
    /// The new partitions, per system.
    pub partitions: Vec<Vec<u32>>,
}

/// Add `systems` to the drive `disk` of `sectors` 512-byte sectors. `loader` is the menu's
/// loader; without one, Fedora's is taken from a system that has it (or, for a drive that gets
/// a menu partition of its own, the first system's signed loader). `progress` gets
/// (bytes copied, bytes to copy).
pub fn add<D: Read + Write + Seek, R: Read + Seek>(
    disk: &mut D,
    sectors: u64,
    systems: &mut [NewSystem<R>],
    loader: Option<Loader>,
    fallback: Option<Loader>,
    verify: bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Added> {
    let mut table = open_table(disk, sectors)?;
    table.reach_end(sectors)?;
    let existing_esp = table.partitions().into_iter().find(|p| p.is_esp());
    // A menu partition Hitch made earlier is Hitch's own: any signed loader may live there.
    let own = existing_esp
        .as_ref()
        .is_none_or(|p| p.name == MENU_PARTITION);
    let loader = match loader {
        Some(l) => l,
        None => {
            let installed = match &existing_esp {
                Some(esp) => installed_loader(disk, esp).or_else(|| fedora_on(disk, esp)),
                None => None,
            };
            // A loader that always reads one vendor folder's grub.cfg (Ubuntu's, Debian's)
            // can be the menu where that folder is free: not another OS's.
            let taken = match (&existing_esp, own) {
                (Some(esp), false) => taken_folders(disk, esp)?,
                _ => Vec::new(),
            };
            match installed {
                Some(l) => l,
                None => match loader_from_systems(systems, &|v| {
                    !taken.contains(&v.to_ascii_lowercase())
                }) {
                    Ok(l) => l,
                    // Fedora's, fetched by the app: it reads its menu from its own folder.
                    Err(e) => fallback.ok_or(e)?,
                },
            }
        }
    };
    if let (Some(esp), false, Some(v)) = (&existing_esp, own, &loader.fixed_folder)
        && taken_folders(disk, esp)?.contains(&v.to_ascii_lowercase())
    {
        bail!(
            "the start menu's loader reads \\EFI\\{v}\\, which another system on the drive uses; Fedora's loader is needed"
        );
    }
    if let Some(esp) = &existing_esp {
        check_room(disk, esp, 2 * loader.bytes() + (1 << 20))?;
    }
    let tables: Vec<(&Gpt, Option<u64>)> = systems.iter().map(|s| (&s.table, s.size)).collect();
    let plan = plan(&table, &tables, existing_esp.is_none())?;

    // 1. The data, into free space only: nothing on the drive refers to it yet.
    let total: u64 = plan
        .systems
        .iter()
        .flatten()
        .map(|p| p.src.len_bytes())
        .sum();
    let mut done = 0u64;
    for (sys, placed) in systems.iter_mut().zip(&plan.systems) {
        for p in placed {
            copy_range(
                &mut sys.image,
                p.src.offset_bytes(),
                disk,
                p.first * gpt::SECTOR,
                p.src.len_bytes(),
                &mut done,
                total,
                progress,
            )?;
        }
    }
    if verify {
        for (sys, placed) in systems.iter_mut().zip(&plan.systems) {
            for p in placed {
                compare_range(
                    &mut sys.image,
                    p.src.offset_bytes(),
                    disk,
                    p.first * gpt::SECTOR,
                    p.src.len_bytes(),
                )?;
            }
        }
    }

    // 2. The partition table gains the new entries (existing ones untouched).
    let before = table.partitions();
    let menu_number = match plan.menu {
        Some((first, last)) => table.add(
            gpt::ESP_TYPE,
            gpt::random_guid()?,
            first,
            last,
            MENU_PARTITION,
        )?,
        None => existing_esp.as_ref().expect("an EFI partition").number,
    };
    let mut numbers = Vec::new();
    for placed in &plan.systems {
        let mut nums = Vec::new();
        for p in placed {
            let ty = if p.src.is_esp() {
                gpt::BASIC_DATA_TYPE
            } else {
                p.src.type_guid
            };
            nums.push(table.add(ty, gpt::random_guid()?, p.first, p.last, &p.src.name)?);
        }
        numbers.push(nums);
    }
    table.write(disk).context("writing the partition table")?;
    let after = table.partitions();
    for p in &before {
        if !after.contains(p) {
            bail!("partition {} changed; stopping", p.number);
        }
    }

    // 3. Each system: a new root filesystem UUID, its config and menu name.
    for ((sys, placed), nums) in systems.iter().zip(&plan.systems).zip(&numbers) {
        let find = |pred: &dyn Fn(&gpt::Partition) -> bool| {
            placed
                .iter()
                .zip(nums)
                .find(|(p, _)| pred(&p.src))
                .and_then(|(_, n)| after.iter().find(|q| q.number == *n).cloned())
        };
        let esp = find(&|p| p.is_esp()).ok_or_else(|| anyhow!("no EFI partition placed"))?;
        if let Some(root) = find(&|p| p.name == ROOT) {
            let new = ext4::random_uuid()?;
            if let ext4::Outcome::Changed { old, .. } =
                ext4::set_uuid(disk, root.offset_bytes(), root.len_bytes(), new)?
            {
                let (old, new) = (ext4::uuid_string(&old), ext4::uuid_string(&new));
                personalize::replace_in_fat(disk, &esp, old.as_bytes(), new.as_bytes())
                    .context("naming the new root filesystem UUID on the EFI partition")?;
            }
        }
        if let Some(c) = &sys.conf {
            let text = c.render().map_err(|e| anyhow!("{e}"))?;
            personalize::write_fat_file(disk, &esp, CONF_PATH, text.as_bytes())
                .context("writing firstboot.conf")?;
        }
        personalize::write_fat_file(
            disk,
            &esp,
            MENU_NAME_PATH,
            format!("{}\n", menu_name(&sys.name)).as_bytes(),
        )?;
        remove_fallback(disk, &esp)?;
    }

    // 4. The menu.
    let menu_part = after
        .iter()
        .find(|p| p.number == menu_number)
        .cloned()
        .ok_or_else(|| anyhow!("the menu partition is missing"))?;
    if plan.menu.is_some() {
        format_menu(disk, &menu_part)?;
    }
    install_loader(disk, &menu_part, &loader)?;
    let entries = scan_entries(disk, &after, menu_number)?;
    if entries.is_empty() {
        bail!("no system to start was found on the drive");
    }
    let own_menu = plan.menu.is_some() || menu_part.name == MENU_PARTITION;
    write_menu(
        disk,
        &menu_part,
        &render_menu(&entries, 0),
        &loader,
        own_menu,
    )?;
    disk.flush()?;
    Ok(Added {
        menu: entries.into_iter().map(|e| e.name).collect(),
        menu_partition: menu_number,
        partitions: numbers,
    })
}

#[allow(clippy::too_many_arguments)]
fn copy_range<R: Read + Seek, D: Write + Seek>(
    src: &mut R,
    from: u64,
    dst: &mut D,
    to: u64,
    len: u64,
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    const CHUNK: u64 = 4 << 20;
    let mut buf = vec![0u8; CHUNK as usize];
    src.seek(SeekFrom::Start(from))?;
    dst.seek(SeekFrom::Start(to))?;
    let mut left = len;
    while left > 0 {
        let n = left.min(CHUNK) as usize;
        src.read_exact(&mut buf[..n])
            .context("reading the system image")?;
        dst.write_all(&buf[..n])
            .with_context(|| format!("writing at byte {}", to + len - left))?;
        left -= n as u64;
        *done += n as u64;
        progress(*done, total);
    }
    Ok(())
}

fn compare_range<R: Read + Seek, D: Read + Seek>(
    src: &mut R,
    from: u64,
    dst: &mut D,
    to: u64,
    len: u64,
) -> Result<()> {
    const CHUNK: u64 = 4 << 20;
    let mut a = vec![0u8; CHUNK as usize];
    let mut b = vec![0u8; CHUNK as usize];
    src.seek(SeekFrom::Start(from))?;
    dst.seek(SeekFrom::Start(to))?;
    let mut off = 0;
    while off < len {
        let n = (len - off).min(CHUNK) as usize;
        src.read_exact(&mut a[..n])?;
        dst.read_exact(&mut b[..n])?;
        if a[..n] != b[..n] {
            bail!(
                "verification failed at byte {}; the drive may be faulty",
                to + off
            );
        }
        off += n as u64;
    }
    Ok(())
}

/// An image opened for reading, for the FAT driver (which wants a writable device). Writes
/// fail: nothing is ever written to an image here.
struct ReadOnly<'a, R>(&'a mut R);

impl<R: Read> Read for ReadOnly<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl<R> Write for ReadOnly<'_, R> {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("the image is read only"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl<R: Seek> Seek for ReadOnly<'_, R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

fn read_fat_file<T: fatfs::ReadWriteSeek>(
    fs: &fatfs::FileSystem<T>,
    path: &str,
) -> Option<Vec<u8>> {
    let mut f = fs.root_dir().open_file(path).ok()?;
    let mut out = Vec::new();
    f.read_to_end(&mut out).ok()?;
    Some(out)
}

/// The loader of a menu Hitch put on the drive before (systems added later reuse it).
fn installed_loader<D: Read + Write + Seek>(disk: &mut D, esp: &gpt::Partition) -> Option<Loader> {
    let fs = open_fat(disk, esp).ok()?;
    fs.root_dir()
        .open_file(&format!("EFI/BOOT/{MENU_MARK}"))
        .ok()?;
    let fixed_folder = vendor_dirs(&fs).into_iter().find(|v| ours_only(&fs, v));
    Some(Loader {
        shim: read_fat_file(&fs, "EFI/hitch/shimx64.efi")?,
        grub: read_fat_file(&fs, "EFI/hitch/grubx64.efi")?,
        mm: read_fat_file(&fs, "EFI/hitch/mmx64.efi"),
        fixed_folder,
    })
}

/// Fedora's signed loader from an OS already on the drive.
fn fedora_on<D: Read + Write + Seek>(disk: &mut D, esp: &gpt::Partition) -> Option<Loader> {
    let fs = open_fat(disk, esp).ok()?;
    Some(Loader {
        shim: read_fat_file(&fs, "EFI/fedora/shimx64.efi")?,
        grub: read_fat_file(&fs, "EFI/fedora/grubx64.efi")?,
        mm: read_fat_file(&fs, "EFI/fedora/mmx64.efi"),
        fixed_folder: None,
    })
}

/// True if `EFI/<v>/` holds nothing but a menu Hitch wrote (for a fixed-folder loader).
fn ours_only<T: fatfs::ReadWriteSeek>(fs: &fatfs::FileSystem<T>, v: &str) -> bool {
    let Ok(dir) = fs.root_dir().open_dir(&format!("EFI/{v}")) else {
        return false;
    };
    let names: Vec<String> = dir
        .iter()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name())
        .filter(|n| n != "." && n != "..")
        .collect();
    names.len() == 1
        && names[0].eq_ignore_ascii_case("grub.cfg")
        && read_fat_file(fs, &format!("EFI/{v}/grub.cfg"))
            .is_some_and(|b| String::from_utf8_lossy(&b).contains(MENU_HEADER))
}

/// The vendor folders on the drive's EFI partition that belong to systems (lowercase).
fn taken_folders<D: Read + Write + Seek>(
    disk: &mut D,
    esp: &gpt::Partition,
) -> Result<Vec<String>> {
    let fs = open_fat(disk, esp)?;
    Ok(vendor_dirs(&fs)
        .into_iter()
        .filter(|v| !ours_only(&fs, v))
        .map(|v| v.to_ascii_lowercase())
        .collect())
}

/// Fedora's signed loader from a system that has it; else the first system's signed loader
/// whose fixed folder `folder_ok` allows.
fn loader_from_systems<R: Read + Seek>(
    systems: &mut [NewSystem<R>],
    folder_ok: &dyn Fn(&str) -> bool,
) -> Result<Loader> {
    let mut fallback = None;
    for sys in systems.iter_mut() {
        let esp = sys.table.esp().expect("checked on open").clone();
        let mut ro = ReadOnly(&mut sys.image);
        let part = Slice::new(&mut ro, esp.offset_bytes(), esp.len_bytes())?;
        let Ok(fs) = fatfs::FileSystem::new(part, fatfs::FsOptions::new()) else {
            continue;
        };
        let get = |v: &str| {
            Some((
                read_fat_file(&fs, &format!("EFI/{v}/shimx64.efi"))?,
                read_fat_file(&fs, &format!("EFI/{v}/grubx64.efi"))?,
                read_fat_file(&fs, &format!("EFI/{v}/mmx64.efi")),
            ))
        };
        if let Some((shim, grub, mm)) = get("fedora") {
            return Ok(Loader {
                shim,
                grub,
                mm,
                fixed_folder: None,
            });
        }
        if fallback.is_none() {
            for v in vendor_dirs(&fs) {
                if !folder_ok(&v) {
                    continue;
                }
                if let Some((shim, grub, mm)) = get(&v) {
                    fallback = Some(Loader {
                        shim,
                        grub,
                        mm,
                        fixed_folder: Some(v),
                    });
                    break;
                }
            }
        }
    }
    fallback.ok_or_else(|| {
        anyhow!(
            "no signed loader for the start menu: each system's loader reads a folder another system on the drive uses (Fedora's loader is needed)"
        )
    })
}

/// The folders under `EFI/` other than `BOOT` and Hitch's own.
fn vendor_dirs<T: fatfs::ReadWriteSeek>(fs: &fatfs::FileSystem<T>) -> Vec<String> {
    let Ok(efi) = fs.root_dir().open_dir("EFI") else {
        return Vec::new();
    };
    let mut out: Vec<String> = efi
        .iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.is_dir())
        .map(|e| e.file_name())
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l != "." && l != ".." && l != "boot" && l != "hitch"
        })
        .collect();
    out.sort_by_key(|n| n.to_ascii_lowercase());
    out
}

fn open_fat<'a, D: Read + Write + Seek>(
    disk: &'a mut D,
    p: &gpt::Partition,
) -> Result<fatfs::FileSystem<Slice<'a, D>>> {
    let part = Slice::new(disk, p.offset_bytes(), p.len_bytes())?;
    fatfs::FileSystem::new(part, fatfs::FsOptions::new())
        .with_context(|| format!("partition {} is not a FAT filesystem", p.number))
}

/// The EFI partition must have room for the menu.
fn check_room<D: Read + Write + Seek>(disk: &mut D, esp: &gpt::Partition, need: u64) -> Result<()> {
    let fs = open_fat(disk, esp)?;
    let stats = fs.stats()?;
    let free = stats.free_clusters() as u64 * stats.cluster_size() as u64;
    if free < need {
        bail!(
            "the drive's EFI partition has {} MB free; the start menu needs {} MB",
            free >> 20,
            need.div_ceil(1 << 20)
        );
    }
    Ok(())
}

/// A system's own EFI partition is no longer the firmware's: drop shim's fallback there, so
/// nothing that starts its `\EFI\BOOT\` copy writes firmware boot entries.
fn remove_fallback<D: Read + Write + Seek>(disk: &mut D, esp: &gpt::Partition) -> Result<()> {
    let fs = open_fat(disk, esp)?;
    if let Ok(boot) = fs.root_dir().open_dir("EFI/BOOT") {
        let names: Vec<String> = boot
            .iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.is_file())
            .map(|e| e.file_name())
            .filter(|n| {
                let l = n.to_ascii_lowercase();
                l.starts_with("fb") && l.ends_with(".efi")
            })
            .collect();
        for n in names {
            boot.remove(&n)?;
        }
    }
    fs.unmount()?;
    Ok(())
}

fn format_menu<D: Read + Write + Seek>(disk: &mut D, p: &gpt::Partition) -> Result<()> {
    let mut part = Slice::new(disk, p.offset_bytes(), p.len_bytes())?;
    let g = gpt::random_guid()?;
    let id = [g[0], g[1], g[2], g[3]];
    fatfs::format_volume(
        &mut part,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .volume_id(u32::from_le_bytes(id))
            .volume_label(*b"HITCH-MENU "),
    )
    .context("formatting the menu partition")?;
    Ok(())
}

fn put<T: fatfs::ReadWriteSeek>(dir: &fatfs::Dir<'_, T>, name: &str, data: &[u8]) -> Result<()> {
    let mut f = dir.create_file(name)?;
    f.truncate()?;
    f.write_all(data)?;
    f.flush()?;
    Ok(())
}

/// The loader into `\EFI\hitch\` and `\EFI\BOOT\`; what `\EFI\BOOT\` held before goes to
/// `\EFI\hitch\previous-boot\` (once: later runs find Hitch's mark there).
fn install_loader<D: Read + Write + Seek>(
    disk: &mut D,
    p: &gpt::Partition,
    loader: &Loader,
) -> Result<()> {
    let fs = open_fat(disk, p)?;
    {
        let root = fs.root_dir();
        let efi = root.create_dir("EFI")?;
        let boot = efi.create_dir("BOOT")?;
        let hitch = efi.create_dir("hitch")?;
        if boot.open_file(MENU_MARK).is_err() {
            let names: Vec<String> = boot
                .iter()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name())
                .filter(|n| n != "." && n != "..")
                .collect();
            if !names.is_empty() {
                let prev = hitch.create_dir(PREVIOUS)?;
                for n in &names {
                    if prev.open_file(n).is_ok() || prev.open_dir(n).is_ok() {
                        // Kept from an earlier run; this copy came back since (an update).
                        if n.to_ascii_lowercase().starts_with("fb") {
                            boot.remove(n)?;
                        }
                        continue;
                    }
                    boot.rename(n, &prev, n)?;
                }
            }
        }
        for (dir, shim_name) in [(&boot, "BOOTX64.EFI"), (&hitch, "shimx64.efi")] {
            put(dir, shim_name, &loader.shim)?;
            put(dir, "grubx64.efi", &loader.grub)?;
            if let Some(mm) = &loader.mm {
                put(dir, "mmx64.efi", mm)?;
            }
        }
        put(
            &boot,
            MENU_MARK,
            b"This folder holds hitch's start menu. What it held before is in \\EFI\\hitch\\previous-boot\\.\r\n",
        )?;
    }
    fs.unmount()?;
    Ok(())
}

/// One menu entry: a name, the partition, and the loader to start there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub partition: u32,
    pub loader: String,
}

/// A name fit for the menu (no quotes or GRUB syntax).
fn menu_name(s: &str) -> String {
    let n: String = s
        .chars()
        .filter(|c| c.is_alphanumeric() || " .-_()+:/,".contains(*c))
        .take(60)
        .collect();
    let n = n.trim().to_string();
    if n.is_empty() { "System".into() } else { n }
}

fn vendor_name(v: &str) -> String {
    match v.to_ascii_lowercase().as_str() {
        "microsoft" => "Windows".into(),
        "opensuse" => "openSUSE".into(),
        "kali" => "Kali Linux".into(),
        "centos" => "CentOS".into(),
        "almalinux" => "AlmaLinux".into(),
        "rocky" => "Rocky Linux".into(),
        "neon" => "KDE neon".into(),
        "systemd" => "Linux (systemd-boot)".into(),
        _ => {
            let mut c = v.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => "System".into(),
            }
        }
    }
}

/// Every system on the drive: Hitch systems by their menu name, other OSes by their loader
/// folder, in partition order.
pub fn scan_entries<D: Read + Write + Seek>(
    disk: &mut D,
    parts: &[gpt::Partition],
    menu_number: u32,
) -> Result<Vec<Entry>> {
    let mut parts: Vec<&gpt::Partition> = parts
        .iter()
        .filter(|p| p.is_esp() || p.name == SYSTEM_ESP)
        .collect();
    parts.sort_by_key(|p| p.number);
    let mut out = Vec::new();
    for p in parts {
        let Ok(fs) = open_fat(disk, p) else { continue };
        let own_name = if p.number == menu_number {
            None
        } else {
            read_fat_file(&fs, MENU_NAME_PATH)
                .map(|b| menu_name(String::from_utf8_lossy(&b).lines().next().unwrap_or("")))
        };
        let mut found = Vec::new();
        for v in vendor_dirs(&fs) {
            let candidates: &[&str] = match v.to_ascii_lowercase().as_str() {
                "microsoft" => &["Boot/bootmgfw.efi"],
                "systemd" => &["systemd-bootx64.efi"],
                _ => &["shimx64.efi", "grubx64.efi"],
            };
            if let Some(c) = candidates
                .iter()
                .find(|c| fs.root_dir().open_file(&format!("EFI/{v}/{c}")).is_ok())
            {
                found.push((vendor_name(&v), format!("/EFI/{v}/{c}")));
            }
        }
        if found.is_empty() {
            let fallback = if p.number == menu_number {
                format!("EFI/hitch/{PREVIOUS}/BOOTX64.EFI")
            } else {
                "EFI/BOOT/BOOTX64.EFI".into()
            };
            if fs.root_dir().open_file(&fallback).is_ok() {
                let name = if p.number == menu_number {
                    "What this drive started before".into()
                } else {
                    "System".into()
                };
                found.push((name, format!("/{fallback}")));
            }
        }
        match own_name {
            Some(name) => {
                if let Some((_, loader)) = found.into_iter().next() {
                    out.push(Entry {
                        name,
                        partition: p.number,
                        loader,
                    });
                }
            }
            None => out.extend(found.into_iter().map(|(name, loader)| Entry {
                name,
                partition: p.number,
                loader,
            })),
        }
    }
    Ok(out)
}

/// The menu's grub.cfg. GRUB's `$cmdpath` names the disk it started from; signed GRUBs
/// started from some drives leave it empty, then `$root` does.
pub fn render_menu(entries: &[Entry], default: usize) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "# {MENU_HEADER}. Each entry starts that system's own loader.\n"
    ));
    s.push_str("if serial --unit=0 --speed=115200; then\n");
    s.push_str("    terminal_input console serial\n    terminal_output console serial\nfi\n");
    s.push_str("set timeout=5\n");
    s.push_str(&format!("set default={default}\n"));
    s.push_str("regexp --set=1:hitch_disk '^\\(([^,)]+)' \"$cmdpath\"\n");
    s.push_str(
        "if [ -z \"$hitch_disk\" ]; then regexp --set=1:hitch_disk '^\\(?([^,)]+)' \"$root\"; fi\n",
    );
    for e in entries {
        s.push_str(&format!("menuentry '{}' {{\n", e.name));
        s.push_str(&format!("    set root=($hitch_disk,gpt{})\n", e.partition));
        s.push_str(&format!(
            "    echo \"hitch-menu: starting {} from $root\"\n",
            e.name
        ));
        s.push_str(&format!("    chainloader {}\n", e.loader));
        s.push_str("    boot\n}\n");
    }
    s.push_str("menuentry 'UEFI firmware settings' {\n    fwsetup\n}\n");
    s
}

/// The menu where its GRUB reads it: the folder it starts from, and for a loader that reads
/// a fixed vendor folder (only in a partition of Hitch's own), that folder and the
/// CD-style fallback (`/.disk/info`, `/boot/grub/grub.cfg`).
fn write_menu<D: Read + Write + Seek>(
    disk: &mut D,
    p: &gpt::Partition,
    cfg: &str,
    loader: &Loader,
    own: bool,
) -> Result<()> {
    let fs = open_fat(disk, p)?;
    {
        let root = fs.root_dir();
        let efi = root.create_dir("EFI")?;
        put(&efi.create_dir("BOOT")?, "grub.cfg", cfg.as_bytes())?;
        put(&efi.create_dir("hitch")?, "grub.cfg", cfg.as_bytes())?;
        if let Some(v) = &loader.fixed_folder {
            put(&efi.create_dir(v)?, "grub.cfg", cfg.as_bytes())?;
        }
        if let (Some(_), true) = (&loader.fixed_folder, own) {
            put(&root.create_dir(".disk")?, "info", b"hitch start menu\n")?;
            put(
                &root.create_dir("boot")?.create_dir("grub")?,
                "grub.cfg",
                cfg.as_bytes(),
            )?;
        }
    }
    fs.unmount()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const MIB: u64 = 2048;

    /// An image like the builder's: a FAT EFI partition with `vendor`'s loader, and a root.
    fn image(vendor: &str) -> Cursor<Vec<u8>> {
        let sectors = 200 * MIB;
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let mut t = Table::new_empty(sectors, [1; 16]).unwrap();
        t.add(gpt::ESP_TYPE, [2; 16], MIB, 65 * MIB - 1, SYSTEM_ESP)
            .unwrap();
        t.add(
            gpt::testdisk::LINUX_ROOT,
            [3; 16],
            65 * MIB,
            100 * MIB - 1,
            ROOT,
        )
        .unwrap();
        t.write(&mut d).unwrap();
        let esp = t.partitions()[0].clone();
        {
            let mut part = Slice::new(&mut d, esp.offset_bytes(), esp.len_bytes()).unwrap();
            fatfs::format_volume(&mut part, fatfs::FormatVolumeOptions::new()).unwrap();
        }
        let fs = open_fat(&mut d, &esp).unwrap();
        {
            let efi = fs.root_dir().create_dir("EFI").unwrap();
            let v = efi.create_dir(vendor).unwrap();
            put(&v, "shimx64.efi", format!("shim-{vendor}").as_bytes()).unwrap();
            put(&v, "grubx64.efi", format!("grub-{vendor}").as_bytes()).unwrap();
            put(&v, "grub.cfg", b"search.fs_uuid 0000 root\n").unwrap();
            let b = efi.create_dir("BOOT").unwrap();
            put(&b, "BOOTX64.EFI", b"shim").unwrap();
            put(&b, "fbx64.efi", b"fallback").unwrap();
        }
        fs.unmount().unwrap();
        // A recognisable root partition.
        let at = (65 * MIB * 512) as usize;
        d.get_mut()[at..at + 4].copy_from_slice(b"ROOT");
        d
    }

    fn system(vendor: &str, name: &str) -> NewSystem<Cursor<Vec<u8>>> {
        let conf = FirstbootConf::parse(&format!("hostname={}\n", vendor)).unwrap();
        NewSystem::open(image(vendor), Some(conf), name.into()).unwrap()
    }

    fn fat_file(d: &mut Cursor<Vec<u8>>, number: u32, path: &str) -> Option<String> {
        let p = gpt::read(d)
            .unwrap()
            .partitions
            .into_iter()
            .find(|p| p.number == number)
            .unwrap();
        let fs = open_fat(d, &p).unwrap();
        read_fat_file(&fs, path).map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    #[test]
    fn a_blank_drive_gets_a_menu_partition_and_the_systems() {
        let sectors = 2048 * MIB;
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let mut systems = vec![
            system("ubuntu", "Ubuntu 26.04"),
            system("fedora", "Fedora 44"),
        ];
        let mut last = 0;
        let a = add(
            &mut d,
            sectors,
            &mut systems,
            None,
            None,
            true,
            &mut |done, _| last = done,
        )
        .unwrap();
        assert_eq!(last, 2 * 99 * MIB * 512);
        assert_eq!(a.menu_partition, 1);
        assert_eq!(a.partitions, vec![vec![2, 3], vec![4, 5]]);
        assert_eq!(a.menu, vec!["Ubuntu 26.04", "Fedora 44"]);

        let g = gpt::read(&mut d).unwrap();
        assert!(g.partitions[0].is_esp());
        assert_eq!(g.partitions[0].name, MENU_PARTITION);
        assert_eq!(g.partitions[1].type_guid, gpt::BASIC_DATA_TYPE);
        assert_eq!(g.partitions[1].name, SYSTEM_ESP);
        assert_ne!(g.partitions[1].unique_guid, [2; 16], "new GUIDs");
        // Fedora's loader is the menu's (it reads its own folder), in BOOT and hitch.
        assert_eq!(
            fat_file(&mut d, 1, "EFI/BOOT/BOOTX64.EFI").unwrap(),
            "shim-fedora"
        );
        assert_eq!(
            fat_file(&mut d, 1, "EFI/hitch/grubx64.efi").unwrap(),
            "grub-fedora"
        );
        let cfg = fat_file(&mut d, 1, "EFI/hitch/grub.cfg").unwrap();
        assert!(
            cfg.contains(
                "set root=($hitch_disk,gpt2)\n    echo \"hitch-menu: starting Ubuntu 26.04"
            )
        );
        assert!(cfg.contains("chainloader /EFI/ubuntu/shimx64.efi"));
        assert!(cfg.contains("set root=($hitch_disk,gpt4)"));
        assert!(cfg.contains("chainloader /EFI/fedora/shimx64.efi"));
        // Each system's own partition: its config, its name, no fallback.
        assert!(
            fat_file(&mut d, 2, CONF_PATH)
                .unwrap()
                .contains("\nhostname=ubuntu\n")
        );
        assert_eq!(fat_file(&mut d, 4, MENU_NAME_PATH).unwrap(), "Fedora 44\n");
        assert!(fat_file(&mut d, 2, "EFI/BOOT/fbx64.efi").is_none());
        // The root copied; the rest of the free space split between the two roots.
        let root = &g.partitions[2];
        let at = root.offset_bytes() as usize;
        assert_eq!(&d.get_ref()[at..at + 4], b"ROOT");
        let gap = g.partitions[3].first_lba - (g.partitions[2].last_lba + 1);
        let tail = g.backup_lba - 33 - g.partitions[4].last_lba;
        assert!(gap > 700 * MIB && tail > 700 * MIB, "{gap} {tail}");
    }

    #[test]
    fn a_system_with_a_size_gets_that_and_the_rest_stays_free() {
        let sectors = 2048 * MIB;
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let mut s = system("ubuntu", "Ubuntu 26.04");
        s.size = Some(300 * MIB);
        let mut systems = vec![s];
        let mut copied = 0;
        add(
            &mut d,
            sectors,
            &mut systems,
            None,
            None,
            true,
            &mut |done, _| copied = done,
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(copied, 99 * MIB * 512, "only the image is copied");
        let g = gpt::read(&mut d).unwrap();
        let (esp, root) = (&g.partitions[1], &g.partitions[2]);
        assert_eq!(root.name, ROOT);
        // ESP + root = 300 MiB (the root reaches the drive's last usable sector).
        let total = root.last_lba + 1 - esp.first_lba;
        assert!((300 * MIB..301 * MIB).contains(&total), "{total}");
        assert_eq!(root.last_lba, g.backup_lba - 33);
        let at = root.offset_bytes() as usize;
        assert_eq!(&d.get_ref()[at..at + 4], b"ROOT");
        // The rest stays free, between the menu and the system.
        let gap = esp.first_lba - (g.partitions[0].last_lba + 1);
        assert!(gap > 1400 * MIB, "{gap}");

        // Smaller than the image: refused.
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let mut s = system("ubuntu", "Ubuntu 26.04");
        s.size = Some(10 * MIB);
        let e = add(&mut d, sectors, &mut [s], None, None, false, &mut |_, _| {}).unwrap_err();
        assert!(e.to_string().contains("less than its own size"), "{e:#}");
    }

    #[test]
    fn a_drive_with_an_os_and_files_keeps_them() {
        // An OS (Fedora, ESP + root) and a data partition, then free space.
        let sectors = 1024 * MIB;
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let src = image("fedora").into_inner();
        d.get_mut()[..src.len()].copy_from_slice(&src);
        let mut t = Table::read(&mut d).unwrap();
        t.reach_end(sectors).unwrap();
        t.add(
            gpt::BASIC_DATA_TYPE,
            [9; 16],
            100 * MIB,
            300 * MIB - 1,
            "Data",
        )
        .unwrap();
        t.write(&mut d).unwrap();
        let data_at = (100 * MIB * 512) as usize;
        for (i, b) in d.get_mut()[data_at..data_at + (200 * MIB * 512) as usize]
            .iter_mut()
            .enumerate()
        {
            *b = (i % 253) as u8;
        }
        let before = d.get_ref()[..(300 * MIB * 512) as usize].to_vec();
        let table_before = gpt::read(&mut d).unwrap();

        let mut systems = vec![system("ubuntu", "Ubuntu")];
        let a = add(
            &mut d,
            sectors,
            &mut systems,
            None,
            None,
            false,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(a.menu_partition, 1, "the existing EFI partition");
        assert_eq!(a.menu, vec!["Fedora", "Ubuntu"]);
        // Existing partitions: same entries; the data partition and the OS's root byte for byte.
        let g = gpt::read(&mut d).unwrap();
        for p in &table_before.partitions {
            assert!(g.partitions.contains(p), "{p:?}");
        }
        let root = (65 * MIB * 512) as usize;
        let diff = d.get_ref()[root..before.len()]
            .iter()
            .zip(&before[root..])
            .position(|(a, b)| a != b);
        assert_eq!(
            diff.map(|i| (root + i) / 512),
            None,
            "root and data unchanged (first changed sector)"
        );
        // The OS's loader is kept: BOOT moved to previous-boot, its vendor folder untouched.
        assert_eq!(
            fat_file(&mut d, 1, "EFI/hitch/previous-boot/fbx64.efi").unwrap(),
            "fallback"
        );
        assert_eq!(
            fat_file(&mut d, 1, "EFI/fedora/grub.cfg").unwrap(),
            "search.fs_uuid 0000 root\n"
        );
        assert!(fat_file(&mut d, 1, "EFI/BOOT/fbx64.efi").is_none());
        assert!(fat_file(&mut d, 1, "EFI/BOOT/hitch-menu.txt").is_some());

        // Adding again: the menu is rebuilt, previous-boot kept as it was.
        let mut more = vec![system("debian", "Debian")];
        let a = add(
            &mut d,
            sectors,
            &mut more,
            None,
            None,
            false,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(a.menu, vec!["Fedora", "Ubuntu", "Debian"]);
        assert_eq!(
            fat_file(&mut d, 1, "EFI/hitch/previous-boot/BOOTX64.EFI").unwrap(),
            "shim"
        );
        assert!(d.get_ref()[root..(300 * MIB * 512) as usize] == before[root..]);
    }

    #[test]
    fn a_menu_partition_of_its_own_may_use_a_fixed_folder_loader() {
        let sectors = 1024 * MIB;
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let a = add(
            &mut d,
            sectors,
            &mut [system("ubuntu", "Ubuntu")],
            None,
            None,
            false,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(a.menu, vec!["Ubuntu"]);
        assert_eq!(
            fat_file(&mut d, 1, "EFI/BOOT/BOOTX64.EFI").unwrap(),
            "shim-ubuntu"
        );
        assert!(
            fat_file(&mut d, 1, "EFI/ubuntu/grub.cfg")
                .unwrap()
                .contains("gpt2")
        );
        assert!(fat_file(&mut d, 1, "boot/grub/grub.cfg").is_some());
        // Added later: the same loader, the menu rewritten everywhere.
        let a = add(
            &mut d,
            sectors,
            &mut [system("debian", "Debian")],
            None,
            None,
            false,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(a.menu, vec!["Ubuntu", "Debian"]);
        assert!(
            fat_file(&mut d, 1, "EFI/ubuntu/grub.cfg")
                .unwrap()
                .contains("gpt4")
        );
    }

    #[test]
    fn refuses_when_it_does_not_fit_or_the_drive_is_mbr() {
        let sectors = 300 * MIB;
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let mut systems = vec![
            system("fedora", "A"),
            system("fedora", "B"),
            system("fedora", "C"),
        ];
        let e = add(
            &mut d,
            sectors,
            &mut systems,
            None,
            None,
            false,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("not enough free space"), "{e}");
        assert!(d.get_ref().iter().all(|&b| b == 0), "nothing written");

        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        d.get_mut()[446 + 4] = 0x07;
        d.get_mut()[510] = 0x55;
        d.get_mut()[511] = 0xaa;
        let e = add(
            &mut d,
            sectors,
            &mut [system("fedora", "A")],
            None,
            None,
            false,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(e.to_string().contains("MBR"), "{e}");
    }

    /// A drive holding `existing` (an OS), with room after it.
    fn drive_with(existing: &str, sectors: u64) -> Cursor<Vec<u8>> {
        let mut d = Cursor::new(vec![0u8; (sectors * 512) as usize]);
        let src = image(existing).into_inner();
        d.get_mut()[..src.len()].copy_from_slice(&src);
        d
    }

    fn add_one(d: &mut Cursor<Vec<u8>>, sectors: u64, vendor: &str, name: &str) -> Result<Added> {
        add(
            d,
            sectors,
            &mut [system(vendor, name)],
            None,
            None,
            false,
            &mut |_, _| {},
        )
    }

    #[test]
    fn a_fixed_folder_loader_is_the_menu_where_its_folder_is_free() {
        // Debian on the drive, Ubuntu added: Ubuntu's GRUB reads \EFI\ubuntu\, which is free.
        let sectors = 1024 * MIB;
        let mut d = drive_with("debian", sectors);
        let a = add_one(&mut d, sectors, "ubuntu", "Ubuntu").unwrap();
        assert_eq!(a.menu, vec!["Debian", "Ubuntu"]);
        assert_eq!(
            fat_file(&mut d, 1, "EFI/BOOT/BOOTX64.EFI").unwrap(),
            "shim-ubuntu"
        );
        assert!(
            fat_file(&mut d, 1, "EFI/ubuntu/grub.cfg")
                .unwrap()
                .contains(MENU_HEADER)
        );
        assert!(
            fat_file(&mut d, 1, ".disk/info").is_none(),
            "not on another OS's partition"
        );
        // Added to again: the installed loader and its folder are reused.
        let a = add_one(&mut d, sectors, "ubuntu", "Ubuntu 2").unwrap();
        assert_eq!(a.menu, vec!["Debian", "Ubuntu", "Ubuntu 2"]);
        assert!(
            fat_file(&mut d, 1, "EFI/ubuntu/grub.cfg")
                .unwrap()
                .contains("Ubuntu 2")
        );
    }

    #[test]
    fn a_fixed_folder_another_system_uses_is_refused() {
        // Ubuntu on the drive, Ubuntu added: \EFI\ubuntu\ is the existing OS's.
        let sectors = 1024 * MIB;
        let mut d = drive_with("ubuntu", sectors);
        let before = d.get_ref().clone();
        let e = add_one(&mut d, sectors, "ubuntu", "U").unwrap_err();
        assert!(e.to_string().contains("Fedora"), "{e}");
        assert!(*d.get_ref() == before, "nothing written");

        // With Fedora's loader fetched by the app, it is the menu instead.
        let fedora = Loader {
            shim: b"shim-fedora".to_vec(),
            grub: b"grub-fedora".to_vec(),
            mm: None,
            fixed_folder: None,
        };
        let a = add(
            &mut d,
            sectors,
            &mut [system("ubuntu", "U")],
            None,
            Some(fedora),
            false,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(a.menu, vec!["Ubuntu", "U"]);
        assert_eq!(
            fat_file(&mut d, 1, "EFI/BOOT/BOOTX64.EFI").unwrap(),
            "shim-fedora"
        );
        let cfg = fat_file(&mut d, 1, "EFI/hitch/grub.cfg").unwrap();
        assert!(
            cfg.contains("starting U from") && cfg.contains("gpt3"),
            "{cfg}"
        );
        assert!(
            !fat_file(&mut d, 1, "EFI/ubuntu/grub.cfg")
                .unwrap()
                .contains(MENU_HEADER),
            "the other OS's folder is left alone"
        );
    }

    #[test]
    fn menu_names_carry_no_grub_syntax() {
        assert_eq!(
            menu_name("Ubuntu 26.04 'x'; reboot"),
            "Ubuntu 26.04 x reboot"
        );
        assert_eq!(menu_name("$(evil)"), "(evil)");
        assert_eq!(menu_name("''"), "System");
    }
}
