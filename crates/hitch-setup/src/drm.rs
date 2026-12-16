//! Linux DRM/KMS output (`/dev/dri/cardN`) through a "dumb buffer": a plain CPU-drawn
//! framebuffer shown on the first connected screen in its preferred mode.
//!
//! Used when the kernel has no `/dev/fb0` (Fedora 44 builds without `CONFIG_FB_DEVICE`: the
//! text console still draws on screen, but programs get only DRM). Raw ioctls, no libdrm.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use anyhow::{Context, Result, bail};

// _IO('d', nr) and _IOWR('d', nr, size) from <drm/drm.h> (the same on every Linux arch Hitch
// builds for).
const fn io(nr: u64) -> libc::c_ulong {
    ((b'd' as u64) << 8 | nr) as libc::c_ulong
}
const fn iowr<T>(nr: u64) -> libc::c_ulong {
    ((3u64 << 30) | ((std::mem::size_of::<T>() as u64) << 16) | ((b'd' as u64) << 8) | nr)
        as libc::c_ulong
}

const DRM_IOCTL_SET_MASTER: libc::c_ulong = io(0x1e);
const DRM_IOCTL_DROP_MASTER: libc::c_ulong = io(0x1f);
const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = iowr::<CardRes>(0xA0);
const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = iowr::<Crtc>(0xA1);
const DRM_IOCTL_MODE_SETCRTC: libc::c_ulong = iowr::<Crtc>(0xA2);
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = iowr::<Encoder>(0xA6);
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = iowr::<Connector>(0xA7);
const DRM_IOCTL_MODE_ADDFB: libc::c_ulong = iowr::<FbCmd>(0xAE);
const DRM_IOCTL_MODE_RMFB: libc::c_ulong = iowr::<u32>(0xAF);
const DRM_IOCTL_MODE_DIRTYFB: libc::c_ulong = iowr::<FbDirty>(0xB1);
const DRM_IOCTL_MODE_CREATE_DUMB: libc::c_ulong = iowr::<CreateDumb>(0xB2);
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = iowr::<MapDumb>(0xB3);
const DRM_IOCTL_MODE_DESTROY_DUMB: libc::c_ulong = iowr::<u32>(0xB4);

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;

#[repr(C)]
#[derive(Default)]
struct CardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct Crtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: ModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct Encoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct Connector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct FbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct FbDirty {
    fb_id: u32,
    flags: u32,
    color: u32,
    num_clips: u32,
    clips_ptr: u64,
}

#[repr(C)]
#[derive(Default)]
struct CreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct MapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

// The kernel's sizes; a wrong one would give a different ioctl number.
const _: () = assert!(std::mem::size_of::<CardRes>() == 64);
const _: () = assert!(std::mem::size_of::<ModeInfo>() == 68);
const _: () = assert!(std::mem::size_of::<Crtc>() == 104);
const _: () = assert!(std::mem::size_of::<Encoder>() == 20);
const _: () = assert!(std::mem::size_of::<Connector>() == 80);
const _: () = assert!(std::mem::size_of::<FbCmd>() == 28);
const _: () = assert!(std::mem::size_of::<FbDirty>() == 24);
const _: () = assert!(std::mem::size_of::<CreateDumb>() == 32);
const _: () = assert!(std::mem::size_of::<MapDumb>() == 16);

fn ioctl<T>(fd: i32, req: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
    loop {
        if unsafe { libc::ioctl(fd, req as _, arg as *mut T) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::EINTR) | Some(libc::EAGAIN)) {
            return Err(err);
        }
    }
}

fn ptr<T>(v: &mut [T]) -> u64 {
    v.as_mut_ptr() as u64
}

/// The first connected screen of a DRM card, showing a dumb buffer.
pub struct Drm {
    file: File,
    /// The card, e.g. `/dev/dri/card0`.
    pub path: String,
    ptr: *mut u8,
    len: usize,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    handle: u32,
    fb_id: u32,
    connector_id: u32,
    /// What the screen showed before (the console), put back when done.
    saved: Crtc,
    master: bool,
}

impl Drm {
    /// The first card (`/dev/dri/card0`..`card7`) with a connected screen.
    pub fn open() -> Result<Self> {
        let mut last = None;
        for n in 0..8 {
            let path = format!("/dev/dri/card{n}");
            if !std::path::Path::new(&path).exists() {
                continue;
            }
            match Self::open_card(&path) {
                Ok(d) => return Ok(d),
                Err(e) => last = Some(e.context(path)),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("no /dev/dri/card* device")))
    }

