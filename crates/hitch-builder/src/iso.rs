//! Reading an ISO 9660 image without mounting it (rootless builds): directories, files,
//! Rock Ridge long names, files of several extents. Only what casper ISOs need; written from
//! ECMA-119 and the SUSP/RRIP specifications.

use anyhow::{Context, Result, anyhow, bail};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const SECTOR: u64 = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    /// (byte offset in the image, length) of each extent, in order.
    pub extents: Vec<(u64, u64)>,
}

impl Entry {
    pub fn size(&self) -> u64 {
        self.extents.iter().map(|e| e.1).sum()
    }

    /// Where the file starts in the image, when it is stored in one piece.
    pub fn offset(&self) -> Option<u64> {
        match self.extents.as_slice() {
            [(at, _)] => Some(*at),
            _ => None,
        }
    }
}

/// A squashfs file inside the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// Its path in the image, e.g. `casper/minimal.squashfs`.
    pub path: String,
    /// Where it starts in the image; `None` when it is stored in pieces.
    pub offset: Option<u64>,
    pub size: u64,
}

pub struct Iso<R = File> {
    r: R,
    root: Entry,
    /// Bytes to skip at the start of each System Use area (from the root's SP entry).
    skip: usize,
    rock_ridge: bool,
}

impl Iso<File> {
    pub fn open(path: &Path) -> Result<Self> {
        let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        Iso::new(f).with_context(|| format!("reading {} as an ISO image", path.display()))
    }
}

impl<R: Read + Seek> Iso<R> {
    pub fn new(mut r: R) -> Result<Self> {
        let mut pvd = vec![0; SECTOR as usize];
        let mut found = false;
        for n in 16..64 {
            read_at(&mut r, n * SECTOR, &mut pvd)?;
            if &pvd[1..6] != b"CD001" {
                bail!("no ISO 9660 volume descriptor");
            }
            match pvd[0] {
                1 => {
                    found = true;
                    break;
                }
                255 => break,
                _ => {}
            }
        }
        if !found {
            bail!("no primary volume descriptor");
        }
        let rec = &pvd[156..190];
        let root = Entry {
            name: String::new(),
            is_dir: true,
            extents: vec![(le32(rec, 2) as u64 * SECTOR, le32(rec, 10) as u64)],
        };
        let mut iso = Iso {
            r,
            root,
            skip: 0,
            rock_ridge: false,
        };
        // The root's "." record says whether SUSP / Rock Ridge are in use.
        let first = iso.raw_records(&iso.root.clone())?.into_iter().next();
        if let Some(rec) = first {
            let su = system_use(&rec);
            if su.len() >= 7 && &su[0..2] == b"SP" && su[4..6] == [0xBE, 0xEF] {
                iso.skip = su[6] as usize;
                let entries = iso.susp(&rec, 0)?;
                iso.rock_ridge = entries
                    .iter()
                    .any(|(sig, _)| matches!(sig, b"ER" | b"RR" | b"NM" | b"PX"));
            }
        }
        if !iso.rock_ridge {
            // Look one level down too: the ER entry is optional in older images.
            for rec in iso
                .raw_records(&iso.root.clone())?
                .into_iter()
                .skip(2)
                .take(4)
            {
                if iso
                    .susp(&rec, iso.skip)?
                    .iter()
                    .any(|(sig, _)| matches!(sig, b"NM" | b"PX"))
                {
                    iso.rock_ridge = true;
                    break;
                }
            }
        }
        Ok(iso)
    }

    pub fn root(&self) -> &Entry {
        &self.root
    }

