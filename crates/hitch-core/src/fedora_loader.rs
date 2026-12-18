//! Fedora's signed boot loader (shim + GRUB), fetched from Fedora's own repositories and
//! checked here, for a drive's start menu when no system on it brings a loader that can be
//! the menu (see `hitch-helper add --fallback-loader`). Fedora's GRUB reads its grub.cfg from
//! the folder it was started from, so it can be the menu in any EFI partition.
//!
//! Nothing is trusted from the mirror: each package's header must carry an OpenPGP signature
//! by Fedora's release key (kept in `assets/keys/`), and that header's payload digest must match
//! the payload. The listing that names the packages is only a hint.

use sha2::{Digest, Sha256};

/// Fedora's master; any mirror would do, as the packages are checked by their signatures.
pub const MIRROR: &str = "https://dl.fedoraproject.org/pub/fedora/linux";

/// Releases whose keys Hitch carries, newest first. Fingerprints (from fedoraproject.org and
/// from Fedora 44's own `/etc/pki/rpm-gpg`, 2026-12-19):
/// 45: 4F50 A611 4CD5 C697 6A7F  1179 655A 4B02 F577 861E;
/// 44: 36F6 12DC F27F 7D1A 48A8  35E4 DBFC F71C 6D9F 90A6.
pub const RELEASES: &[(&str, &str)] = &[
    ("45", include_str!("../../../assets/keys/fedora-45.asc")),
    ("44", include_str!("../../../assets/keys/fedora-44.asc")),
];

/// A package and the files Hitch takes from it (path under the package's EFI root, name in the
/// loader folder). The EFI root is `/boot/efi/` (Fedora 44) or `/usr/lib/efi/<package>/<version>/`
/// (Fedora 45, where the files are hard links and only one entry carries the data).
#[derive(Debug, Clone, Copy)]
pub struct Package {
    pub name: &'static str,
    pub files: &'static [(&'static str, &'static str)],
}

pub const SHIM: Package = Package {
    name: "shim-x64",
    files: &[
        ("EFI/fedora/shimx64.efi", "shimx64.efi"),
        ("EFI/fedora/mmx64.efi", "mmx64.efi"),
    ],
};

pub const GRUB: Package = Package {
    name: "grub2-efi-x64",
    files: &[("EFI/fedora/grubx64.efi", "grubx64.efi")],
};

pub const PACKAGES: [Package; 2] = [SHIM, GRUB];

/// Largest package or unpacked file accepted.
const MAX_BYTES: usize = 64 << 20;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoaderError {
    #[error("{0}: not a package Hitch can read ({1})")]
    Malformed(String, &'static str),
    #[error("{0} is not signed by Fedora {1}'s key")]
    NotSigned(String, String),
    #[error("{0}: its contents do not match its signed header")]
    Digest(String),
    #[error("{0} is not {1}")]
    WrongPackage(String, String),
    #[error("{0} has no {1}")]
    Missing(String, String),
}

/// Folders that list `package`, preferred first: the release's updates, then the release itself.
pub fn listing_urls(release: &str, package: &Package) -> [String; 2] {
    let letter = &package.name[..1];
    [
        format!("{MIRROR}/updates/{release}/Everything/x86_64/Packages/{letter}/"),
        format!("{MIRROR}/releases/{release}/Everything/x86_64/os/Packages/{letter}/"),
    ]
}

/// The newest `<name>-<version>-<release>.x86_64.rpm` an HTML folder listing links to.
pub fn newest_in_listing(html: &str, name: &str) -> Option<String> {
    let mut best: Option<(String, String)> = None;
    for part in html.split("href=\"").skip(1) {
        let Some(file) = part.split('"').next() else {
            continue;
        };
        let Some(evr) = file
            .strip_prefix(name)
            .and_then(|r| r.strip_prefix('-'))
            .and_then(|r| r.strip_suffix(".x86_64.rpm"))
        else {
            continue;
        };
        // "<name>-<digit>...": not a longer package name such as shim-x64-debuginfo.
        if !evr.starts_with(|c: char| c.is_ascii_digit())
            || !file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-+~^".contains(c))
        {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|(b, _)| evr_cmp(evr, b) == std::cmp::Ordering::Greater)
        {
            best = Some((evr.to_string(), file.to_string()));
        }
    }
    best.map(|(_, f)| f)
}

/// Compare "version-release" strings as rpm does: versions first, then releases.
pub fn evr_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let split = |s: &str| -> (String, String) {
        match s.rsplit_once('-') {
            Some((v, r)) => (v.into(), r.into()),
            None => (s.into(), String::new()),
        }
    };
    let ((va, ra), (vb, rb)) = (split(a), split(b));
    rpmvercmp(&va, &vb).then_with(|| rpmvercmp(&ra, &rb))
}

