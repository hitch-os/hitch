//! Everything the builder does to the machine goes through [`Host`]: commands and file
//! access. [`System`] is the real machine; tests use a recording fake, so the whole build
//! sequence is checked on any OS.

use anyhow::{Context, Result, bail};
use std::path::Path;

/// A command line, with optional extra environment and stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<String>,
}

impl Cmd {
    pub fn new(program: &str) -> Cmd {
        Cmd {
            program: program.to_string(),
            args: Vec::new(),
            env: Vec::new(),
            stdin: None,
        }
    }

    pub fn arg(mut self, a: impl AsRef<std::ffi::OsStr>) -> Cmd {
        self.args.push(a.as_ref().to_string_lossy().into_owned());
        self
    }

    pub fn args<I, S>(mut self, it: I) -> Cmd
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        for a in it {
            self = self.arg(a);
        }
        self
    }

    pub fn env(mut self, k: &str, v: &str) -> Cmd {
        self.env.push((k.to_string(), v.to_string()));
        self
    }

    pub fn stdin(mut self, s: impl Into<String>) -> Cmd {
        self.stdin = Some(s.into());
        self
    }

    /// The command as one line, for logs and tests.
    pub fn line(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.is_empty() || a.contains(char::is_whitespace) {
                s.push_str(&format!("'{a}'"));
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

pub trait Host {
    /// Run a command to completion; its stdout on success, an error on a non-zero exit.
    fn run(&mut self, cmd: &Cmd) -> Result<String>;
    /// Like [`run`](Self::run), but streams stdout chunks to `on_chunk` as they arrive
    /// (used for long-running commands like `dism /Apply-Image` that report percentage progress).
    fn run_with_progress(&mut self, cmd: &Cmd, on_chunk: &mut dyn FnMut(&str)) -> Result<String> {
        let out = self.run(cmd)?;
        if !out.is_empty() {
            on_chunk(&out);
        }
        Ok(out)
    }
    /// Names in a directory, sorted.
    fn read_dir(&mut self, path: &Path) -> Result<Vec<String>>;
    /// A file's text, or `None` when it does not exist.
    fn read_to_string(&mut self, path: &Path) -> Result<Option<String>>;
    /// Create or replace a file, with Unix permission bits `mode`.
    fn write_file(&mut self, path: &Path, contents: &str, mode: u32) -> Result<()>;
    fn create_dir_all(&mut self, path: &Path) -> Result<()>;
    /// Remove a file; missing is fine.
    fn remove_file(&mut self, path: &Path) -> Result<()>;
    /// Create a symlink at `link` pointing to `target` (replacing any old one).
    fn symlink(&mut self, target: &str, link: &Path) -> Result<()>;
    fn exists(&mut self, path: &Path) -> bool;
    /// Where a symlink points, or `None` when `path` is not a readable symlink.
    fn read_link(&mut self, path: &Path) -> Result<Option<String>>;
    /// The first `max` bytes of a file, or `None` when it does not exist.
    fn read_head(&mut self, path: &Path, max: usize) -> Result<Option<Vec<u8>>> {
        Ok(self.read_to_string(path)?.map(|s| {
            let mut b = s.into_bytes();
            b.truncate(max);
            b
        }))
    }
    /// Copy an ISO's files out to `to` (leaving squashfs layers as empty placeholders) and
    /// return each layer's path and byte offset in the ISO.
    fn extract_iso(&mut self, iso: &Path, to: &Path) -> Result<Vec<crate::iso::Layer>>;
    /// Format `len` bytes of `image` from `offset` as FAT32 and copy `from` into it.
    fn write_fat(
        &mut self,
        image: &Path,
        offset: u64,
        len: u64,
        label: &str,
        from: &Path,
    ) -> Result<()>;
}

/// The real machine.
#[derive(Debug, Default)]
pub struct System;

impl Host for System {
    fn run(&mut self, cmd: &Cmd) -> Result<String> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if cmd.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = c
            .spawn()
            .with_context(|| format!("starting {} (is it installed?)", cmd.program))?;
        if let Some(input) = &cmd.stdin {
            let mut pipe = child.stdin.take().expect("stdin was piped");
            pipe.write_all(input.as_bytes())?;
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = err.lines().rev().take(15).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            bail!(
                "`{}` failed ({}):\n{}",
                cmd.line(),
                out.status,
                tail.join("\n")
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn run_with_progress(&mut self, cmd: &Cmd, on_chunk: &mut dyn FnMut(&str)) -> Result<String> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if cmd.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = c
            .spawn()
            .with_context(|| format!("starting {} (is it installed?)", cmd.program))?;
        if let Some(input) = &cmd.stdin {
            let mut pipe = child.stdin.take().expect("stdin was piped");
            pipe.write_all(input.as_bytes())?;
        }
        let mut stdout = child.stdout.take().expect("stdout was piped");
        let stderr = child.stderr.take().expect("stderr was piped");
        let stderr_task = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut r = stderr;
            let _ = r.read_to_end(&mut buf);
            buf
        });
        let mut collected = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            let n = stdout.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            collected.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&chunk[..n]);
            on_chunk(&text);
        }
        let status = child.wait()?;
        let err_bytes = stderr_task.join().unwrap_or_default();
        if !status.success() {
            let err = String::from_utf8_lossy(&err_bytes);
            let mut tail: Vec<&str> = err.lines().rev().take(15).collect();
            if tail.is_empty() {
                let out_str = String::from_utf8_lossy(&collected);
                tail = out_str.lines().rev().take(15).collect();
                tail.reverse();
                bail!("`{}` failed ({}):\n{}", cmd.line(), status, tail.join("\n"));
            }
            tail.reverse();
            bail!("`{}` failed ({}):\n{}", cmd.line(), status, tail.join("\n"));
        }
        Ok(String::from_utf8_lossy(&collected).into_owned())
    }

    fn read_dir(&mut self, path: &Path) -> Result<Vec<String>> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(path).with_context(|| format!("listing {}", path.display()))? {
            v.push(e?.file_name().to_string_lossy().into_owned());
        }
        v.sort();
        Ok(v)
    }

    fn read_head(&mut self, path: &Path, max: usize) -> Result<Option<Vec<u8>>> {
        use std::io::Read;
        match std::fs::File::open(path) {
            Ok(f) => {
                let mut b = Vec::new();
                f.take(max as u64)
                    .read_to_end(&mut b)
                    .with_context(|| format!("reading {}", path.display()))?;
                Ok(Some(b))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn read_to_string(&mut self, path: &Path) -> Result<Option<String>> {
        match std::fs::read(path) {
            Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn write_file(&mut self, path: &Path, contents: &str, mode: u32) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, contents).with_context(|| format!("writing {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(())
    }

    fn create_dir_all(&mut self, path: &Path) -> Result<()> {
        std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))
    }

    fn remove_file(&mut self, path: &Path) -> Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        }
    }

    fn symlink(&mut self, target: &str, link: &Path) -> Result<()> {
        self.remove_file(link)?;
        if let Some(dir) = link.parent() {
            std::fs::create_dir_all(dir)?;
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
                .with_context(|| format!("linking {}", link.display()))
        }
        #[cfg(not(unix))]
        {
            bail!(
                "symlinks need a Linux host ({target} -> {})",
                link.display()
            )
        }
    }

    fn exists(&mut self, path: &Path) -> bool {
        path.exists()
    }

    fn read_link(&mut self, path: &Path) -> Result<Option<String>> {
        Ok(std::fs::read_link(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned()))
    }

    fn extract_iso(&mut self, iso: &Path, to: &Path) -> Result<Vec<crate::iso::Layer>> {
        let mut img = crate::iso::Iso::open(iso)?;
        let root = img.root().clone();
        img.extract_except_squashfs(&root, "", to)
    }

    fn write_fat(
        &mut self,
        image: &Path,
        offset: u64,
        len: u64,
        label: &str,
        from: &Path,
    ) -> Result<()> {
        crate::rootless::write_fat(image, offset, len, label, from)
    }
}

