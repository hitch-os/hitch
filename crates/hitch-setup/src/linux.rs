//! Linux screen (`/dev/fb0`, else DRM), VT raw keyboard, `/dev/input/mice`, and account
//! creation.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use tiny_skia::Pixmap;

use crate::state::Key;

// Linux fbdev ioctl numbers (x86_64)
const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

// Linux VT kd.h ioctl numbers
const KDSETMODE: libc::c_ulong = 0x4B3A;
const KD_TEXT: libc::c_ulong = 0x00;
const KD_GRAPHICS: libc::c_ulong = 0x01;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    fb_type: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

pub struct Framebuffer {
    _file: File,
    ptr: *mut u8,
    len: usize,
    pub width: u32,
    pub height: u32,
    stride: usize,
    bpp: u32,
    r_off: u32,
    g_off: u32,
    b_off: u32,
}

impl Framebuffer {
    pub fn open() -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/fb0")
            .context("could not open /dev/fb0")?;
        let fd = file.as_raw_fd();

        let mut vinfo = FbVarScreeninfo::default();
        let mut finfo = FbFixScreeninfo::default();
        unsafe {
            if libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut vinfo) < 0 {
                bail!("FBIOGET_VSCREENINFO failed");
            }
            if libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut finfo) < 0 {
                bail!("FBIOGET_FSCREENINFO failed");
            }
        }
        if vinfo.xres == 0 || vinfo.yres == 0 {
            bail!("framebuffer has zero resolution");
        }
        if vinfo.bits_per_pixel != 32 && vinfo.bits_per_pixel != 16 {
            bail!("unsupported framebuffer bpp: {}", vinfo.bits_per_pixel);
        }
        let len = finfo.smem_len as usize;
        if len == 0 {
            bail!("framebuffer smem_len is 0");
        }
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            bail!("mmap /dev/fb0 failed");
        }
        Ok(Self {
            _file: file,
            ptr: ptr.cast::<u8>(),
            len,
            width: vinfo.xres,
            height: vinfo.yres,
            stride: finfo.line_length as usize,
            bpp: vinfo.bits_per_pixel,
            r_off: vinfo.red.offset,
            g_off: vinfo.green.offset,
            b_off: vinfo.blue.offset,
        })
    }

    pub fn present(&mut self, pixmap: &Pixmap) {
        let w = (self.width as usize).min(pixmap.width() as usize);
        let h = (self.height as usize).min(pixmap.height() as usize);
        let src = pixmap.data();
        let src_stride = pixmap.width() as usize * 4;
        let dst = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };

        if self.bpp == 32 {
            let bytes = [self.r_off / 8, self.g_off / 8, self.b_off / 8].map(|b| b as usize);
            blit32(pixmap, dst, self.stride, w, h, bytes);
        } else if self.bpp == 16 {
            for y in 0..h {
                let srow = &src[y * src_stride..y * src_stride + w * 4];
                let dstart = y * self.stride;
                if dstart + w * 2 > dst.len() {
                    break;
                }
                let drow = &mut dst[dstart..dstart + w * 2];
                for x in 0..w {
                    let si = x * 4;
                    let r = (srow[si] as u16) >> 3;
                    let g = (srow[si + 1] as u16) >> 2;
                    let b = (srow[si + 2] as u16) >> 3;
                    let v: u16 = (r << 11) | (g << 5) | b;
                    let bytes = v.to_le_bytes();
                    drow[x * 2] = bytes[0];
                    drow[x * 2 + 1] = bytes[1];
                }
            }
        }
    }
}

/// Copies `w`×`h` pixels of `pixmap` into a 32-bit screen buffer, red, green and blue going to
/// the byte positions in `rgb` (the fourth byte stays 0).
fn blit32(pixmap: &Pixmap, dst: &mut [u8], stride: usize, w: usize, h: usize, rgb: [usize; 3]) {
    let src = pixmap.data();
    let src_stride = pixmap.width() as usize * 4;
    for y in 0..h {
        let srow = &src[y * src_stride..y * src_stride + w * 4];
        let dstart = y * stride;
        if dstart + w * 4 > dst.len() {
            break;
        }
        let drow = &mut dst[dstart..dstart + w * 4];
        for x in 0..w {
            let mut px = [0u8; 4];
            for (c, &b) in rgb.iter().enumerate() {
                if b < 4 {
                    px[b] = srow[x * 4 + c];
                }
            }
            drow[x * 4..x * 4 + 4].copy_from_slice(&px);
        }
    }
}

