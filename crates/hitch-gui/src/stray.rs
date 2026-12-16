//! An AppImage copy of Hitch left in the home folder by `install.sh` while this one runs from a
//! package (deb, rpm, pacman). Both menu entries are called `hitch-os.desktop`, and the one in
//! `~/.local/share/applications` wins, so the app menu would keep starting the AppImage.

use std::path::{Path, PathBuf};

/// The files `install.sh` made: the AppImage, its menu entry, and its icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrayAppImage {
    pub exe: PathBuf,
    pub desktop: PathBuf,
    pub icon: Option<PathBuf>,
}

/// The menu entry's program (`Exec=`, without arguments).
fn exec_of(desktop: &str) -> Option<PathBuf> {
    let line = desktop.lines().find_map(|l| l.strip_prefix("Exec="))?;
    let prog = line.split_whitespace().next()?;
    Some(PathBuf::from(prog.trim_matches('"')))
}

/// An AppImage (type 2): an ELF file with `AI\x02` at byte 8.
fn is_appimage(head: &[u8]) -> bool {
    head.len() >= 11 && head.starts_with(b"\x7fELF") && &head[8..11] == b"AI\x02"
}

/// Looks for the copy in `home`. `packaged` is whether this Hitch runs from a package (not an
/// AppImage itself). `read` gives a file's first bytes, or its text for the menu entry.
pub fn find_in(
    home: &Path,
    packaged: bool,
    read: impl Fn(&Path) -> Option<Vec<u8>>,
) -> Option<StrayAppImage> {
    if !packaged {
        return None;
    }
    let desktop = home.join(".local/share/applications/hitch-os.desktop");
    let text = String::from_utf8(read(&desktop)?).ok()?;
    let exe = exec_of(&text)?;
    // Only the AppImage install.sh puts there, never a program somewhere else.
    if !exe.starts_with(home.join(".local/bin")) || !is_appimage(&read(&exe)?) {
        return None;
    }
    let icon = home.join(".local/share/icons/hicolor/scalable/apps/hitch-os.svg");
    let icon = read(&icon).is_some().then_some(icon);
    Some(StrayAppImage { exe, desktop, icon })
}

/// This PC's copy, if there is one.
pub fn find() -> Option<StrayAppImage> {
    if !cfg!(target_os = "linux") || std::env::var_os("APPIMAGE").is_some() {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    find_in(&home, true, |p| {
        use std::io::Read;
        let mut f = std::fs::File::open(p).ok()?;
        let mut buf = Vec::new();
        // The menu entry whole; of the AppImage only its header.
        f.by_ref().take(64 * 1024).read_to_end(&mut buf).ok()?;
        Some(buf)
    })
}

/// Removes the copy's files; the package's own menu entry shows again.
pub fn remove(s: &StrayAppImage) -> Result<(), String> {
    for p in [Some(&s.exe), Some(&s.desktop), s.icon.as_ref()]
        .into_iter()
        .flatten()
    {
        match std::fs::remove_file(p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not remove {}: {e}", p.display())),
        }
    }
    if let Some(dir) = s.desktop.parent() {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const ENTRY: &str = "[Desktop Entry]\nType=Application\nName=Hitch\nExec=/home/ada/.local/bin/hitch\nIcon=hitch-os\n";

    fn appimage() -> Vec<u8> {
        let mut h = b"\x7fELF\x02\x01\x01\x00AI\x02".to_vec();
        h.resize(64, 0);
        h
    }

    fn files(list: &[(&str, Vec<u8>)]) -> HashMap<PathBuf, Vec<u8>> {
        list.iter()
            .map(|(p, b)| (PathBuf::from(p), b.clone()))
            .collect()
    }

    #[test]
    fn install_sh_s_appimage_is_found_when_running_from_a_package() {
        let fs = files(&[
            (
                "/home/ada/.local/share/applications/hitch-os.desktop",
                ENTRY.into(),
            ),
            ("/home/ada/.local/bin/hitch", appimage()),
            (
                "/home/ada/.local/share/icons/hicolor/scalable/apps/hitch-os.svg",
                b"<svg/>".to_vec(),
            ),
        ]);
        let home = Path::new("/home/ada");
        let found = find_in(home, true, |p| fs.get(p).cloned()).unwrap();
        assert_eq!(found.exe, Path::new("/home/ada/.local/bin/hitch"));
        assert!(found.icon.is_some());
        // Running as the AppImage itself: nothing to offer.
        assert!(find_in(home, false, |p| fs.get(p).cloned()).is_none());
    }

    #[test]
    fn anything_but_an_appimage_in_local_bin_is_left_alone() {
        let home = Path::new("/home/ada");
        // A menu entry pointing elsewhere (someone's own build).
        let elsewhere = files(&[
            (
                "/home/ada/.local/share/applications/hitch-os.desktop",
                ENTRY
                    .replace("/home/ada/.local/bin/hitch", "/opt/hitch/hitch-os")
                    .into(),
            ),
            ("/opt/hitch/hitch-os", appimage()),
        ]);
        assert!(find_in(home, true, |p| elsewhere.get(p).cloned()).is_none());
        // A plain program, not an AppImage.
        let plain = files(&[
            (
                "/home/ada/.local/share/applications/hitch-os.desktop",
                ENTRY.into(),
            ),
            (
                "/home/ada/.local/bin/hitch",
                b"\x7fELF\x02\x01\x01\x00\x00\x00\x00".to_vec(),
            ),
        ]);
        assert!(find_in(home, true, |p| plain.get(p).cloned()).is_none());
        // The entry without its program.
        let gone = files(&[(
            "/home/ada/.local/share/applications/hitch-os.desktop",
            ENTRY.into(),
        )]);
        assert!(find_in(home, true, |p| gone.get(p).cloned()).is_none());
    }
}