/// rpm's version comparison (alphanumeric segments; `~` sorts before anything, `^` after the
/// end), used on "version-release".
pub fn rpmvercmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        let skip = |s: &[u8]| -> usize {
            s.iter()
                .take_while(|c| !c.is_ascii_alphanumeric() && **c != b'~' && **c != b'^')
                .count()
        };
        a = &a[skip(a)..];
        b = &b[skip(b)..];
        match (a.first(), b.first()) {
            (Some(b'~'), Some(b'~')) => {
                a = &a[1..];
                b = &b[1..];
                continue;
            }
            (Some(b'~'), _) => return Less,
            (_, Some(b'~')) => return Greater,
            (Some(b'^'), Some(b'^')) => {
                a = &a[1..];
                b = &b[1..];
                continue;
            }
            (Some(b'^'), None) => return Greater,
            (None, Some(b'^')) => return Less,
            (Some(b'^'), _) => return Less,
            (_, Some(b'^')) => return Greater,
            (None, None) => return Equal,
            (None, _) => return Less,
            (_, None) => return Greater,
            _ => {}
        }
        let digits = a[0].is_ascii_digit();
        let take = |s: &[u8]| -> usize {
            s.iter()
                .take_while(|c| {
                    if digits {
                        c.is_ascii_digit()
                    } else {
                        c.is_ascii_alphabetic()
                    }
                })
                .count()
        };
        let (na, nb) = (take(a), take(b));
        if nb == 0 {
            // A number is newer than letters.
            return if digits { Greater } else { Less };
        }
        let (sa, sb) = (&a[..na], &b[..nb]);
        let ord = if digits {
            let trim = |s: &[u8]| -> usize { s.iter().take_while(|c| **c == b'0').count() };
            let (sa, sb) = (&sa[trim(sa)..], &sb[trim(sb)..]);
            sa.len().cmp(&sb.len()).then(sa.cmp(sb))
        } else {
            sa.cmp(sb)
        };
        if ord != Equal {
            return ord;
        }
        a = &a[na..];
        b = &b[nb..];
    }
}

/// One header structure of a package: its index entries and data store.
struct Header<'a> {
    entries: Vec<(u32, u32, usize, usize)>, // tag, type, offset, count
    store: &'a [u8],
    /// The whole header, magic to end of store (what the signature covers).
    blob: &'a [u8],
}