    /// The entries of a directory (without "." and ".."), files of several extents joined.
    pub fn list(&mut self, dir: &Entry) -> Result<Vec<Entry>> {
        if !dir.is_dir {
            bail!("{} is not a directory", dir.name);
        }
        let mut out: Vec<Entry> = Vec::new();
        let mut continuing = false;
        for rec in self.raw_records(dir)? {
            let name_len = rec[32] as usize;
            let id = &rec[33..33 + name_len];
            if id == [0] || id == [1] {
                continue;
            }
            let flags = rec[25];
            let extent = (le32(&rec, 2) as u64 * SECTOR, le32(&rec, 10) as u64);
            if continuing && let Some(last) = out.last_mut() {
                last.extents.push(extent);
            } else {
                let name = match self.rock_ridge {
                    true => self.rr_name(&rec)?,
                    false => None,
                }
                .unwrap_or_else(|| plain_name(id));
                out.push(Entry {
                    name,
                    is_dir: flags & 2 != 0,
                    extents: vec![extent],
                });
            }
            continuing = flags & 0x80 != 0;
        }
        Ok(out)
    }

    /// The entry at `path` ("casper/install-sources.yaml"), or `None`.
    pub fn lookup(&mut self, path: &str) -> Result<Option<Entry>> {
        let mut at = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let Some(next) = self.list(&at)?.into_iter().find(|e| e.name == part) else {
                return Ok(None);
            };
            at = next;
        }
        Ok(Some(at))
    }

    /// A small file's bytes.
    pub fn read(&mut self, file: &Entry) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(file.size() as usize);
        self.copy(file, &mut out)?;
        Ok(out)
    }

    pub fn copy(&mut self, file: &Entry, to: &mut impl Write) -> Result<()> {
        for &(at, len) in &file.extents {
            self.r.seek(SeekFrom::Start(at))?;
            let n = std::io::copy(&mut (&mut self.r).take(len), to)?;
            if n != len {
                bail!("{} is cut short in the image", file.name);
            }
        }
        Ok(())
    }

    /// Copy a directory tree out to `to` (created).
    pub fn extract(&mut self, dir: &Entry, to: &Path) -> Result<()> {
        std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
        for e in self.list(dir)? {
            if e.name.contains('/') || e.name == "." || e.name == ".." {
                bail!("unsafe name {:?} in the image", e.name);
            }
            let dest = to.join(&e.name);
            if e.is_dir {
                self.extract(&e, &dest)?;
            } else {
                let mut f =
                    File::create(&dest).with_context(|| format!("creating {}", dest.display()))?;
                self.copy(&e, &mut f)?;
            }
        }
        Ok(())
    }

    /// Copy the whole image out to `to`, except squashfs files: each is left as an empty
    /// file of the same name and returned with where it lies in the image. `path` is the
    /// folder's path inside the image ("" for the root).
    pub fn extract_except_squashfs(
        &mut self,
        dir: &Entry,
        path: &str,
        to: &Path,
    ) -> Result<Vec<Layer>> {
        std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
        let mut layers = Vec::new();
        for e in self.list(dir)? {
            if e.name.contains('/') || e.name.is_empty() || e.name == "." || e.name == ".." {
                bail!("unsafe name {:?} in the image", e.name);
            }
            let dest = to.join(&e.name);
            let inner = if path.is_empty() {
                e.name.clone()
            } else {
                format!("{path}/{}", e.name)
            };
            if e.is_dir {
                layers.extend(self.extract_except_squashfs(&e, &inner, &dest)?);
                continue;
            }
            let mut f =
                File::create(&dest).with_context(|| format!("creating {}", dest.display()))?;
            if e.name.ends_with(".squashfs") {
                layers.push(Layer {
                    path: inner,
                    offset: e.offset(),
                    size: e.size(),
                });
            } else {
                self.copy(&e, &mut f)?;
            }
        }
        Ok(layers)
    }

    fn raw_records(&mut self, dir: &Entry) -> Result<Vec<Vec<u8>>> {
        let mut data = Vec::new();
        for &(at, len) in &dir.extents {
            let mut buf = vec![0; len as usize];
            read_at(&mut self.r, at, &mut buf)?;
            data.extend(buf);
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < data.len() {
            let len = data[i] as usize;
            if len == 0 {
                // Records never cross a sector: go on at the next one.
                i = (i / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            if len < 34 || i + len > data.len() || 33 + data[i + 32] as usize > len {
                bail!("bad directory record in the image");
            }
            out.push(data[i..i + len].to_vec());
            i += len;
        }
        Ok(out)
    }

    /// SUSP entries of a record, following continuation areas.
    fn susp(&mut self, rec: &[u8], skip: usize) -> Result<Vec<([u8; 2], Vec<u8>)>> {
        let mut out = Vec::new();
        let su = system_use(rec);
        let mut area = su.get(skip..).unwrap_or_default().to_vec();
        for _ in 0..16 {
            let mut next = None;
            let mut i = 0;
            while i + 4 <= area.len() {
                let sig = [area[i], area[i + 1]];
                let len = area[i + 2] as usize;
                if len < 4 || i + len > area.len() {
                    break;
                }
                let data = area[i + 4..i + len].to_vec();
                match &sig {
                    b"ST" => break,
                    b"CE" if data.len() >= 24 => {
                        next = Some((
                            le32(&data, 0) as u64 * SECTOR + le32(&data, 8) as u64,
                            le32(&data, 16) as usize,
                        ));
                    }
                    _ => out.push((sig, data)),
                }
                i += len;
            }
            let Some((at, len)) = next else {
                return Ok(out);
            };
            area = vec![0; len];
            read_at(&mut self.r, at, &mut area)?;
        }
        Err(anyhow!("too many SUSP continuation areas"))
    }

    fn rr_name(&mut self, rec: &[u8]) -> Result<Option<String>> {
        let mut name = Vec::new();
        let mut any = false;
        for (sig, data) in self.susp(rec, self.skip)? {
            if &sig == b"NM" && !data.is_empty() {
                any = true;
                // Flags: 2 = ".", 4 = "..": not names of real entries.
                if data[0] & 6 != 0 {
                    return Ok(None);
                }
                name.extend_from_slice(&data[1..]);
            }
        }
        Ok(any.then(|| String::from_utf8_lossy(&name).into_owned()))
    }
}

/// An ISO 9660 name without Rock Ridge: "README.TXT;1" -> "readme.txt".
fn plain_name(id: &[u8]) -> String {
    let s = String::from_utf8_lossy(id);
    let s = s.split(';').next().unwrap_or_default();
    s.strip_suffix('.').unwrap_or(s).to_lowercase()
}

fn system_use(rec: &[u8]) -> &[u8] {
    let name_len = rec[32] as usize;
    let start = 33 + name_len + (1 - name_len % 2);
    rec.get(start..).unwrap_or_default()
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn read_at(r: &mut (impl Read + Seek), at: u64, buf: &mut [u8]) -> Result<()> {
    r.seek(SeekFrom::Start(at))?;
    r.read_exact(buf).context("the image ends early")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// A tiny ISO built by hand: Rock Ridge names (one in a continuation area), a
    /// subdirectory, a file of two extents and a directory longer than a sector.
    pub struct Builder {
        img: Vec<u8>,
        next: u32,
    }

    pub enum Node {
        File(&'static str, Vec<u8>),
        /// A file stored as two extents (the two halves).
        Split(&'static str, Vec<u8>),
        Dir(&'static str, Vec<Node>),
    }

    fn both32(v: u32) -> [u8; 8] {
        let mut b = [0; 8];
        b[..4].copy_from_slice(&v.to_le_bytes());
        b[4..].copy_from_slice(&v.to_be_bytes());
        b
    }

    fn record(id: &[u8], lba: u32, len: u32, flags: u8, su: &[u8]) -> Vec<u8> {
        let pad = 1 - id.len() % 2;
        let total = 33 + id.len() + pad + su.len();
        let mut r = vec![0u8; total];
        r[0] = total as u8;
        r[2..10].copy_from_slice(&both32(lba));
        r[10..18].copy_from_slice(&both32(len));
        r[25] = flags;
        r[28..32].copy_from_slice(&[1, 0, 0, 1]);
        r[32] = id.len() as u8;
        r[33..33 + id.len()].copy_from_slice(id);
        r[33 + id.len() + pad..].copy_from_slice(su);
        r
    }

    fn nm(name: &[u8]) -> Vec<u8> {
        let mut e = vec![b'N', b'M', 5 + name.len() as u8, 1, 0];
        e.extend_from_slice(name);
        e
    }

    impl Builder {
        fn alloc(&mut self, bytes: usize) -> u32 {
            let lba = self.next;
            self.next += (bytes as u32).div_ceil(SECTOR as u32).max(1);
            let end = self.next as usize * SECTOR as usize;
            if self.img.len() < end {
                self.img.resize(end, 0);
            }
            lba
        }

        fn put(&mut self, lba: u32, data: &[u8]) {
            let at = lba as usize * SECTOR as usize;
            self.img[at..at + data.len()].copy_from_slice(data);
        }

        /// Lays out a directory; returns (lba, length).
        fn dir(&mut self, nodes: &[Node], parent: Option<(u32, u32)>, root: bool) -> (u32, u32) {
            // Children first, so their places are known.
            let mut recs: Vec<Vec<u8>> = Vec::new();
            let mut children = Vec::new();
            for (i, n) in nodes.iter().enumerate() {
                let short = format!("F{i}");
                match n {
                    Node::File(name, data) => {
                        let lba = self.alloc(data.len());
                        self.put(lba, data);
                        children.push((short, *name, vec![(lba, data.len() as u32)], 0u8));
                    }
                    Node::Split(name, data) => {
                        let (a, b) = data.split_at(data.len() / 2);
                        // Whole sectors in all but the last extent.
                        assert_eq!(a.len() % SECTOR as usize, 0);
                        let la = self.alloc(a.len());
                        self.put(la, a);
                        let lb = self.alloc(b.len());
                        self.put(lb, b);
                        children.push((
                            short,
                            *name,
                            vec![(la, a.len() as u32), (lb, b.len() as u32)],
                            0,
                        ));
                    }
                    Node::Dir(..) => children.push((short, "", vec![], 2)),
                }
            }
            // Directory size: enough sectors for every record.
            let mut size = 0usize;
            let est = |name: &str| 33 + 4 + 2 + 5 + name.len() + 40;
            size += 2 * 120;
            for n in nodes {
                size += match n {
                    Node::File(name, _) | Node::Dir(name, _) => est(name),
                    Node::Split(name, _) => 2 * est(name),
                };
            }
            let sectors = size.div_ceil(SECTOR as usize).max(1) + 1;
            let me = self.alloc(sectors * SECTOR as usize);
            let me_len = (sectors * SECTOR as usize) as u32;
            for (i, n) in nodes.iter().enumerate() {
                if let Node::Dir(_, kids) = n {
                    let (l, len) = self.dir(kids, Some((me, me_len)), false);
                    children[i].2 = vec![(l, len)];
                }
            }
            let parent = parent.unwrap_or((me, me_len));
            let mut dot_su = Vec::new();
            if root {
                dot_su.extend_from_slice(&[b'S', b'P', 7, 1, 0xBE, 0xEF, 0]);
                dot_su.extend_from_slice(&[b'E', b'R', 8, 1, 0, 0, 0, 1]);
            }
            recs.push(record(&[0], me, me_len, 2, &dot_su));
            recs.push(record(&[1], parent.0, parent.1, 2, &[]));
            for (i, (short, name, extents, flags)) in children.into_iter().enumerate() {
                let name = match &nodes[i] {
                    Node::Dir(n, _) => *n,
                    _ => name,
                };
                let su = if name.len() > 30 {
                    // Long names go to a continuation area.
                    let area = nm(name.as_bytes());
                    let lba = self.alloc(area.len());
                    self.put(lba, &area);
                    let mut ce = vec![b'C', b'E', 28, 1];
                    ce.extend_from_slice(&both32(lba));
                    ce.extend_from_slice(&both32(0));
                    ce.extend_from_slice(&both32(area.len() as u32));
                    ce
                } else {
                    nm(name.as_bytes())
                };
                let n = extents.len();
                for (k, (lba, len)) in extents.into_iter().enumerate() {
                    let more = if k + 1 < n { 0x80 } else { 0 };
                    recs.push(record(short.as_bytes(), lba, len, flags | more, &su));
                }
            }
            // Records never cross a sector boundary.
            let mut data = Vec::new();
            for r in recs {
                let used = data.len() % SECTOR as usize;
                if used + r.len() > SECTOR as usize {
                    data.resize(data.len() + SECTOR as usize - used, 0);
                }
                data.extend(r);
            }
            assert!(data.len() <= me_len as usize);
            self.put(me, &data);
            (me, me_len)
        }

        pub fn build(nodes: &[Node]) -> Vec<u8> {
            let mut b = Builder {
                img: vec![0; 19 * SECTOR as usize],
                next: 19,
            };
            let (lba, len) = b.dir(nodes, None, true);
            let mut pvd = vec![0u8; SECTOR as usize];
            pvd[0] = 1;
            pvd[1..6].copy_from_slice(b"CD001");
            pvd[6] = 1;
            pvd[156..190].copy_from_slice(&record(&[0], lba, len, 2, &[]));
            b.put(16, &pvd);
            let mut end = vec![0u8; SECTOR as usize];
            end[0] = 255;
            end[1..6].copy_from_slice(b"CD001");
            b.put(17, &end);
            b.img
        }
    }

    pub fn sample() -> Vec<u8> {
        let many: Vec<Node> = (0..60)
            .map(|i| {
                Node::File(
                    Box::leak(format!("pkg-{i:02}.deb").into_boxed_str()),
                    vec![i],
                )
            })
            .collect();
        Builder::build(&[
            Node::Dir(
                ".disk",
                vec![Node::File(
                    "info",
                    b"Ubuntu 26.04 LTS \"Resolute\" - Release amd64".to_vec(),
                )],
            ),
            Node::Dir(
                "casper",
                vec![
                    Node::File("install-sources.yaml", b"- id: minimal\n".to_vec()),
                    Node::Split(
                        "minimal.standard.live.squashfs-with-a-long-name",
                        (0..2 * SECTOR as usize).map(|i| (i % 251) as u8).collect(),
                    ),
                ],
            ),
            Node::Dir("pool", many),
        ])
    }

    #[test]
    fn reads_names_files_and_split_files() {
        let mut iso = Iso::new(Cursor::new(sample())).unwrap();
        assert!(iso.rock_ridge);
        let names: Vec<String> = iso
            .list(&iso.root().clone())
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, [".disk", "casper", "pool"]);
        let info = iso.lookup(".disk/info").unwrap().unwrap();
        assert!(
            String::from_utf8(iso.read(&info).unwrap())
                .unwrap()
                .starts_with("Ubuntu 26.04")
        );
        let big = iso
            .lookup("casper/minimal.standard.live.squashfs-with-a-long-name")
            .unwrap()
            .unwrap();
        assert_eq!(big.extents.len(), 2);
        assert_eq!(big.offset(), None);
        let data = iso.read(&big).unwrap();
        assert_eq!(data.len(), 2 * SECTOR as usize);
        assert!(data.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
        let yaml = iso.lookup("casper/install-sources.yaml").unwrap().unwrap();
        assert!(yaml.offset().is_some());
        // A directory over several sectors.
        let pool = iso.lookup("pool").unwrap().unwrap();
        let pkgs = iso.list(&pool).unwrap();
        assert_eq!(pkgs.len(), 60);
        assert_eq!(pkgs[59].name, "pkg-59.deb");
        assert!(iso.lookup("casper/nothing").unwrap().is_none());
    }

    #[test]
    fn extracts_a_tree() {
        let mut iso = Iso::new(Cursor::new(sample())).unwrap();
        let dir = std::env::temp_dir().join(format!("hitch-iso-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pool = iso.lookup("pool").unwrap().unwrap();
        iso.extract(&pool, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join("pkg-07.deb")).unwrap(), [7]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 60);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extracts_all_but_the_layers() {
        let mut iso = Iso::new(Cursor::new(sample())).unwrap();
        let dir = std::env::temp_dir().join(format!("hitch-iso-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = iso.root().clone();
        let layers = iso.extract_except_squashfs(&root, "", &dir).unwrap();
        assert_eq!(
            std::fs::read(dir.join("casper/install-sources.yaml")).unwrap(),
            b"- id: minimal\n"
        );
        assert_eq!(std::fs::read(dir.join("pool/pkg-07.deb")).unwrap(), [7]);
        // The layer is listed but not copied (two extents here: no single offset).
        let name = "minimal.standard.live.squashfs-with-a-long-name";
        assert!(
            layers.is_empty(),
            "{layers:?}: the name does not end in .squashfs"
        );
        assert_eq!(
            std::fs::metadata(dir.join("casper").join(name))
                .unwrap()
                .len(),
            2 * SECTOR
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let img = Builder::build(&[Node::Dir(
            "casper",
            vec![
                Node::File("filesystem.squashfs", b"hsqs-data".to_vec()),
                Node::Split(
                    "split.squashfs",
                    (0..2 * SECTOR as usize).map(|i| i as u8).collect(),
                ),
            ],
        )]);
        let mut iso = Iso::new(Cursor::new(img)).unwrap();
        let root = iso.root().clone();
        let layers = iso.extract_except_squashfs(&root, "", &dir).unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].path, "casper/filesystem.squashfs");
        assert_eq!(layers[0].size, 9);
        let at = layers[0].offset.unwrap() as usize;
        assert_eq!(&iso.r.get_ref()[at..at + 4], b"hsqs");
        assert_eq!(layers[1].offset, None);
        assert_eq!(
            std::fs::metadata(dir.join("casper/filesystem.squashfs"))
                .unwrap()
                .len(),
            0
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_what_is_not_an_iso() {
        assert!(Iso::new(Cursor::new(vec![0u8; 64 * 2048])).is_err());
        assert!(Iso::new(Cursor::new(vec![0u8; 100])).is_err());
    }
}

/// `HITCH_TEST_ISO=/path/ubuntu.iso cargo test -p hitch-builder -- --ignored real_iso`
#[cfg(test)]
#[test]
#[ignore]
fn real_iso() {
    let path = std::env::var("HITCH_TEST_ISO").expect("HITCH_TEST_ISO");
    let mut iso = Iso::open(Path::new(&path)).unwrap();
    assert!(iso.rock_ridge);
    let name = iso
        .list(&iso.root().clone())
        .unwrap()
        .into_iter()
        .find(|e| e.is_dir && e.name.starts_with("casper"))
        .expect("casper dir")
        .name;
    let casper = iso.lookup(&name).unwrap().unwrap();
    for e in iso.list(&casper).unwrap() {
        println!("{:>12} {:?} {}", e.size(), e.offset(), e.name);
    }
    let info = iso.lookup(".disk/info").unwrap().expect(".disk/info");
    println!("{}", String::from_utf8_lossy(&iso.read(&info).unwrap()));
    // Each squashfs starts with its magic, "hsqs".
    for e in iso.list(&casper).unwrap() {
        if e.name.ends_with(".squashfs") {
            let mut head = Vec::new();
            iso.copy(
                &Entry {
                    extents: vec![(e.extents[0].0, 4)],
                    ..e.clone()
                },
                &mut head,
            )
            .unwrap();
            assert_eq!(head, b"hsqs", "{}", e.name);
        }
    }
    let pool = iso.lookup("pool/main").unwrap().expect("pool/main");
    println!("pool/main: {} entries", iso.list(&pool).unwrap().len());
}