    fn open_card(path: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)
            .context("could not open")?;
        let fd = file.as_raw_fd();
        // The first opener is master already; asking again is harmless. Plymouth has quit.
        let master = ioctl(fd, DRM_IOCTL_SET_MASTER, &mut ()).is_ok();

        let (connector, mode, crtc_id) = pick_output(fd)?;

        let mut dumb = CreateDumb {
            width: mode.hdisplay as u32,
            height: mode.vdisplay as u32,
            bpp: 32,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &mut dumb).context("CREATE_DUMB")?;
        let mut d = Self {
            file,
            path: path.to_string(),
            ptr: std::ptr::null_mut(),
            len: 0,
            width: dumb.width,
            height: dumb.height,
            stride: dumb.pitch as usize,
            handle: dumb.handle,
            fb_id: 0,
            connector_id: connector,
            saved: Crtc::default(),
            master,
        };
        // From here on Drop undoes what was done.
        let mut fb = FbCmd {
            width: d.width,
            height: d.height,
            pitch: dumb.pitch,
            bpp: 32,
            depth: 24,
            handle: d.handle,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_ADDFB, &mut fb).context("ADDFB")?;
        d.fb_id = fb.fb_id;

        let mut map = MapDumb {
            handle: d.handle,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &mut map).context("MAP_DUMB")?;
        let len = dumb.size as usize;
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                map.offset as libc::off_t,
            )
        };
        if p == libc::MAP_FAILED {
            bail!("mmap of the dumb buffer failed");
        }
        d.ptr = p.cast();
        d.len = len;

        d.saved.crtc_id = crtc_id;
        // Without it nothing is put back, which is fine: the console redraws on its own.
        let _ = ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &mut d.saved);

        let mut conns = [connector];
        let mut set = Crtc {
            set_connectors_ptr: ptr(&mut conns),
            count_connectors: 1,
            crtc_id,
            fb_id: d.fb_id,
            mode_valid: 1,
            mode,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &mut set).context("SETCRTC")?;
        Ok(d)
    }

    /// The buffer's bytes (XRGB8888, little-endian: B, G, R, X), `stride` bytes a row.
    pub fn pixels(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// Tells drivers that copy the buffer to the screen themselves (simpledrm, virtio-gpu,
    /// USB displays) that it changed. Others ignore it.
    pub fn flush(&mut self) {
        let mut dirty = FbDirty {
            fb_id: self.fb_id,
            ..Default::default()
        };
        let _ = ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_DIRTYFB, &mut dirty);
    }
}

impl Drop for Drm {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        if self.saved.fb_id != 0 && self.saved.mode_valid != 0 {
            let mut conns = [self.connector_id];
            self.saved.set_connectors_ptr = ptr(&mut conns);
            self.saved.count_connectors = 1;
            let _ = ioctl(fd, DRM_IOCTL_MODE_SETCRTC, &mut self.saved);
        }
        if !self.ptr.is_null() {
            unsafe { libc::munmap(self.ptr.cast(), self.len) };
        }
        if self.fb_id != 0 {
            let _ = ioctl(fd, DRM_IOCTL_MODE_RMFB, &mut self.fb_id);
        }
        let _ = ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut self.handle);
        if self.master {
            // The kernel's console takes the screen back when the master lets go.
            let _ = ioctl(fd, DRM_IOCTL_DROP_MASTER, &mut ());
        }
    }
}

/// The resource ids of one kind, read in the usual two calls (count, then fill).
fn resources(fd: i32) -> Result<(Vec<u32>, Vec<u32>, Vec<u32>)> {
    for _ in 0..5 {
        let mut res = CardRes::default();
        ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res).context("GETRESOURCES")?;
        let (nc, nn, ne) = (res.count_crtcs, res.count_connectors, res.count_encoders);
        let mut fbs = vec![0u32; res.count_fbs as usize];
        let mut crtcs = vec![0u32; nc as usize];
        let mut conns = vec![0u32; nn as usize];
        let mut encs = vec![0u32; ne as usize];
        res.fb_id_ptr = ptr(&mut fbs);
        res.crtc_id_ptr = ptr(&mut crtcs);
        res.connector_id_ptr = ptr(&mut conns);
        res.encoder_id_ptr = ptr(&mut encs);
        ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res).context("GETRESOURCES")?;
        // A screen plugged in between the two calls: read again.
        if res.count_crtcs == nc && res.count_connectors == nn && res.count_encoders == ne {
            return Ok((crtcs, conns, encs));
        }
    }
    bail!("the card's resources kept changing")
}

struct ConnectorInfo {
    connected: bool,
    encoder_id: u32,
    encoders: Vec<u32>,
    modes: Vec<ModeInfo>,
}

