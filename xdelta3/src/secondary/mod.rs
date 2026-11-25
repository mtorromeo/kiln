//! Secondary compression of the sections (xdelta3's `xdelta3-second.h`).
//!
//! A compressed section holds its decompressed size, as a VCDIFF integer,
//! then the compressed bytes, all of which the decoder must use. xdelta3
//! keeps one compressor per kind of section (data, instructions, addresses)
//! for the whole patch, created at the first section of that kind it tries
//! to compress.

mod bits;
mod djw;
mod fgk;
mod lzma;

use crate::header::int_in;
use crate::{Error, Result, corrupt};

pub(crate) const DJW: u8 = 1;
pub(crate) const LZMA: u8 = 2;
pub(crate) const FGK: u8 = 16;

/// xdelta3 tries to compress only the sections of at least this many
/// bytes (`SECONDARY_MIN_INPUT`).
const MIN_INPUT: usize = 10;

/// Refuses the secondary compressors this crate doesn't know.
pub(crate) fn check_supported(id: Option<u8>) -> Result<()> {
    match id {
        None | Some(DJW | LZMA | FGK) => Ok(()),
        Some(id) => Err(Error::Unsupported(format!(
            "this xdelta patch uses an unknown secondary compressor ({id})"
        ))),
    }
}

/// The compressor of one kind of section.
pub(crate) enum Secondary {
    /// One xz stream that each section continues.
    Lzma(Box<lzma::XzSections>),
    /// Each section on its own.
    Djw,
    /// One adaptive Huffman tree through the patch.
    Fgk(Box<fgk::Fgk>),
}

impl Secondary {
    pub(crate) fn new(id: u8) -> Result<Self> {
        Ok(match id {
            LZMA => Self::Lzma(Box::new(lzma::XzSections::new())),
            DJW => Self::Djw,
            FGK => Self::Fgk(Box::default()),
            _ => return Err(corrupt("unknown secondary compressor")),
        })
    }

    /// Whether the compressor `id` needs to see the sections the encoder
    /// left uncompressed ([`Secondary::skipped`]).
    pub(crate) fn follows_skipped(id: u8) -> bool {
        id == FGK
    }

    /// Decompresses a section; its size may be at most `max`.
    pub(crate) fn decode(&mut self, section: &[u8], max: u64) -> Result<Vec<u8>> {
        let mut s = section;
        let size = int_in(&mut s)?;
        if size == 0 {
            return Err(corrupt("compressed patch section is empty"));
        }
        if size > max {
            return Err(corrupt("patch window is too large"));
        }
        let size = size as usize;
        match self {
            Self::Lzma(x) => x.next(s, size),
            Self::Djw => djw::decode(s, size),
            Self::Fgk(f) => f.decode(s, size),
        }
    }

    /// A section of this kind that the patch holds uncompressed.
    ///
    /// xdelta3's encoder runs every section of at least [`MIN_INPUT`] bytes
    /// through the compressor and keeps the result only when it saves
    /// bytes. FGK's tree has learned the section all the same, so the
    /// decoder learns it too; xdelta3's own decoder doesn't, and can't read
    /// such a patch back.
    pub(crate) fn skipped(&mut self, raw: &[u8]) {
        if let Self::Fgk(f) = self
            && raw.len() >= MIN_INPUT
        {
            f.learn(raw);
        }
    }
}
