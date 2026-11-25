//! Bits of a compressed section, least significant first in each byte, as
//! xdelta3's `xd3_decode_bits` reads them.

use crate::{Result, corrupt};

pub(crate) struct Bits<'a> {
    input: &'a [u8],
    /// Bytes taken from `input`.
    pub(crate) used: usize,
    byte: u8,
    /// Next bit of `byte`; 0x100 once all are read.
    mask: u32,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            used: 0,
            byte: 0,
            mask: 0x100,
        }
    }

    pub(crate) fn bit(&mut self) -> Result<bool> {
        if self.mask == 0x100 {
            self.byte = *self
                .input
                .get(self.used)
                .ok_or_else(|| corrupt("secondary decoder end of input"))?;
            self.used += 1;
            self.mask = 1;
        }
        let b = u32::from(self.byte) & self.mask != 0;
        self.mask <<= 1;
        Ok(b)
    }

    /// `n` bits, the first one the most significant.
    pub(crate) fn bits(&mut self, n: u32) -> Result<usize> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | usize::from(self.bit()?);
        }
        Ok(v)
    }
}