impl<'a> Header<'a> {
    fn parse(file: &str, b: &'a [u8], at: usize) -> Result<(Header<'a>, usize), LoaderError> {
        let bad = |why| LoaderError::Malformed(file.into(), why);
        let head = b.get(at..at + 16).ok_or(bad("cut short"))?;
        if head[..3] != [0x8e, 0xad, 0xe8] {
            return Err(bad("no header magic"));
        }
        let n = u32::from_be_bytes(head[8..12].try_into().unwrap()) as usize;
        let size = u32::from_be_bytes(head[12..16].try_into().unwrap()) as usize;
        if n > 100_000 || size > MAX_BYTES {
            return Err(bad("header too large"));
        }
        let index_end = at + 16 + n * 16;
        let end = index_end + size;
        let store = b.get(index_end..end).ok_or(bad("cut short"))?;
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let e = &b[at + 16 + i * 16..at + 32 + i * 16];
            let w = |k: usize| u32::from_be_bytes(e[k..k + 4].try_into().unwrap());
            entries.push((w(0), w(4), w(8) as usize, w(12) as usize));
        }
        Ok((
            Header {
                entries,
                store,
                blob: &b[at..end],
            },
            end,
        ))
    }

    fn find(&self, tag: u32) -> Option<(u32, usize, usize)> {
        self.entries
            .iter()
            .find(|e| e.0 == tag)
            .map(|e| (e.1, e.2, e.3))
    }

    /// A BIN (7) entry.
    fn bin(&self, tag: u32) -> Option<&'a [u8]> {
        let (ty, off, count) = self.find(tag)?;
        (ty == 7).then(|| self.store.get(off..off.checked_add(count)?))?
    }

    /// The first string of a STRING (6), STRING_ARRAY (8) or I18N (9) entry.
    fn string(&self, tag: u32) -> Option<&'a str> {
        let (ty, off, _) = self.find(tag)?;
        if !matches!(ty, 6 | 8 | 9) {
            return None;
        }
        let s = self.store.get(off..)?;
        let end = s.iter().position(|c| *c == 0)?;
        std::str::from_utf8(&s[..end]).ok()
    }

    /// The first value of an INT32 (4) entry.
    fn int32(&self, tag: u32) -> Option<u32> {
        let (ty, off, _) = self.find(tag)?;
        (ty == 4).then(|| {
            Some(u32::from_be_bytes(
                self.store.get(off..off + 4)?.try_into().ok()?,
            ))
        })?
    }
}

const SIGTAG_RSA: u32 = 268; // OpenPGP signature over the header
const TAG_NAME: u32 = 1000;
const TAG_PAYLOADFORMAT: u32 = 1124;
const TAG_PAYLOADCOMPRESSOR: u32 = 1125;
const TAG_PAYLOADDIGEST: u32 = 5092;
const TAG_PAYLOADDIGESTALGO: u32 = 5093;
const DIGEST_SHA256: u32 = 8;

/// Check `rpm` (the file `file`) is `package` signed by one of Fedora's keys Hitch carries, and
/// return the files Hitch takes from it as (loader file name, contents). `verify` is the
/// signature check (data, signature) -> Ok; [`fedora_signature`] in real use.
pub fn unpack_with(
    file: &str,
    rpm: &[u8],
    package: &Package,
    verify: impl Fn(&[u8], &[u8]) -> Result<(), String>,
) -> Result<Vec<(&'static str, Vec<u8>)>, LoaderError> {
    let bad = |why| LoaderError::Malformed(file.into(), why);
    if rpm.len() > MAX_BYTES {
        return Err(bad("too large"));
    }
    if rpm.get(..4) != Some(&[0xed, 0xab, 0xee, 0xdb]) {
        return Err(bad("no package magic"));
    }
    let (sig, end) = Header::parse(file, rpm, 96)?;
    let (header, payload_at) = Header::parse(file, rpm, end.div_ceil(8) * 8)?;
    let signature = sig.bin(SIGTAG_RSA).ok_or(bad("no signature"))?;
    verify(header.blob, signature)
        .map_err(|release| LoaderError::NotSigned(file.into(), release))?;
    // From here on the header is Fedora's own.
    if header.string(TAG_NAME) != Some(package.name) {
        return Err(LoaderError::WrongPackage(file.into(), package.name.into()));
    }
    if header.string(TAG_PAYLOADFORMAT) != Some("cpio")
        || header.int32(TAG_PAYLOADDIGESTALGO) != Some(DIGEST_SHA256)
    {
        return Err(bad("unexpected payload format"));
    }
    let want = header
        .string(TAG_PAYLOADDIGEST)
        .ok_or(bad("no payload digest"))?;
    let payload = &rpm[payload_at..];
    let got: String = Sha256::digest(payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !got.eq_ignore_ascii_case(want) {
        return Err(LoaderError::Digest(file.into()));
    }
    let cpio = match header.string(TAG_PAYLOADCOMPRESSOR) {
        Some("zstd") => {
            use std::io::Read;
            let mut out = Vec::new();
            ruzstd::decoding::StreamingDecoder::new(payload)
                .map_err(|_| bad("bad zstd payload"))?
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|_| bad("bad zstd payload"))?;
            if out.len() > MAX_BYTES {
                return Err(bad("payload too large"));
            }
            out
        }
        _ => return Err(bad("payload not zstd")),
    };
    let mut found = Vec::new();
    for (inside, name) in package.files {
        let data = cpio_file(&cpio, inside)
            .ok_or_else(|| LoaderError::Missing(file.into(), format!("/{inside}")))?;
        found.push((*name, data.to_vec()));
    }
    Ok(found)
}

