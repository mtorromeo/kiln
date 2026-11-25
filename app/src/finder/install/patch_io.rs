//! What the patch formats share: the stop flag and progress of a long patch,
//! copying and reading the files of a disc image read as one, and how a
//! patch was matched to its ROM. The format modules sit above these, so
//! they live apart from [`crate::finder::install::patch`].

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, ensure};

use crate::finder::transport::Stopped;

/// Stop flag and progress report of a long patch, such as a disc image's.
#[derive(Default, Clone, Copy)]
pub struct Control<'a> {
    pub stop: Option<&'a AtomicBool>,
    /// Called with the work done and the total, in any unit.
    pub progress: Option<&'a (dyn Fn(u64, u64) + Sync)>,
}

impl Control<'_> {
    /// [`Stopped`] once the stop flag is set.
    pub fn check(&self) -> anyhow::Result<()> {
        if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(Stopped.into());
        }
        Ok(())
    }

    pub fn progress(&self, done: u64, total: u64) {
        if let Some(f) = self.progress {
            f(done, total);
        }
    }
}

/// Copies `src` to `dst` in 1 MiB chunks, checking `ctl` between them.
pub fn copy_file(src: &Path, dst: &Path, ctl: &Control) -> anyhow::Result<()> {
    copy_files(&[src.to_owned()], dst, ctl)
}

/// Writes the files `srcs` one after the other to `dst`, as [`copy_file`].
pub fn copy_files(srcs: &[PathBuf], dst: &Path, ctl: &Control) -> anyhow::Result<()> {
    let total = images_len(srcs)?;
    let mut w = File::create(dst).with_context(|| format!("creating {}", dst.display()))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    for src in srcs {
        let mut r = File::open(src).with_context(|| format!("opening {}", src.display()))?;
        loop {
            ctl.check()?;
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])
                .with_context(|| format!("writing {}", dst.display()))?;
            done += n as u64;
            ctl.progress(done, total);
        }
    }
    Ok(())
}

/// Size of the files of an image read as one.
pub fn images_len(files: &[PathBuf]) -> anyhow::Result<u64> {
    files.iter().try_fold(0, |n, f| {
        Ok(n + fs::metadata(f)
            .with_context(|| format!("opening {}", f.display()))?
            .len())
    })
}

/// Fills `buf` from offset `pos` of the files of an image read as one.
pub fn read_images_at(files: &[PathBuf], mut pos: u64, mut buf: &mut [u8]) -> anyhow::Result<()> {
    for f in files {
        if buf.is_empty() {
            break;
        }
        let len = fs::metadata(f)?.len();
        if pos >= len {
            pos -= len;
            continue;
        }
        let n = buf.len().min(usize::try_from(len - pos)?);
        File::open(f)?.read_exact_at(&mut buf[..n], pos)?;
        buf = &mut buf[n..];
        pos = 0;
    }
    ensure!(buf.is_empty(), "read past the end of the image");
    Ok(())
}

/// How a patch was matched to the ROM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verified {
    /// The source matched a CRC32 (from the patch or the catalogue).
    Yes,
    /// IPS without a known CRC32, or one that didn't match: applied as is.
    No,
}
