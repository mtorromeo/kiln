//! The game that the stock firmware's emulators start.
//!
//! Before it starts a game, the stock MainUI writes the ROM path to
//! `/proc/data`, encrypted with the RSA public key of `librsautil.so`
//! (`encrypt_path`). The firmware's own emulators (`pcsx`, `PicoDrive`,
//! `gambatte`, `sms.elf`) read the game from that file and ignore the path
//! on their command line. Without it `pcsx` opens its own folder as the
//! disc and exits. The kernel decrypts what it gets, so reading the file
//! back gives different bytes every time.
//!
//! `encrypt_path` splits the path into blocks of 128 bytes and pads the
//! last one with zeros. It raises each block to the power 65537 modulo the
//! key, big-endian, with no padding scheme. It takes 4 blocks at most and
//! writes nothing when a block is not below the modulus. The kernel needs
//! all blocks in one `write`: `cat` from a pipe gave `pcsx` a broken path.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub const PROC_DATA: &str = "/proc/data";

const BLOCK: usize = 128;
const MAX_BLOCKS: usize = 4;
const LIMBS: usize = BLOCK / 4;

/// The modulus of the key in `librsautil.so`, big-endian. The exponent is
/// 65537.
const MODULUS: [u8; BLOCK] = [
    0xa0, 0xc3, 0xe6, 0xc0, 0x10, 0xfa, 0x3f, 0x3d, 0x63, 0x5a, 0x1a, 0x3d, 0x7d, 0x46, 0x28, 0x46,
    0x68, 0xf2, 0x38, 0xa4, 0xa7, 0xfd, 0x00, 0xf8, 0xd1, 0x78, 0xc8, 0x56, 0xe8, 0x54, 0xa2, 0x06,
    0x8b, 0xcd, 0xe1, 0xb7, 0x61, 0x4f, 0x71, 0xb2, 0x5e, 0xab, 0xca, 0x27, 0x97, 0x71, 0x41, 0x84,
    0x3b, 0x8e, 0x54, 0x6c, 0x26, 0xa9, 0xf5, 0x56, 0x59, 0x21, 0x10, 0xbc, 0xdb, 0x86, 0x12, 0x8a,
    0xb7, 0x3b, 0x54, 0x61, 0x61, 0xaf, 0x59, 0x8e, 0x52, 0x46, 0x63, 0xb2, 0xaf, 0x9f, 0x56, 0x7a,
    0xbb, 0x94, 0x5d, 0x53, 0xd9, 0x92, 0x63, 0x95, 0x16, 0xf3, 0x2c, 0x20, 0xc1, 0x0b, 0xf3, 0x6c,
    0x6b, 0xe7, 0xe1, 0x82, 0x9f, 0xaf, 0xf4, 0xfd, 0xc9, 0x0c, 0xc1, 0xc0, 0xdf, 0xeb, 0xfa, 0xbc,
    0xee, 0xde, 0x7a, 0xed, 0x55, 0xee, 0xd6, 0x41, 0xc7, 0xd9, 0xc3, 0x3c, 0x48, 0x97, 0x5a, 0x01,
];

/// Writes `rom` to `/proc/data` the way the stock MainUI does.
pub fn write(rom: &Path) -> io::Result<()> {
    let data = encrypt(rom.as_os_str().as_bytes()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path does not fit the firmware's key",
        )
    })?;
    let mut file = OpenOptions::new().write(true).open(PROC_DATA)?;
    let written = file.write(&data)?;
    if written != data.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            format!("wrote {written} of {} bytes", data.len()),
        ));
    }
    Ok(())
}

/// What `encrypt_path` writes for `path`, or `None` where it writes
/// nothing.
fn encrypt(path: &[u8]) -> Option<Vec<u8>> {
    if path.is_empty() || path.len() > MAX_BLOCKS * BLOCK {
        return None;
    }
    let modulus = from_be(&MODULUS);
    let mut out = Vec::with_capacity(path.len().div_ceil(BLOCK) * BLOCK);
    for chunk in path.chunks(BLOCK) {
        let mut block = [0u8; BLOCK];
        block[..chunk.len()].copy_from_slice(chunk);
        let m = from_be(&block);
        if !less(&m, &modulus) {
            return None;
        }
        // 65537 is 2^16 + 1: 16 squares, then one more product with m.
        let mut c = m;
        for _ in 0..16 {
            c = mul_mod(&c, &c, &modulus);
        }
        c = mul_mod(&c, &m, &modulus);
        out.extend_from_slice(&to_be(&c));
    }
    Some(out)
}

/// A number below 2^1024 as 32-bit limbs, the lowest first.
type Num = [u32; LIMBS];

fn from_be(bytes: &[u8; BLOCK]) -> Num {
    let mut n = [0u32; LIMBS];
    for (i, word) in bytes.as_chunks::<4>().0.iter().rev().enumerate() {
        n[i] = u32::from_be_bytes(*word);
    }
    n
}