/// Where the setup screen is drawn: the framebuffer device when the kernel has one, else
/// DRM (Fedora 44 and later have no `/dev/fb0`).
pub struct Screen {
    pub width: u32,
    pub height: u32,
    /// What it draws on, for the log: `/dev/fb0` or `DRM /dev/dri/card0`.
    pub kind: String,
    out: Out,
}

enum Out {
    Fb(Framebuffer),
    Drm(crate::drm::Drm),
}

impl Screen {
    pub fn open() -> Result<Self> {
        let fb_err = match Framebuffer::open() {
            Ok(fb) => {
                return Ok(Self {
                    width: fb.width,
                    height: fb.height,
                    kind: "/dev/fb0".into(),
                    out: Out::Fb(fb),
                });
            }
            Err(e) => e,
        };
        match crate::drm::Drm::open() {
            Ok(d) => Ok(Self {
                width: d.width,
                height: d.height,
                kind: format!("DRM {}", d.path),
                out: Out::Drm(d),
            }),
            Err(e) => bail!("no screen: {fb_err:#}; DRM: {e:#}"),
        }
    }

    pub fn present(&mut self, pixmap: &Pixmap) {
        match &mut self.out {
            Out::Fb(fb) => fb.present(pixmap),
            Out::Drm(d) => {
                let w = (d.width as usize).min(pixmap.width() as usize);
                let h = (d.height as usize).min(pixmap.height() as usize);
                let stride = d.stride;
                // XRGB8888 little-endian: blue, green, red, unused.
                blit32(pixmap, d.pixels(), stride, w, h, [2, 1, 0]);
                d.flush();
            }
        }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

/// RAII guard for raw tty mode + `KD_GRAPHICS` on stdin (fd 0).
pub struct TtyGuard {
    fd: i32,
    orig: libc::termios,
    graphics_set: bool,
}

impl TtyGuard {
    pub fn enter(fd: i32) -> Result<Self> {
        let mut orig = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            bail!("stdin is not a tty");
        }
        let mut raw = orig;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            bail!("tcsetattr raw failed");
        }
        let graphics_set = unsafe { libc::ioctl(fd, KDSETMODE as _, KD_GRAPHICS) } == 0;
        Ok(Self {
            fd,
            orig,
            graphics_set,
        })
    }
}

impl Drop for TtyGuard {
    fn drop(&mut self) {
        unsafe {
            if self.graphics_set {
                libc::ioctl(self.fd, KDSETMODE as _, KD_TEXT);
            }
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
        }
    }
}

pub enum InputEvent {
    Key(Key),
    MouseMove(i32, i32),
    MouseLeftClick,
}

pub struct Input {
    tty_fd: i32,
    mice: Option<File>,
    left_down: bool,
}