/// [`unpack_with`] checking the signature against Fedora's keys.
pub fn unpack(
    file: &str,
    rpm: &[u8],
    package: &Package,
) -> Result<Vec<(&'static str, Vec<u8>)>, LoaderError> {
    unpack_with(file, rpm, package, fedora_signature)
}

/// Ok when `sig` is a valid signature over `data` by one of [`RELEASES`]' keys.
pub fn fedora_signature(data: &[u8], sig: &[u8]) -> Result<(), String> {
    use pgp::composed::{Deserializable, DetachedSignature, SignedPublicKey};
    let signature = DetachedSignature::from_bytes(sig).map_err(|e| e.to_string())?;
    for (_, key) in RELEASES {
        if let Ok((public, _)) = SignedPublicKey::from_string(key)
            && signature.verify(&public, data).is_ok()
        {
            return Ok(());
        }
    }
    let names: Vec<&str> = RELEASES.iter().map(|(r, _)| *r).collect();
    Err(names.join(" or "))
}

/// Whether `name` (as stored in the archive) is `inside` under an EFI root:
/// `./boot/efi/` or `./usr/lib/efi/<folder>/<version>/` (Fedora 45: `shim/16.1-7`).
fn under_efi_root(name: &str, inside: &str) -> bool {
    if name.strip_prefix("./boot/efi/") == Some(inside) {
        return true;
    }
    let mut parts = name
        .strip_prefix("./usr/lib/efi/")
        .unwrap_or("")
        .splitn(3, '/');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(folder), Some(version), Some(rest))
            if !folder.is_empty() && !version.is_empty() && rest == inside
    )
}