fn to_be(n: &Num) -> [u8; BLOCK] {
    let mut bytes = [0u8; BLOCK];
    for (i, word) in bytes.as_chunks_mut::<4>().0.iter_mut().rev().enumerate() {
        *word = n[i].to_be_bytes();
    }
    bytes
}

/// Whether `a` is below `b`, for limbs of the same length.
fn less(a: &[u32], b: &[u32]) -> bool {
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x != y {
            return x < y;
        }
    }
    false
}

/// `a * b mod m`. The product is reduced one bit at a time, from the top:
/// slow, but an encryption takes 17 of these.
fn mul_mod(a: &Num, b: &Num, m: &Num) -> Num {
    let mut product = [0u32; 2 * LIMBS];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = u64::from(x) * u64::from(y) + u64::from(product[i + j]) + carry;
            product[i + j] = t as u32;
            carry = t >> 32;
        }
        product[i + LIMBS] = carry as u32;
    }
    // r stays below 2m, which needs one limb more than m.
    let mut modulus = [0u32; LIMBS + 1];
    modulus[..LIMBS].copy_from_slice(m);
    let mut r = [0u32; LIMBS + 1];
    for bit in (0..2 * LIMBS * 32).rev() {
        let mut carry = (product[bit / 32] >> (bit % 32)) & 1;
        for limb in r.iter_mut() {
            let next = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next;
        }
        if !less(&r, &modulus) {
            let mut borrow = 0u64;
            for (x, &y) in r.iter_mut().zip(modulus.iter()) {
                let t = u64::from(*x)
                    .wrapping_sub(u64::from(y))
                    .wrapping_sub(borrow);
                *x = t as u32;
                borrow = (t >> 63) & 1;
            }
        }
    }
    let mut out = [0u32; LIMBS];
    out.copy_from_slice(&r[..LIMBS]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    // The expected bytes come from `encrypt_path` of the firmware's
    // `librsautil.so`, run on a Miyoo Mini Plus.

    #[test]
    fn encrypts_a_path_of_one_block() {
        let path = b"/mnt/SDCARD/Emu/PS/../../Roms/PS/Dragonball GT.bin";
        let expected = hex(concat!(
            "18f1154f909a18d44d72fec27dd2ca482dafd8878b5969c17b2e96a1d9b18a0e",
            "aad00f46b4660066223ae74cc1769215ff193b7f0c71840bde337f3d33dc672d",
            "02eca2aded1084d45ed88775de0b6a2870c998ceb26b27f284ebc447fc4df8c7",
            "b041e8a9f844d2a098445f81e2df947a0d482ab3cc61a24c3a1bfbb0f74008bd",
        ));
        assert_eq!(encrypt(path), Some(expected));
    }

    #[test]
    fn encrypts_a_path_of_two_blocks() {
        let path = format!("/mnt/SDCARD/Roms/GBA/{}b.gba", "a".repeat(103));
        assert_eq!(path.len(), BLOCK + 1);
        let expected = hex(concat!(
            "740eadf6a417afd55b609d2e14f601174174efd42dd6b0cf65bbad76f5ee7c49",
            "f38f9119a6f574477b81b8c465dfa0a65d36a27b4e3df12e6d3c3c94fe5838f8",
            "0afbdebd4ac80cf331aa2b115daff8609715f5328180ccf3e07eb8828aa8ebb2",
            "d2ef68c99d2e311731ce6901bce92a1fd0f42da6783e073bd39afbe8c3ac3605",
            "0629a45676c442348289ddcdc08e9f782c008d56b4b39bef413af45060d353c9",
            "8db06a991bdc3a5461709e1930aa67896e627cc059369c98bb9e25f998b32b02",
            "dde78ce50081cbf52b13c72e1ace86efc73729021e1ae3b611617d7faa7cfa8d",
            "2ebaa877ea31717d274ac47569cc3cbbfc8cf4f0e7f54b5847639c088ce3b18c",
        ));
        assert_eq!(encrypt(path.as_bytes()), Some(expected));
    }

    #[test]
    fn a_full_block_gets_no_extra_block() {
        let path = format!("/mnt/SDCARD/Roms/GBA/{}.gba", "a".repeat(103));
        assert_eq!(path.len(), BLOCK);
        assert_eq!(encrypt(path.as_bytes()).map(|d| d.len()), Some(BLOCK));
    }

    #[test]
    fn refuses_what_the_library_refuses() {
        // The second block starts with 0xc3, above the modulus's 0xa0.
        let path = format!("/mnt/SDCARD/Roms/GBA/{}é.gba", "a".repeat(107));
        assert_eq!(encrypt(path.as_bytes()), None);
        assert_eq!(encrypt(&[b'a'; MAX_BLOCKS * BLOCK + 1]), None);
        assert_eq!(encrypt(b""), None);
        assert!(encrypt(&[b'a'; MAX_BLOCKS * BLOCK]).is_some());
    }
}
