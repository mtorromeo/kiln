//! The source of a patch, read as copies need it.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

use crate::{Error, Result, io_at};

/// Source bytes read at once.
const CACHE: usize = 256 << 10;

/// One file, or several read as one after the other (the tracks of a disc,
/// for a patch made on the whole image in one file), with a small
/// read-ahead cache.
pub(crate) struct Source {
    /// Each file and where it starts.
    files: Vec<(File, u64)>,
    pub(crate) len: u64,
    buf: Vec<u8>,
    at: u64,
}

impl Source {
    pub(crate) fn new(files: Vec<File>) -> Result<Self> {
        let mut len = 0;
        let mut placed = Vec::with_capacity(files.len());
        for f in files {
            let n = f.metadata()?.len();
            placed.push((f, len));
            len += n;
        }
        Ok(Self {
            files: placed,
            len,
            buf: Vec::new(),
            at: 0,
        })
    }

    pub(crate) fn open(paths: &[PathBuf]) -> Result<Self> {
        let files = paths
            .iter()
            .map(|p| File::open(p).map_err(|e| io_at(p, e)))
            .collect::<Result<_>>()?;
        Self::new(files)
    }

    /// Fills `out` from `pos` on, across the files.
    fn read_at(&self, mut pos: u64, mut out: &mut [u8]) -> Result<()> {
        while !out.is_empty() {
            let i = self.files.partition_point(|(_, start)| *start <= pos) - 1;
            let (f, start) = &self.files[i];
            let end = self.files.get(i + 1).map_or(self.len, |(_, s)| *s);
            let n = out.len().min((end - pos) as usize);
            f.read_exact_at(&mut out[..n], pos - start)?;
            out = &mut out[n..];
            pos += n as u64;
        }
        Ok(())
    }

    /// Fills `out` from `pos` on, through the cache.
    pub(crate) fn read(&mut self, mut pos: u64, mut out: &mut [u8]) -> Result<()> {
        while !out.is_empty() {
            if pos < self.at || pos >= self.at + self.buf.len() as u64 {
                let n = self.len.saturating_sub(pos).min(CACHE as u64) as usize;
                if n == 0 {
                    return Err(Error::SourceTooShort);
                }
                self.buf.resize(n, 0);
                let mut buf = std::mem::take(&mut self.buf);
                let read = self.read_at(pos, &mut buf);
                self.buf = buf;
                read?;
                self.at = pos;
            }
            let s = (pos - self.at) as usize;
            let n = out.len().min(self.buf.len() - s);
            out[..n].copy_from_slice(&self.buf[s..s + n]);
            out = &mut out[n..];
            pos += n as u64;
        }
        Ok(())
    }
}
