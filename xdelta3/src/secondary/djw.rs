//! DJW, xdelta3's static Huffman coder with several tables: a port of the
//! decoder in xdelta3 3.1.0's `xdelta3-djw.h` (Joshua P. MacDonald, GPL 2
//! or later), after Julian Seward's bzip2 and David J. Wheeler's ideas.
//!
//! A section is split in sectors, and each sector is coded with one of up
//! to 8 Huffman tables (groups), chosen by a selector. The tables' code
//! lengths are themselves Huffman coded, after move-to-front coding with
//! runs written in the "1-2" code; the selectors are coded the same way.
//! Each section is decoded on its own.

use super::bits::Bits;
use crate::{Result, corrupt};

/// Longest code of the 256-symbol alphabet.
const MAX_CODELEN: usize = 20;
/// Symbols of the code-length alphabet: RUN_0, RUN_1, then 1..=MAX_CODELEN.
const TOTAL_CODES: usize = MAX_CODELEN + 2;
const RUN_1: usize = 1;
/// Code lengths always coded, then the run codes: the extra ones start here.
const EXTRA_12OFFSET: usize = 7;
const EXTRA_CODE_BITS: u32 = 4;
const MAX_GROUPS: usize = 8;
const GROUP_BITS: u32 = 3;
const SECTORSZ_MULT: usize = 5;
const SECTORSZ_BITS: u32 = 5;
/// Longest code of the code-length alphabet.
const MAX_CLCLEN: usize = 15;
const CLCLEN_BITS: u32 = 4;
/// Longest code of a group selector.
const MAX_GBCLEN: usize = 7;
const GBCLEN_BITS: u32 = 3;
const ALPHABET_SIZE: usize = 256;

/// The initial move-to-front order of the code lengths: 0, then
/// `djw_encode_12basic`, then `djw_encode_12extra`.
const CLEN_MTF: [u8; TOTAL_CODES - 1] = [
    0, 4, 5, 6, 7, 8, 9, 10, 3, 11, 2, 12, 13, 1, 14, 15, 16, 17, 18, 19, 20,
];

/// A canonical Huffman decoder (`djw_build_decoder`).
struct Decoder {
    /// Symbols in code order.
    inorder: Vec<u8>,
    /// Symbols that have a code.
    coded: usize,
    base: [usize; TOTAL_CODES + 1],
    limit: [usize; TOTAL_CODES + 1],
    min: usize,
    max: usize,
}

impl Decoder {
    /// From the code length of each symbol, each at most `abs_max`.
    fn new(clen: &[u8], abs_max: usize) -> Result<Self> {
        let mut nr = [0usize; TOTAL_CODES + 1];
        for &c in clen {
            let c = usize::from(c);
            if c > abs_max {
                return Err(corrupt("secondary decoder invalid code length"));
            }
            nr[c] += 1;
        }
        let min = (1..=abs_max).find(|&i| nr[i] != 0).unwrap_or(abs_max + 1);
        let max = (1..=abs_max).rev().find(|&i| nr[i] != 0).unwrap_or(0);
        let mut d = Self {
            inorder: vec![0; clen.len()],
            coded: 0,
            base: [0; TOTAL_CODES + 1],
            limit: [0; TOTAL_CODES + 1],
            min,
            max,
        };
        if min > max {
            // No symbol has a code: any code is invalid.
            return Ok(d);
        }
        let mut tmp_base = [0usize; TOTAL_CODES + 1];
        d.limit[min] = nr[min] - 1;
        for i in min + 1..=max {
            let last_limit = (d.limit[i - 1] + 1) << 1;
            tmp_base[i] = tmp_base[i - 1] + nr[i - 1];
            d.limit[i] = (last_limit + nr[i]).wrapping_sub(1);
            d.base[i] = last_limit.wrapping_sub(tmp_base[i]);
        }
        for (sym, &l) in clen.iter().enumerate() {
            if l != 0 {
                let l = usize::from(l);
                d.inorder[tmp_base[l]] = sym as u8;
                tmp_base[l] += 1;
                d.coded += 1;
            }
        }
        Ok(d)
    }

    /// The next symbol (`djw_decode_symbol`).
    fn symbol(&self, bits: &mut Bits) -> Result<usize> {
        let mut code = 0usize;
        let mut n = 0;
        loop {
            if n == self.max {
                return Err(corrupt("secondary decoder invalid code"));
            }
            n += 1;
            code = code << 1 | usize::from(bits.bit()?);
            if n >= self.min && code <= self.limit[n] {
                break;
            }
        }
        code.checked_sub(self.base[n])
            .filter(|&offset| offset < self.coded)
            .map(|offset| usize::from(self.inorder[offset]))
            .ok_or_else(|| corrupt("secondary decoder invalid code"))
    }
}

