//! Raw image writing and verification, independent of the platform.

use anyhow::{Context, Result, bail};
use hitch_core::protocol::{HelperEvent, Phase};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const CHUNK: usize = 4 * 1024 * 1024;
const REPORT_EVERY: Duration = Duration::from_millis(500);

/// Copy `image` onto `target` byte for byte, then optionally read it back and compare.
/// `emit` receives progress events (the binary prints them as JSON lines).
///
/// Returns the target still open, so the after-write steps run before anything (udev, an
/// automounter) reacts to the drive being closed.
pub fn write_image(
    image: &Path,
    target: &Path,
    verify: bool,
    emit: &mut dyn FnMut(HelperEvent),
) -> Result<File> {
    let tname = target.display().to_string();
    let dst = OpenOptions::new()
        .write(true)
        .read(true)
        .create(false)
        .open(target)
        .with_context(|| format!("opening {tname} for writing"))?;
    write_image_to(image, dst, &tname, verify, emit)
}

/// Copy `image` onto an already-opened target file/device (used with udisks2 file
/// descriptors on Linux, where the helper does not open `/dev/...` directly).
pub fn write_image_to(
    image: &Path,
    mut dst: File,
    tname: &str,
    verify: bool,
    emit: &mut dyn FnMut(HelperEvent),
) -> Result<File> {
    let mut src =
        File::open(image).with_context(|| format!("opening image {}", image.display()))?;
    let total = src.metadata()?.len();
    if total == 0 {
        bail!("image {} is empty", image.display());
    }

    emit(HelperEvent::Started {
        target: tname.to_string(),
        total_bytes: total,
    });

    copy_with_progress(&mut src, &mut dst, total, tname, emit)?;
    dst.flush()?;
    dst.sync_all()
        .with_context(|| format!("flushing {tname}"))?;

    if verify {
        src.seek(SeekFrom::Start(0))?;
        dst.seek(SeekFrom::Start(0))?;
        verify_with_progress(&mut src, &mut dst, total, tname, emit)?;
    }

    emit(HelperEvent::Finished {
        target: tname.to_string(),
        verified: verify,
    });
    Ok(dst)
}

fn copy_with_progress(
    src: &mut File,
    dst: &mut File,
    total: u64,
    tname: &str,
    emit: &mut dyn FnMut(HelperEvent),
) -> Result<()> {
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    let start = Instant::now();
    let mut last = Instant::now();
    loop {
        let n = read_full(src, &mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .with_context(|| format!("writing to {tname} at byte {done}"))?;
        done += n as u64;
        if last.elapsed() >= REPORT_EVERY || done == total {
            emit(progress(tname, Phase::Writing, done, total, start));
            last = Instant::now();
        }
    }
    if done != total {
        bail!("image changed size while writing ({done} of {total} bytes)");
    }
    Ok(())
}

fn verify_with_progress(
    src: &mut File,
    dst: &mut File,
    total: u64,
    tname: &str,
    emit: &mut dyn FnMut(HelperEvent),
) -> Result<()> {
    let mut a = vec![0u8; CHUNK];
    let mut b = vec![0u8; CHUNK];
    let mut done = 0u64;
    let start = Instant::now();
    let mut last = Instant::now();
    while done < total {
        let n = read_full(src, &mut a)?;
        if n == 0 {
            break;
        }
        let m = read_full(dst, &mut b[..n])?;
        if m != n || a[..n] != b[..n] {
            let off = a[..n]
                .iter()
                .zip(&b[..m])
                .position(|(x, y)| x != y)
                .unwrap_or(m);
            bail!(
                "verification failed on {tname} at byte {}; the drive may be faulty",
                done + off as u64
            );
        }
        done += n as u64;
        if last.elapsed() >= REPORT_EVERY || done == total {
            emit(progress(tname, Phase::Verifying, done, total, start));
            last = Instant::now();
        }
    }
    Ok(())
}

fn progress(tname: &str, phase: Phase, done: u64, total: u64, start: Instant) -> HelperEvent {
    let secs = start.elapsed().as_secs_f64().max(0.001);
    HelperEvent::Progress {
        target: tname.to_string(),
        phase,
        done_bytes: done,
        total_bytes: total,
        bytes_per_sec: (done as f64 / secs) as u64,
    }
}

/// Fill `buf` as far as the reader allows (short reads are normal on devices).
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(bytes: usize) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let data: Vec<u8> = (0..bytes).map(|i| (i % 251) as u8).collect();
        f.write_all(&data).unwrap();
        f
    }

    #[test]
    fn writes_and_verifies_a_file_target() {
        let img = image(9 * 1024 * 1024 + 123); // spans several chunks plus a tail
        let target = tempfile::NamedTempFile::new().unwrap();
        // A real drive is larger than the image; mimic that.
        target.as_file().set_len(16 * 1024 * 1024).unwrap();

        let mut events = Vec::new();
        write_image(img.path(), target.path(), true, &mut |e| events.push(e)).unwrap();

        assert!(matches!(events.first(), Some(HelperEvent::Started { .. })));
        assert!(matches!(
            events.last(),
            Some(HelperEvent::Finished { verified: true, .. })
        ));
        assert!(events.iter().any(|e| matches!(
            e,
            HelperEvent::Progress {
                phase: Phase::Verifying,
                ..
            }
        )));

        let written = std::fs::read(target.path()).unwrap();
        let original = std::fs::read(img.path()).unwrap();
        assert_eq!(&written[..original.len()], &original[..]);
    }

    #[test]
    fn refuses_an_empty_image() {
        let img = tempfile::NamedTempFile::new().unwrap();
        let target = tempfile::NamedTempFile::new().unwrap();
        let err = write_image(img.path(), target.path(), false, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("empty"));
    }
}
