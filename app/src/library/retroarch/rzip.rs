//! RetroArch's RZIP files, which RetroArch writes for Saves and Savestates
//! when `save_file_compression` or `savestate_file_compression` is on.
//!
//! The layout is that of `libretro-common/streams/rzip_stream.c`:
//! - a 20-byte header: `#RZIPv`, the format version, `#`, the size of an
//!   uncompressed chunk (4 bytes) and the uncompressed size of the whole
//!   file (8 bytes), both little-endian;
//! - then one record per chunk: the compressed size (4 bytes,
//!   little-endian) and that many bytes of one zlib stream.
//!
//! Version 1 chunks are zlib. RetroArch 1.22 writes only version 1. Later
//! RetroArch writes version 2, Zstandard chunks, where it has Zstandard,
//! and Kiln cannot read those. A file without the header is plain, and
//! RetroArch reads it as it is, whatever the setting.

use std::io::{self, Read as _};

/// The header's first bytes, before the version.
const MAGIC: &[u8] = b"#RZIPv";
const HEADER: usize = 20;
/// The version whose chunks are zlib streams.
const DEFLATE: u8 = 1;
/// The largest chunk RetroArch reads (`RZIP_MAX_CHUNK_SIZE`).
const MAX_CHUNK: u32 = 64 * 1024 * 1024;

/// Whether `data` starts with an RZIP header of any version.
fn has_header(data: &[u8]) -> bool {
    data.len() >= HEADER && data.starts_with(MAGIC) && data[7] == b'#'
}

/// The bytes that `data` holds: the uncompressed bytes of an RZIP file,
/// or `data` itself when it is plain. An RZIP file of a version Kiln
/// cannot read, or a damaged one, is an error, never plain bytes.
pub fn decode(data: Vec<u8>) -> io::Result<Vec<u8>> {
    if !has_header(&data) {
        return Ok(data);
    }
    let version = data[6];
    if version != DEFLATE {
        return Err(invalid(format!("RZIP version {version} is not supported")));
    }
    let le32 = |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let chunk = le32(8);
    let mut size = [0; 8];
    size.copy_from_slice(&data[12..20]);
    let size = u64::from_le_bytes(size);
    if chunk == 0 || chunk > MAX_CHUNK {
        return Err(invalid(format!("RZIP chunk size {chunk}")));
    }
    let size = usize::try_from(size).map_err(|_| invalid("RZIP file too large".into()))?;
    // The header's size is trusted only as far as the file can hold it:
    // zlib packs 1032 bytes at most into one byte.
    let mut out = Vec::with_capacity(size.min(data.len().saturating_mul(1032)));
    let mut at = HEADER;
    while out.len() < size {
        if data.len() < at + 4 {
            return Err(invalid("RZIP file cut short".into()));
        }
        let len = le32(at) as usize;
        at += 4;
        let end = at.checked_add(len).filter(|&e| e <= data.len() && len > 0);
        let end = end.ok_or_else(|| invalid("RZIP chunk cut short".into()))?;
        let before = out.len();
        flate2::read::ZlibDecoder::new(&data[at..end])
            .take(u64::from(chunk) + 1)
            .read_to_end(&mut out)?;
        let got = out.len() - before;
        if got == 0 || got > chunk as usize {
            return Err(invalid(format!("RZIP chunk of {got} bytes")));
        }
        at = end;
    }
    if out.len() != size || at != data.len() {
        return Err(invalid("RZIP size does not match its header".into()));
    }
    Ok(out)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// An RZIP file of `data` in chunks of `chunk` bytes, as RetroArch
    /// writes it.
    fn encode(data: &[u8], chunk: usize, version: u8) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend([version, b'#']);
        out.extend((chunk as u32).to_le_bytes());
        out.extend((data.len() as u64).to_le_bytes());
        for part in data.chunks(chunk) {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
            z.write_all(part).expect("deflate");
            let z = z.finish().expect("deflate");
            out.extend((z.len() as u32).to_le_bytes());
            out.extend(z);
        }
        out
    }

    #[test]
    fn plain_data_stays_as_it_is() {
        let plain = vec![0xff; 100];
        assert_eq!(decode(plain.clone()).expect("plain"), plain);
        assert_eq!(decode(b"#RZIPv".to_vec()).expect("short"), b"#RZIPv");
    }

    #[test]
    fn reads_a_savestate_of_retroarch() {
        // A Savestate that RetroArch 1.16 compressed on a Miyoo Mini Plus.
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/saves/miyoo-stock/RetroArch/.retroarch/states/Puyo Puyo.state"
        );
        let data = std::fs::read(file).expect("fixture");
        assert!(has_header(&data));
        let state = decode(data).expect("rzip");
        assert_eq!(state.len(), 26_888);
        assert_eq!(crc32fast::hash(&state), 0xd61a_3ff7);
    }

    #[test]
    fn reads_every_chunk() {
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let rzip = encode(&data, 131_072, 1);
        assert_eq!(decode(rzip).expect("rzip"), data);
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        let data = vec![7u8; 1000];
        let zstd = encode(&data, 131_072, 2);
        assert!(decode(zstd).is_err(), "version 2 is Zstandard");
        let mut cut = encode(&data, 512, 1);
        cut.truncate(cut.len() - 3);
        assert!(decode(cut).is_err());
        let mut longer = encode(&data, 512, 1);
        longer[12] = 0xff;
        assert!(decode(longer).is_err(), "size larger than the chunks");
        let mut trailing = encode(&data, 512, 1);
        trailing.push(0);
        assert!(decode(trailing).is_err());
    }
}
