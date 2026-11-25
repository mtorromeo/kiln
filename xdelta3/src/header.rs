//! The file header and VCDIFF integers.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use crate::{Error, Result, corrupt, io_at};

/// The first three bytes of a VCDIFF file.
pub const MAGIC: [u8; 3] = [0xD6, 0xC3, 0xC4];

const VCD_DECOMPRESS: u8 = 0x01;
const VCD_CODETABLE: u8 = 0x02;
const VCD_APPHEADER: u8 = 0x04;

/// The file header.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Header {
    /// Secondary compressor id (xdelta3: 1 DJW, 2 LZMA, 16 FGK).
    pub secondary: Option<u8>,
    pub app_header: Option<Vec<u8>>,
}

impl Header {
    /// Name of the source file xdelta3 recorded in its application header
    /// (`target/compression/source/compression`), if any.
    pub fn source_name(&self) -> Option<String> {
        let app = String::from_utf8_lossy(self.app_header.as_deref()?).into_owned();
        let parts: Vec<&str> = app.split('/').collect();
        // Names can't hold '/', but paths on Windows used '\\'.
        let name = parts.get(2).filter(|s| !s.is_empty())?;
        Some(name.rsplit('\\').next().unwrap_or(name).to_owned())
    }
}

pub(crate) fn byte(r: &mut impl Read) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)
        .map_err(|_| corrupt("patch is truncated"))?;
    Ok(b[0])
}

/// VCDIFF integer: base 128, most significant digit first.
pub(crate) fn int(r: &mut impl Read) -> Result<u64> {
    let mut v = 0u64;
    for _ in 0..10 {
        let b = byte(r)?;
        v = v
            .checked_mul(128)
            .and_then(|v| v.checked_add(u64::from(b & 0x7f)))
            .ok_or_else(|| corrupt("bad number in patch"))?;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(corrupt("bad number in patch"))
}

/// [`int`] from a section in memory.
pub(crate) fn int_in(s: &mut &[u8]) -> Result<u64> {
    int(s).map_err(|_| corrupt("bad instruction or address section"))
}

/// Reads the file header.
pub fn read_header(r: &mut impl Read) -> Result<Header> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)
        .map_err(|_| corrupt("patch is truncated"))?;
    if magic[..3] != MAGIC {
        return Err(corrupt("not a VCDIFF patch"));
    }
    if magic[3] != 0 {
        return Err(corrupt(format!("unknown VCDIFF version {}", magic[3])));
    }
    let ind = byte(r)?;
    let mut h = Header::default();
    if ind & VCD_DECOMPRESS != 0 {
        h.secondary = Some(byte(r)?);
    }
    if ind & VCD_CODETABLE != 0 {
        return Err(Error::Unsupported(
            "this xdelta patch uses its own code table, which is not supported".into(),
        ));
    }
    if ind & VCD_APPHEADER != 0 {
        let n = int(r)?;
        if n > 64 << 10 {
            return Err(corrupt("patch header is too long"));
        }
        let mut app = vec![0u8; n as usize];
        r.read_exact(&mut app)
            .map_err(|_| corrupt("patch is truncated"))?;
        h.app_header = Some(app);
    }
    Ok(h)
}

/// Reads the header of the patch file at `path`.
pub fn header_of(path: &Path) -> Result<Header> {
    let f = File::open(path).map_err(|e| io_at(path, e))?;
    read_header(&mut BufReader::new(f))
}
