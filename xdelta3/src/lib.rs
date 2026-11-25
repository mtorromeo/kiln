//! Decoder for VCDIFF (RFC 3284) patches as xdelta3 writes them.
//!
//! It works file to file, for a device with ~40 MB of free RAM and disc
//! images of 700 MB. The patch is read in order, the source with `pread`
//! through a small cache, and only the target window being decoded (8 MB
//! with xdelta3's defaults) is in memory. The source can be several files
//! read as one, such as the tracks of a disc for a patch made on the disc's
//! tracks merged in one file.
//!
//! xdelta3 adds three things to RFC 3284, all supported:
//! - an application header with the file names ([`Header::source_name`]);
//! - an Adler-32 of each target window, which tells a wrong source from the
//!   right one ([`probe`]);
//! - secondary compression of the sections: LZMA, DJW (static Huffman with
//!   several tables) or FGK (adaptive Huffman). The DJW and FGK decoders are
//!   ported from xdelta3 3.1.0 (`xdelta3-djw.h`, `xdelta3-fgk.h`).

mod decode;
mod header;
mod secondary;
mod source;

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

pub use decode::{Checked, apply, probe};
pub use header::{Header, MAGIC, header_of, read_header};

#[doc(hidden)]
pub use decode::{check_structure, window_sizes};

/// Stop flag and progress report of a long decode.
#[derive(Default, Clone, Copy)]
pub struct Control<'a> {
    /// Checked between windows: once set, the decode ends with
    /// [`Error::Stopped`] and removes the target.
    pub stop: Option<&'a AtomicBool>,
    /// Called after each window with the patch bytes read and the patch's
    /// size.
    pub progress: Option<&'a (dyn Fn(u64, u64) + Sync)>,
}

impl Control<'_> {
    fn check(&self) -> Result<()> {
        if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(Error::Stopped);
        }
        Ok(())
    }

    fn progress(&self, done: u64, total: u64) {
        if let Some(f) = self.progress {
            f(done, total);
        }
    }
}

/// Why a decode failed.
#[derive(Debug)]
pub enum Error {
    /// [`Control::stop`] was set.
    Stopped,
    /// The patch uses something this decoder doesn't read: a code table of
    /// its own, or an unknown secondary compressor.
    Unsupported(String),
    /// The patch is for another source: a window's checksum differs.
    WrongSource(String),
    /// The patch reads past the end of the source: it is for a longer one.
    SourceTooShort,
    /// The patch is damaged or not a VCDIFF patch.
    Corrupt(String),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("stopped"),
            Self::SourceTooShort => f.write_str("the patch reads past the end of the source file"),
            Self::Unsupported(m) | Self::WrongSource(m) | Self::Corrupt(m) => f.write_str(m),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn corrupt(msg: impl Into<String>) -> Error {
    Error::Corrupt(msg.into())
}

/// An I/O error that names the file it happened on.
fn io_at(path: &std::path::Path, e: io::Error) -> Error {
    Error::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}