/// Moves `mtf[i]` to the front and returns it (`djw_update_mtf`).
fn update_mtf(mtf: &mut [u8], i: usize) -> Result<u8> {
    let sym = *mtf
        .get(i)
        .ok_or_else(|| corrupt("secondary decoder invalid code"))?;
    mtf.copy_within(0..i, 1);
    mtf[0] = sym;
    Ok(sym)
}

/// Fills `values` with move-to-front values coded with runs in the 1-2
/// code (`djw_decode_1_2`). With `skip_offset`, a value whose counterpart
/// `skip_offset` earlier is 0 is 0 and not coded: a symbol unused by the
/// first group's table is unused by all of them.
fn decode_1_2(
    bits: &mut Bits,
    dec: &Decoder,
    mtf_vals: &mut [u8],
    skip_offset: usize,
    values: &mut [u8],
) -> Result<()> {
    let (mut rep, mut mtf, mut s) = (0usize, 0usize, 0u32);
    let mut n = 0;
    while n < values.len() {
        if skip_offset != 0 && n >= skip_offset && values[n - skip_offset] == 0 {
            values[n] = 0;
            n += 1;
            continue;
        }
        if rep != 0 {
            values[n] = mtf_vals[0];
            n += 1;
            rep -= 1;
            continue;
        }
        if mtf != 0 {
            values[n] = update_mtf(mtf_vals, mtf)?;
            n += 1;
            mtf = 0;
            continue;
        }
        mtf = dec.symbol(bits)?;
        if mtf <= RUN_1 {
            rep = (mtf + 1)
                .checked_shl(s)
                .filter(|&r| r <= values.len())
                .ok_or_else(|| corrupt("secondary decoder invalid repeat code"))?;
            mtf = 0;
            s += 1;
        } else {
            mtf -= 1;
            s = 0;
        }
    }
    if rep != 0 {
        return Err(corrupt("secondary decoder invalid repeat code"));
    }
    Ok(())
}

/// Decodes a section of `size` bytes from `input`, all of which it must use
/// (`xd3_decode_huff`).
pub(crate) fn decode(input: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut bits = Bits::new(input);
    let groups = bits.bits(GROUP_BITS)? + 1;
    let sector_size = if groups > 1 {
        (bits.bits(SECTORSZ_BITS)? + 1) * SECTORSZ_MULT
    } else {
        size
    };
    let sectors = 1 + (size - 1) / sector_size;

    // The code-length decoder (`djw_decode_clclen`).
    let num_codes = bits.bits(EXTRA_CODE_BITS)? + EXTRA_12OFFSET;
    let mut cl_clen = [0u8; TOTAL_CODES];
    for c in &mut cl_clen[..num_codes] {
        *c = bits.bits(CLCLEN_BITS)? as u8;
    }
    let cl_dec = Decoder::new(&cl_clen, MAX_CLCLEN)?;
    let mut cl_mtf = [0u8; TOTAL_CODES];
    cl_mtf[..CLEN_MTF.len()].copy_from_slice(&CLEN_MTF);

    // Each group's code lengths (`djw_decode_prefix`), then its decoder.
    let mut clen = vec![0u8; ALPHABET_SIZE * groups];
    decode_1_2(&mut bits, &cl_dec, &mut cl_mtf, ALPHABET_SIZE, &mut clen)?;
    let tables = clen
        .chunks(ALPHABET_SIZE)
        .map(|c| Decoder::new(c, MAX_CODELEN))
        .collect::<Result<Vec<_>>>()?;

    // The group of each sector.
    let mut selector = vec![0u8; sectors];
    if groups > 1 {
        let mut sel_clen = [0u8; MAX_GROUPS + 1];
        let mut sel_mtf = [0u8; MAX_GROUPS + 2];
        for gp in 0..=groups {
            sel_clen[gp] = bits.bits(GBCLEN_BITS)? as u8;
            sel_mtf[gp] = gp as u8;
        }
        let sel_dec = Decoder::new(&sel_clen[..=groups], MAX_GBCLEN)?;
        decode_1_2(&mut bits, &sel_dec, &mut sel_mtf, 0, &mut selector)?;
    }

    let mut out = Vec::with_capacity(size);
    for &gp in &selector {
        let table = tables
            .get(usize::from(gp))
            .ok_or_else(|| corrupt("secondary decoder invalid group"))?;
        let n = sector_size.min(size - out.len());
        for _ in 0..n {
            out.push(table.symbol(&mut bits)? as u8);
        }
    }
    if bits.used != input.len() {
        return Err(corrupt("secondary decoder finished with unused input"));
    }
    Ok(out)
}