/// A regular file's contents in a "newc" cpio archive, by its path under the EFI root. Hard
/// links share one inode; the entry with the data is the one that counts.
fn cpio_file<'a>(cpio: &'a [u8], inside: &str) -> Option<&'a [u8]> {
    let mut at = 0;
    let mut linked = None; // the file is a hard link: its data comes with a later entry
    while at + 110 <= cpio.len() {
        let h = &cpio[at..at + 110];
        if &h[..6] != b"070701" && &h[..6] != b"070702" {
            return None;
        }
        let field = |i: usize| -> Option<usize> {
            usize::from_str_radix(std::str::from_utf8(&h[6 + i * 8..14 + i * 8]).ok()?, 16).ok()
        };
        let (ino, mode, size, name_len) = (field(0)?, field(1)?, field(6)?, field(11)?);
        let name_at = at + 110;
        let name = cpio.get(name_at..name_at + name_len.checked_sub(1)?)?;
        let data_at = (name_at + name_len).div_ceil(4) * 4;
        let data = cpio.get(data_at..data_at.checked_add(size)?)?;
        if name == b"TRAILER!!!" {
            return None;
        }
        if mode & 0o170000 == 0o100000 {
            if std::str::from_utf8(name).is_ok_and(|n| under_efi_root(n, inside)) {
                if size > 0 {
                    return Some(data);
                }
                linked = Some(ino);
            } else if size > 0 && linked == Some(ino) {
                return Some(data);
            }
        }
        at = (data_at + size).div_ceil(4) * 4;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::*;

    #[test]
    fn versions_compare_like_rpm() {
        for (a, b, o) in [
            ("2.12-83.fc45", "2.12-81.fc45", Greater),
            ("2.12-9.fc45", "2.12-10.fc45", Less),
            ("16.1-7", "16.1-7", Equal),
            ("16.1-7", "15.8-5", Greater),
            ("1.0~rc1-1", "1.0-1", Less),
            ("1.0^git1-1", "1.0-1", Greater),
            ("1.0a-1", "1.0-1", Greater),
            ("1.01-1", "1.1-1", Equal),
            ("1.10-1", "1.9-1", Greater),
        ] {
            assert_eq!(evr_cmp(a, b), o, "{a} vs {b}");
        }
    }

    #[test]
    fn the_newest_package_is_picked_from_a_listing() {
        let html = r#"<a href="grub2-efi-x64-2.12-81.fc45.x86_64.rpm">x</a>
            <a href="grub2-efi-x64-cdboot-2.12-90.fc45.x86_64.rpm">x</a>
            <a href="grub2-efi-x64-2.12-83.fc45.x86_64.rpm">x</a>
            <a href="grub2-efi-x64-2.12-9.fc45.x86_64.rpm">x</a>
            <a href="grub2-efi-x64-2.12-99.fc45.i686.rpm">x</a>
            <a href="grub2-efi-x64-2.12-100&quot;x.x86_64.rpm">x</a>"#;
        assert_eq!(
            newest_in_listing(html, "grub2-efi-x64").as_deref(),
            Some("grub2-efi-x64-2.12-83.fc45.x86_64.rpm")
        );
        assert_eq!(newest_in_listing(html, "shim-x64"), None);
    }

    fn cpio_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        cpio_link(out, name, mode, data, out.len() + 1);
    }

    fn cpio_link(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8], ino: usize) {
        let f = |v: usize| format!("{v:08X}");
        let mut h = String::from("070701");
        for v in [
            ino,
            mode as usize,
            0,
            0,
            1,
            0,
            data.len(),
            0,
            0,
            0,
            0,
            name.len() + 1,
            0,
        ] {
            h.push_str(&f(v));
        }
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    /// A header structure with the given (tag, type, value bytes) entries.
    fn header(entries: &[(u32, u32, Vec<u8>, u32)]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut store = Vec::new();
        for (tag, ty, value, count) in entries {
            if *ty == 4 {
                while !store.len().is_multiple_of(4) {
                    store.push(0);
                }
            }
            for w in [*tag, *ty, store.len() as u32, *count] {
                index.extend_from_slice(&w.to_be_bytes());
            }
            store.extend_from_slice(value);
        }
        let mut h = vec![0x8e, 0xad, 0xe8, 0x01, 0, 0, 0, 0];
        h.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        h.extend_from_slice(&(store.len() as u32).to_be_bytes());
        h.extend(index);
        h.extend(store);
        h
    }

    /// A package as Fedora lays it out; the "signature" is a marker the test verifier knows.
    fn package(name: &str, files: &[(&str, &[u8])], tamper: bool) -> Vec<u8> {
        let mut cpio = Vec::new();
        cpio_entry(&mut cpio, "./boot/efi/EFI", 0o040755, b"");
        for (n, d) in files {
            cpio_entry(&mut cpio, n, 0o100644, d);
        }
        cpio_entry(&mut cpio, "TRAILER!!!", 0, b"");
        signed(name, cpio, tamper)
    }

    fn signed(name: &str, cpio: Vec<u8>, tamper: bool) -> Vec<u8> {
        let payload = {
            // Stored (uncompressed) zstd blocks are fine for a test: build a raw-block frame.
            // Frame header: no content size, then a 2 MiB window.
            let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58];
            for (i, chunk) in cpio.chunks(100_000).enumerate() {
                let last = (i + 1) * 100_000 >= cpio.len();
                let bh = ((chunk.len() as u32) << 3) | u32::from(last);
                f.extend_from_slice(&bh.to_le_bytes()[..3]);
                f.extend_from_slice(chunk);
            }
            f
        };
        let digest: String = Sha256::digest(&payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let s = |v: &str| {
            let mut b = v.as_bytes().to_vec();
            b.push(0);
            b
        };
        let main = header(&[
            (TAG_NAME, 6, s(name), 1),
            (TAG_PAYLOADFORMAT, 6, s("cpio"), 1),
            (TAG_PAYLOADCOMPRESSOR, 6, s("zstd"), 1),
            (TAG_PAYLOADDIGEST, 8, s(&digest), 1),
            (TAG_PAYLOADDIGESTALGO, 4, 8u32.to_be_bytes().to_vec(), 1),
        ]);
        let mark: Vec<u8> = Sha256::digest(&main).to_vec();
        let sig = header(&[(SIGTAG_RSA, 7, mark, 32)]);
        let mut rpm = vec![0xed, 0xab, 0xee, 0xdb];
        rpm.resize(96, 0);
        rpm.extend(sig);
        while !rpm.len().is_multiple_of(8) {
            rpm.push(0);
        }
        rpm.extend(main);
        rpm.extend(payload);
        if tamper {
            let n = rpm.len();
            rpm[n - 3] ^= 1;
        }
        rpm
    }

    fn marker(data: &[u8], sig: &[u8]) -> Result<(), String> {
        (Sha256::digest(data).as_slice() == sig)
            .then_some(())
            .ok_or_else(|| "45".to_string())
    }

    #[test]
    fn a_signed_package_gives_its_loader_files() {
        let rpm = package(
            "shim-x64",
            &[
                ("./boot/efi/EFI/fedora/shimx64.efi", b"SHIM"),
                ("./boot/efi/EFI/fedora/mmx64.efi", b"MOKMANAGER"),
                ("./boot/efi/EFI/BOOT/BOOTX64.EFI", b"OTHER"),
            ],
            false,
        );
        let files = unpack_with("shim.rpm", &rpm, &SHIM, marker).unwrap();
        assert_eq!(
            files,
            vec![
                ("shimx64.efi", b"SHIM".to_vec()),
                ("mmx64.efi", b"MOKMANAGER".to_vec())
            ]
        );
    }

    /// Fedora 45: files under /usr/lib/efi/<package>/<version>/, shim as three hard links with
    /// the data on the last one in the archive.
    #[test]
    fn files_under_usr_lib_efi_and_hard_links() {
        let root = "./usr/lib/efi/shim-x64/16.1-7/EFI";
        let mut cpio = Vec::new();
        cpio_entry(
            &mut cpio,
            &format!("{root}/fedora/mmx64.efi"),
            0o100700,
            b"MM",
        );
        cpio_link(
            &mut cpio,
            &format!("{root}/fedora/shimx64.efi"),
            0o100700,
            b"",
            77,
        );
        cpio_link(
            &mut cpio,
            &format!("{root}/BOOT/BOOTX64.EFI"),
            0o100700,
            b"",
            77,
        );
        cpio_link(
            &mut cpio,
            &format!("{root}/fedora/shim.efi"),
            0o100700,
            b"SHIM",
            77,
        );
        // A different file elsewhere does not count.
        cpio_entry(
            &mut cpio,
            "./usr/lib/efi/shim/16.1-7/EFI/fedora/x.efi",
            0o100700,
            b"X",
        );
        cpio_entry(&mut cpio, "TRAILER!!!", 0, b"");
        let rpm = signed("shim-x64", cpio, false);
        let files = unpack_with("s.rpm", &rpm, &SHIM, marker).unwrap();
        assert_eq!(
            files,
            vec![
                ("shimx64.efi", b"SHIM".to_vec()),
                ("mmx64.efi", b"MM".to_vec())
            ]
        );
        let inside = "EFI/fedora/grubx64.efi";
        assert!(under_efi_root(
            "./usr/lib/efi/grub2/2.12-83.fc45/EFI/fedora/grubx64.efi",
            inside
        ));
        assert!(under_efi_root("./boot/efi/EFI/fedora/grubx64.efi", inside));
        assert!(!under_efi_root(
            "./usr/lib/efi/grub2/EFI/fedora/grubx64.efi",
            inside
        ));
        assert!(!under_efi_root(
            "./usr/lib/efi/grub2//EFI/fedora/grubx64.efi",
            inside
        ));
        assert!(!under_efi_root(
            "./usr/share/EFI/fedora/grubx64.efi",
            inside
        ));
    }

    #[test]
    fn unsigned_changed_or_other_packages_are_refused() {
        let files: &[(&str, &[u8])] = &[("./boot/efi/EFI/fedora/grubx64.efi", b"GRUB")];
        let good = package("grub2-efi-x64", files, false);
        assert!(unpack_with("g.rpm", &good, &GRUB, marker).is_ok());
        // Payload changed after signing.
        let changed = package("grub2-efi-x64", files, true);
        assert_eq!(
            unpack_with("g.rpm", &changed, &GRUB, marker),
            Err(LoaderError::Digest("g.rpm".into()))
        );
        // Signed by someone else.
        assert!(matches!(
            unpack_with("g.rpm", &good, &GRUB, |_, _| Err("45".into())),
            Err(LoaderError::NotSigned(..))
        ));
        // A signed package, but not the one asked for.
        assert!(matches!(
            unpack_with("g.rpm", &good, &SHIM, marker),
            Err(LoaderError::WrongPackage(..))
        ));
        // Not a package at all; cut short.
        assert!(unpack_with("x", b"hello", &GRUB, marker).is_err());
        assert!(unpack_with("x", &good[..200], &GRUB, marker).is_err());
        // Signed and whole, but without the file.
        let empty = package("grub2-efi-x64", &[], false);
        assert!(matches!(
            unpack_with("g.rpm", &empty, &GRUB, marker),
            Err(LoaderError::Missing(..))
        ));
    }

    /// Real packages from Fedora's servers in `HITCH_FEDORA_RPMS` (a folder):
    /// `cargo test -p hitch-core -- --ignored real_fedora_packages`.
    #[test]
    #[ignore]
    fn real_fedora_packages() {
        let dir = std::path::PathBuf::from(std::env::var("HITCH_FEDORA_RPMS").unwrap());
        for p in PACKAGES {
            let file = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .find(|f| newest_in_listing(&format!("href=\"{f}\""), p.name).is_some())
                .unwrap();
            let rpm = std::fs::read(dir.join(&file)).unwrap();
            let files = unpack(&file, &rpm, &p).unwrap();
            for (name, data) in &files {
                assert!(data.starts_with(b"MZ"), "{name} is an EFI program");
                println!("{file}: {name} {} bytes", data.len());
            }
            let mut bad = rpm.clone();
            let n = bad.len();
            bad[n - 100] ^= 1;
            assert_eq!(
                unpack(&file, &bad, &p),
                Err(LoaderError::Digest(file.clone()))
            );
            let mut bad = rpm;
            bad[96 + 16 + 400] ^= 1; // inside the signature header's index or store
            assert!(unpack(&file, &bad, &p).is_err());
        }
    }

    /// A real signed Fedora package is not signed by any other key: checks the real verifier
    /// refuses the marker signature.
    #[test]
    fn the_real_verifier_refuses_a_fake_signature() {
        let files: &[(&str, &[u8])] = &[("./boot/efi/EFI/fedora/grubx64.efi", b"GRUB")];
        let rpm = package("grub2-efi-x64", files, false);
        assert!(matches!(
            unpack("g.rpm", &rpm, &GRUB),
            Err(LoaderError::NotSigned(..))
        ));
        for (_, key) in RELEASES {
            use pgp::composed::{Deserializable, SignedPublicKey};
            SignedPublicKey::from_string(key).expect("Fedora key parses");
        }
    }
}