impl Input {
    pub fn open(tty_fd: i32) -> Self {
        let mice = OpenOptions::new().read(true).open("/dev/input/mice").ok();
        if let Some(ref f) = mice {
            unsafe {
                let flags = libc::fcntl(f.as_raw_fd(), libc::F_GETFL);
                if flags >= 0 {
                    libc::fcntl(f.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        Self {
            tty_fd,
            mice,
            left_down: false,
        }
    }

    pub fn next_events(&mut self, timeout_ms: i32) -> Vec<InputEvent> {
        let mut fds = vec![libc::pollfd {
            fd: self.tty_fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        if let Some(ref m) = self.mice {
            fds.push(libc::pollfd {
                fd: m.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if ready <= 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        if (fds[0].revents & libc::POLLIN) != 0 {
            let mut buf = [0u8; 64];
            let n = unsafe { libc::read(self.tty_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                parse_tty_bytes(&buf[..n as usize], &mut out);
            }
        }
        if fds.len() > 1
            && (fds[1].revents & libc::POLLIN) != 0
            && let Some(ref mut m) = self.mice
        {
            let mut pkt = [0u8; 3];
            while m.read_exact(&mut pkt).is_ok() {
                let left = (pkt[0] & 0x01) != 0;
                let dx = (pkt[1] as i8) as i32;
                let dy = -((pkt[2] as i8) as i32);
                if dx != 0 || dy != 0 {
                    out.push(InputEvent::MouseMove(dx, dy));
                }
                if left && !self.left_down {
                    out.push(InputEvent::MouseLeftClick);
                }
                self.left_down = left;
            }
        }
        out
    }
}

fn parse_tty_bytes(bytes: &[u8], out: &mut Vec<InputEvent>) {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\t' => {
                out.push(InputEvent::Key(Key::Tab));
                i += 1;
            }
            b'\r' | b'\n' => {
                out.push(InputEvent::Key(Key::Enter));
                i += 1;
            }
            0x7f | 0x08 => {
                out.push(InputEvent::Key(Key::Backspace));
                i += 1;
            }
            0x13 => {
                // Ctrl+S toggles password visibility
                out.push(InputEvent::Key(Key::TogglePassword));
                i += 1;
            }
            0x1b => {
                if i + 2 < bytes.len() && bytes[i + 1] == b'[' {
                    match bytes[i + 2] {
                        b'Z' => out.push(InputEvent::Key(Key::BackTab)),
                        b'A' => out.push(InputEvent::Key(Key::Up)),
                        b'B' => out.push(InputEvent::Key(Key::Down)),
                        _ => {}
                    }
                    i += 3;
                } else {
                    i += 1;
                }
            }
            _ => {
                // Decode one UTF-8 character
                let s = std::str::from_utf8(&bytes[i..]);
                if let Ok(text) = s {
                    if let Some(ch) = text.chars().next() {
                        out.push(InputEvent::Key(Key::Char(ch)));
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        }
    }
}

pub fn user_exists(username: &str) -> bool {
    Command::new("id")
        .arg(username)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn apply_hostname(new_host: &str, old_host: &str) {
    if new_host.is_empty() || new_host == old_host {
        return;
    }
    log_line(&format!("setting hostname to {new_host}"));
    let _ = Command::new("hostnamectl")
        .args(["set-hostname", new_host])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = std::fs::write("/etc/hostname", format!("{new_host}\n"));

    if let Ok(hosts) = std::fs::read_to_string("/etc/hosts") {
        let mut replaced = false;
        let mut lines: Vec<String> = hosts
            .lines()
            .map(|l| {
                if l.starts_with("127.0.1.1") {
                    replaced = true;
                    format!("127.0.1.1\t{new_host}")
                } else {
                    l.to_string()
                }
            })
            .collect();
        if !replaced {
            lines.push(format!("127.0.1.1\t{new_host}"));
        }
        let mut out = lines.join("\n");
        out.push('\n');
        let _ = std::fs::write("/etc/hosts", out);
    }
}

/// The `ask-account` mark: while it exists, the first account is still to be made.
pub const MARK: &str = "/var/lib/hitch/ask-account";
/// The username being created, kept until its password is set (shared with hitch-account.sh):
/// a restart or power cut half way leaves it, and the next start removes that unfinished
/// account before asking again.
pub const PENDING: &str = "/var/lib/hitch/account-pending";

fn sync() {
    let _ = Command::new("sync").status();
}

/// Remove the account an earlier, unfinished try made (named in [`PENDING`]), so the same
/// username can be picked again.
pub fn undo_pending() {
    let Ok(text) = std::fs::read_to_string(PENDING) else {
        return;
    };
    let user = text.trim();
    if crate::state::valid_username(user) && user_exists(user) {
        log_line(&format!("removing the unfinished account {user}"));
        let removed = Command::new("userdel")
            .args(["--remove", user])
            .status()
            .is_ok_and(|s| s.success());
        if !removed {
            let _ = Command::new("userdel").arg(user).status();
        }
    }
    let _ = std::fs::remove_file(PENDING);
    sync();
}

/// Make the account: its password is set, or it is removed again.
pub fn create_account(full_name: &str, username: &str, password: &str) -> Result<()> {
    std::fs::write(PENDING, format!("{username}\n")).context("noting the new account")?;
    sync();
    let made = make_account(full_name, username, password);
    if made.is_err() {
        undo_pending();
        return made;
    }
    // Done: the mark goes first, then the note, so a restart in between finds no mark and
    // leaves the finished account alone.
    let _ = std::fs::remove_file(MARK);
    sync();
    let _ = std::fs::remove_file(PENDING);
    sync();
    log_line(&format!("created user {username}"));
    Ok(())
}

fn make_account(full_name: &str, username: &str, password: &str) -> Result<()> {
    log_line(&format!("creating user {username}"));
    // Atomic systems: /home is a link to /var/home, which may not exist yet.
    if let Ok(target) = std::fs::read_link("/home") {
        let target = if target.is_absolute() {
            target
        } else {
            Path::new("/").join(target)
        };
        let _ = std::fs::create_dir_all(target);
    }
    let useradd = |groups: &str| {
        let mut cmd = Command::new("useradd");
        cmd.args(["--create-home", "--shell", "/bin/bash"]);
        if !full_name.is_empty() {
            cmd.args(["--comment", full_name]);
        }
        if !groups.is_empty() {
            cmd.args(["--groups", groups]);
        }
        cmd.arg(username);
        cmd.status().context("failed to run useradd")
    };
    let groups = available_groups();
    if !useradd(&groups)?.success() {
        // OSTree / bootc systems keep system groups in /usr/lib/group (nss-altfiles), which
        // `useradd --groups` cannot change: make the user, then copy each group into
        // /etc/group and add the user to it (as hitch-account does).
        let status = useradd("")?;
        if !status.success() {
            bail!("useradd exited with {status}");
        }
        for g in groups.split(',').filter(|g| !g.is_empty()) {
            seed_group(g);
            let _ = Command::new("usermod")
                .args(["-aG", g, username])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    if chpasswd(username, password)? {
        return Ok(());
    }
    // Strict PAM rules (openSUSE Leap 16.0) refuse chpasswd: set a SHA-512 hash directly.
    note("chpasswd refused; setting the password hash with usermod");
    let hash = Command::new("openssl")
        .args(["passwd", "-6", "-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            if let Some(mut stdin) = c.stdin.take() {
                writeln!(stdin, "{password}")?;
            }
            c.wait_with_output()
        })
        .context("failed to run openssl")?;
    let hash = String::from_utf8_lossy(&hash.stdout).trim().to_string();
    if !hash.starts_with("$6$") {
        bail!("could not set the password for {username}");
    }
    let status = Command::new("usermod")
        .args(["--password", &hash, username])
        .status()
        .context("failed to run usermod")?;
    if !status.success() {
        bail!("usermod --password exited with {status}");
    }
    Ok(())
}

/// Sets the password through chpasswd; false when it refuses or cannot be started (openSUSE
/// Leap 16.0 refuses it from here with EACCES), as hitch-account falls through to usermod.
fn chpasswd(username: &str, password: &str) -> Result<bool> {
    let mut child = match Command::new("chpasswd").stdin(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            note(&format!("could not start chpasswd ({e})"));
            return Ok(false);
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{username}:{password}")?;
    }
    Ok(child.wait()?.success())
}

/// Copies a group that only nss-altfiles knows (`getent` finds it, /etc/group lacks it) into
/// /etc/group, so usermod can add members.
fn seed_group(group: &str) {
    let in_etc = std::fs::read_to_string("/etc/group")
        .is_ok_and(|s| s.lines().any(|l| l.split(':').next() == Some(group)));
    if in_etc {
        return;
    }
    let Ok(out) = Command::new("getent").args(["group", group]).output() else {
        return;
    };
    let line = String::from_utf8_lossy(&out.stdout);
    let Some(line) = line
        .lines()
        .next()
        .filter(|l| out.status.success() && !l.is_empty())
    else {
        return;
    };
    if let Ok(mut f) = OpenOptions::new().append(true).open("/etc/group") {
        let _ = writeln!(f, "{line}");
    }
}

fn available_groups() -> String {
    let candidates = [
        "sudo",
        "wheel",
        "adm",
        "cdrom",
        "dip",
        "plugdev",
        "lpadmin",
        "sambashare",
    ];
    let mut found = Vec::new();
    for g in candidates {
        if Command::new("getent")
            .args(["group", g])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            found.push(g);
        }
    }
    found.join(",")
}

/// A line for the log and for stderr (the journal).
pub fn note(msg: &str) {
    eprintln!("hitch-setup: {msg}");
    log_line(msg);
}

pub fn log_line(msg: &str) {
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(Path::new("/var/log/hitch-firstboot.log"))
    {
        let _ = writeln!(f, "hitch-setup: {msg}");
    }
}