fn connector(fd: i32, id: u32) -> Result<ConnectorInfo> {
    for _ in 0..5 {
        // With no modes asked for, the kernel probes the screen.
        let mut c = Connector {
            connector_id: id,
            ..Default::default()
        };
        ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut c).context("GETCONNECTOR")?;
        let (nm, np, ne) = (c.count_modes, c.count_props, c.count_encoders);
        let mut modes = vec![ModeInfo::default(); nm as usize];
        let mut props = vec![0u32; np as usize];
        let mut values = vec![0u64; np as usize];
        let mut encoders = vec![0u32; ne as usize];
        c.modes_ptr = ptr(&mut modes);
        c.props_ptr = ptr(&mut props);
        c.prop_values_ptr = ptr(&mut values);
        c.encoders_ptr = ptr(&mut encoders);
        ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut c).context("GETCONNECTOR")?;
        if c.count_modes <= nm && c.count_props <= np && c.count_encoders <= ne {
            modes.truncate(c.count_modes as usize);
            encoders.truncate(c.count_encoders as usize);
            return Ok(ConnectorInfo {
                connected: c.connection == DRM_MODE_CONNECTED,
                encoder_id: c.encoder_id,
                encoders,
                modes,
            });
        }
    }
    bail!("connector {id} kept changing")
}

fn encoder(fd: i32, id: u32) -> Option<Encoder> {
    let mut e = Encoder {
        encoder_id: id,
        ..Default::default()
    };
    ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut e).ok().map(|_| e)
}

/// The preferred mode, else the first (the kernel lists the best first).
fn best_mode(modes: &[ModeInfo]) -> Option<ModeInfo> {
    modes
        .iter()
        .find(|m| m.type_ & DRM_MODE_TYPE_PREFERRED != 0)
        .or(modes.first())
        .copied()
}

/// The first connected screen: its connector, mode, and a CRTC that can drive it (the one
/// it uses now, else any its encoders can reach).
fn pick_output(fd: i32) -> Result<(u32, ModeInfo, u32)> {
    let (crtcs, conns, _) = resources(fd)?;
    for &id in &conns {
        let Ok(c) = connector(fd, id) else { continue };
        if !c.connected {
            continue;
        }
        let Some(mode) = best_mode(&c.modes) else {
            continue;
        };
        if let Some(e) = encoder(fd, c.encoder_id).filter(|e| e.crtc_id != 0) {
            return Ok((id, mode, e.crtc_id));
        }
        for &eid in &c.encoders {
            let Some(e) = encoder(fd, eid) else { continue };
            if let Some((_, &crtc)) = crtcs
                .iter()
                .enumerate()
                .find(|(i, _)| *i < 32 && e.possible_crtcs & (1 << i) != 0)
            {
                return Ok((id, mode, crtc));
            }
        }
    }
    bail!("no connected screen")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        // From <drm/drm.h> as compiled on x86_64.
        assert_eq!(DRM_IOCTL_SET_MASTER, 0x641e);
        assert_eq!(DRM_IOCTL_MODE_GETRESOURCES, 0xC04064A0);
        assert_eq!(DRM_IOCTL_MODE_GETCRTC, 0xC06864A1);
        assert_eq!(DRM_IOCTL_MODE_SETCRTC, 0xC06864A2);
        assert_eq!(DRM_IOCTL_MODE_GETENCODER, 0xC01464A6);
        assert_eq!(DRM_IOCTL_MODE_GETCONNECTOR, 0xC05064A7);
        assert_eq!(DRM_IOCTL_MODE_ADDFB, 0xC01C64AE);
        assert_eq!(DRM_IOCTL_MODE_RMFB, 0xC00464AF);
        assert_eq!(DRM_IOCTL_MODE_DIRTYFB, 0xC01864B1);
        assert_eq!(DRM_IOCTL_MODE_CREATE_DUMB, 0xC02064B2);
        assert_eq!(DRM_IOCTL_MODE_MAP_DUMB, 0xC01064B3);
        assert_eq!(DRM_IOCTL_MODE_DESTROY_DUMB, 0xC00464B4);
    }

    #[test]
    fn the_preferred_mode_wins_else_the_first() {
        let m = |w: u16, t: u32| ModeInfo {
            hdisplay: w,
            type_: t,
            ..Default::default()
        };
        assert_eq!(best_mode(&[m(800, 0), m(1920, 8)]).unwrap().hdisplay, 1920);
        assert_eq!(best_mode(&[m(1024, 0), m(800, 0)]).unwrap().hdisplay, 1024);
        assert!(best_mode(&[]).is_none());
    }
}