#[cfg(test)]
pub mod fake {
    //! A recording host: commands return canned output by prefix, files live in a map.
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Debug, Default)]
    pub struct FakeHost {
        /// Every command line run, in order.
        pub ran: Vec<String>,
        /// (prefix, stdout) pairs; the first matching prefix answers.
        pub outputs: Vec<(String, String)>,
        /// A command starting with this prefix fails.
        pub fail_on: Option<String>,
        pub files: BTreeMap<String, String>,
        pub modes: BTreeMap<String, u32>,
        pub links: BTreeMap<String, String>,
        pub dirs: BTreeMap<String, Vec<String>>,
        /// Every file written, in order, with what was written (files may be removed later).
        pub written: Vec<(String, String)>,
        /// Layers returned by `extract_iso`.
        pub iso_layers: Vec<crate::iso::Layer>,
    }

    fn key(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    impl FakeHost {
        pub fn answer(&mut self, prefix: &str, out: &str) {
            self.outputs.push((prefix.to_string(), out.to_string()));
        }
        pub fn dir(&mut self, path: &str, names: &[&str]) {
            self.dirs.insert(
                path.to_string(),
                names.iter().map(|s| s.to_string()).collect(),
            );
        }
        pub fn file(&mut self, path: &str, text: &str) {
            self.files.insert(path.to_string(), text.to_string());
        }
        pub fn position(&self, prefix: &str) -> Option<usize> {
            self.ran.iter().position(|l| l.starts_with(prefix))
        }
    }

    impl Host for FakeHost {
        fn run(&mut self, cmd: &Cmd) -> Result<String> {
            let line = cmd.line();
            self.ran.push(line.clone());
            if let Some(f) = &self.fail_on
                && line.starts_with(f.as_str())
            {
                bail!("fake failure: {line}");
            }
            Ok(self
                .outputs
                .iter()
                .find(|(p, _)| line.starts_with(p.as_str()))
                .map(|(_, o)| o.clone())
                .unwrap_or_default())
        }
        fn read_dir(&mut self, path: &Path) -> Result<Vec<String>> {
            match self.dirs.get(&key(path)) {
                Some(v) => Ok(v.clone()),
                None => bail!("no such directory {}", key(path)),
            }
        }
        fn read_to_string(&mut self, path: &Path) -> Result<Option<String>> {
            Ok(self.files.get(&key(path)).cloned())
        }
        fn write_file(&mut self, path: &Path, contents: &str, mode: u32) -> Result<()> {
            self.files.insert(key(path), contents.to_string());
            self.modes.insert(key(path), mode);
            self.written.push((key(path), contents.to_string()));
            Ok(())
        }
        fn create_dir_all(&mut self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn remove_file(&mut self, path: &Path) -> Result<()> {
            self.files.remove(&key(path));
            Ok(())
        }
        fn symlink(&mut self, target: &str, link: &Path) -> Result<()> {
            self.links.insert(key(link), target.to_string());
            Ok(())
        }
        fn exists(&mut self, path: &Path) -> bool {
            let k = key(path);
            self.files.contains_key(&k) || self.dirs.contains_key(&k)
        }
        fn read_link(&mut self, path: &Path) -> Result<Option<String>> {
            Ok(self.links.get(&key(path)).cloned())
        }
        fn extract_iso(&mut self, iso: &Path, to: &Path) -> Result<Vec<crate::iso::Layer>> {
            let line = format!("extract_iso {} {}", key(iso), key(to));
            self.ran.push(line.clone());
            if let Some(f) = &self.fail_on
                && line.starts_with(f.as_str())
            {
                bail!("fake failure: {line}");
            }
            Ok(self.iso_layers.clone())
        }
        fn write_fat(
            &mut self,
            image: &Path,
            offset: u64,
            len: u64,
            label: &str,
            from: &Path,
        ) -> Result<()> {
            let line = format!(
                "write_fat {} {offset} {len} {label} {}",
                key(image),
                key(from)
            );
            self.ran.push(line.clone());
            if let Some(f) = &self.fail_on
                && line.starts_with(f.as_str())
            {
                bail!("fake failure: {line}");
            }
            Ok(())
        }
    }
}
