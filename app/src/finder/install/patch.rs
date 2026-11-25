//! ROM patcher: IPS, UPS and BPS, plus PPF ([`crate::finder::install::ppf`]) and
//! xdelta (the `xdelta3` crate of the workspace).
//!
//! Works file to file: GBA ROMs reach 32 MB and disc images 700 MB against
//! ~40 MB of free RAM, so the source is read with `pread` and the target goes
//! through a small write buffer. IPS, UPS and BPS patches are read into
//! memory; PPF and xdelta are read from their file.
//!
//! UPS and BPS carry the CRC32 of the source, the target and the patch, all
//! checked. IPS has no checksums: [`apply_to_rom`] checks the source against
//! the catalogue's CRC32 when there is one.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

use crate::finder::install::patch_io::{Control, Verified, copy_file, images_len};
use crate::finder::install::ppf;
use crate::finder::transport::Stopped;

/// Bytes kept in memory before the target is written out.
const OUT_BUFFER: usize = 1 << 20;
/// Largest IPS, UPS or BPS file read into memory.
const MAX_IN_MEMORY: u64 = 16 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Ips,
    Ups,
    Bps,
    Ppf,
    Vcdiff,
}

impl Format {
    pub fn detect(patch: &[u8]) -> Option<Self> {
        if patch.starts_with(b"PATCH") {
            Some(Self::Ips)
        } else if patch.starts_with(b"UPS1") {
            Some(Self::Ups)
        } else if patch.starts_with(b"BPS1") {
            Some(Self::Bps)
        } else if [&b"PPF10"[..], b"PPF20", b"PPF30"]
            .iter()
            .any(|m| patch.starts_with(m))
        {
            Some(Self::Ppf)
        } else if patch.starts_with(&xdelta3::MAGIC) {
            Some(Self::Vcdiff)
        } else {
            None
        }
    }

    /// Format of the patch file at `path`.
    pub fn of_file(path: &Path) -> anyhow::Result<Option<Self>> {
        let mut head = [0u8; 8];
        let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut n = 0;
        while n < head.len() {
            match f.read(&mut head[n..])? {
                0 => break,
                k => n += k,
            }
        }
        Ok(Self::detect(&head[..n]))
    }

    /// Whether `name` has the extension of a supported patch.
    pub fn is_patch_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        [
            ".ips", ".ups", ".bps", ".ppf", ".xdelta", ".xdelta3", ".xd3", ".vcdiff", ".delta",
        ]
        .iter()
        .any(|e| lower.ends_with(e))
    }
}

/// Applies the patch file `patch` (any format) to the disc track or ROM
/// `source`, writing `target`. Unlike [`apply_to_rom`] there are no headers
/// to strip: xdelta and PPF patches are made against the file as it is.
pub fn apply_to_track(
    patch: &Path,
    source: &Path,
    target: &Path,
    ctl: &Control,
) -> anyhow::Result<Verified> {
    apply_to_image(patch, &[source.to_owned()], target, ctl)
}

/// [`apply_to_track`] for an image whose files are read as one: the tracks
/// of a disc, for a patch made on its tracks merged in one file. IPS, UPS
/// and BPS take a single file.
pub fn apply_to_image(
    patch: &Path,
    sources: &[PathBuf],
    target: &Path,
    ctl: &Control,
) -> anyhow::Result<Verified> {
    let format = Format::of_file(patch)?.context("not a supported patch")?;
    match (format, sources) {
        (Format::Ppf, _) => ppf::apply(patch, sources, target, ctl),
        (Format::Vcdiff, _) => apply_xdelta(patch, sources, target, ctl),
        (Format::Ips | Format::Ups | Format::Bps, [source]) => {
            let len = fs::metadata(patch)?.len();
            ensure!(len <= MAX_IN_MEMORY, "the patch file is too large");
            let bytes = fs::read(patch)?;
            apply_with(&bytes, source, target, ctl)?;
            Ok(if format == Format::Ips {
                Verified::No
            } else {
                Verified::Yes
            })
        }
        _ => bail!("IPS, UPS and BPS patches for a merged disc image are not supported"),
    }
}

/// Applies the xdelta patch `patch` to `sources`, read as one file.
fn apply_xdelta(
    patch: &Path,
    sources: &[PathBuf],
    target: &Path,
    ctl: &Control,
) -> anyhow::Result<Verified> {
    let ctl = xdelta3::Control {
        stop: ctl.stop,
        progress: ctl.progress,
    };
    match xdelta3::apply(patch, sources, target, &ctl).map_err(xdelta_error)? {
        xdelta3::Checked::AllWindows => Ok(Verified::Yes),
        xdelta3::Checked::NotAll => Ok(Verified::No),
    }
}

/// An `xdelta3` error in Kiln's terms: [`Stopped`] stays recognisable, and
/// a wrong source says what it means for a game.
fn xdelta_error(e: xdelta3::Error) -> anyhow::Error {
    match e {
        xdelta3::Error::Stopped => Stopped.into(),
        xdelta3::Error::SourceTooShort => anyhow::anyhow!(
            "the patch reads past the end of the source file: it was made for another image \
             (a single-file .bin of a multi-track disc?)"
        ),
        xdelta3::Error::WrongSource(_) => anyhow::anyhow!(
            "the patched image has the wrong checksum: the patch is for a different version \
             of the game"
        ),
        e => anyhow::Error::new(e),
    }
}

/// Whether the patch file `patch` is for `image` (a track, or several read
/// as one), as far as the patch can tell without applying it: the source
/// name xdelta records, its first window's checksum, a PPF's image size and
/// block check, the bytes a PPF writes. `None` when the patch carries none
/// of these, as most PPF 3 and all IPS files.
pub fn fits_image(patch: &Path, image: &[PathBuf]) -> anyhow::Result<Option<bool>> {
    Ok(match Format::of_file(patch)? {
        Some(Format::Vcdiff) => {
            let name = match image {
                [one] => one.file_name().map(|n| n.to_string_lossy().to_lowercase()),
                _ => None,
            };
            let recorded = xdelta3::header_of(patch)
                .map_err(xdelta_error)?
                .source_name()
                .map(|s| s.to_lowercase());
            match xdelta3::probe(patch, image).map_err(xdelta_error)? {
                Some(fits) => Some(fits),
                None if recorded.is_some() && recorded == name => Some(true),
                None => None,
            }
        }
        Some(Format::Ppf) => {
            let h = ppf::header_of(patch)?;
            if h.image_size.is_some() || h.block.is_some() {
                Some(ppf::check(&h, image).is_ok())
            } else if ppf::extent(patch)? > images_len(image)? {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    })
}

/// CRC32 the patch requires of its source (UPS, BPS), if any.
pub fn source_crc(patch: &[u8]) -> Option<u32> {
    match Format::detect(patch)? {
        Format::Ips | Format::Ppf | Format::Vcdiff => None,
        Format::Ups | Format::Bps => {
            let at = patch.len().checked_sub(12)?;
            Some(u32::from_le_bytes(patch[at..at + 4].try_into().ok()?))
        }
    }
}

/// CRC32 of `path` from byte `skip` on.
pub fn crc32_file(path: &Path, skip: u64) -> anyhow::Result<u32> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(skip))?;
    let mut h = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize())
}

/// Copier/container header a ROM may carry in front of the data.
pub fn header_len(rom: &Path) -> anyhow::Result<u64> {
    let len = fs::metadata(rom)?.len();
    let mut magic = [0u8; 4];
    File::open(rom)?.read_at(&mut magic, 0)?;
    Ok(if &magic == b"NES\x1a" && len > 16 {
        16 // iNES
    } else if len % 1024 == 512 && len > 512 {
        512 // SNES copier header
    } else {
        0
    })
}

/// Applies `patch` to `rom`, writing `out`.
///
/// When the ROM has a header (iNES, SNES copier) and the expected CRC32
/// matches the ROM without it, the patch is applied to the headerless data
/// and the header is put back in front of the result.
pub fn apply_to_rom(
    patch: &[u8],
    rom: &Path,
    out: &Path,
    expected_crc: Option<u32>,
) -> anyhow::Result<Verified> {
    let format = Format::detect(patch).context("not an IPS, UPS or BPS patch")?;
    ensure!(
        matches!(format, Format::Ips | Format::Ups | Format::Bps),
        "PPF and xdelta patches are applied from their file"
    );
    let want = source_crc(patch).or(expected_crc);
    let header = header_len(rom)?;
    let mut skip = 0;
    let mut verified = Verified::No;
    if let Some(want) = want {
        if crc32_file(rom, 0)? == want {
            verified = Verified::Yes;
        } else if header > 0 && crc32_file(rom, header)? == want {
            skip = header;
            verified = Verified::Yes;
        } else if format != Format::Ips {
            bail!("this patch is for a different version of the game (CRC32 {want:08X})");
        }
    }
    if skip == 0 {
        apply(patch, rom, out)?;
        if format == Format::Ips && header == 0 && snes_header_ok(rom) && !snes_header_ok(out) {
            // Old SNES IPS patches were made for copier dumps with a 512-byte
            // header, and GoodSNES CRCs leave that header out, so the CRC
            // can't tell. Applied to a headerless ROM they land 512 bytes
            // off and overwrite the internal header: retry with one.
            apply_with_copier_header(patch, rom, out)?;
        }
        return Ok(verified);
    }
    // Strip the header, patch, then put it back.
    let tmp_src = out.with_extension("src");
    let tmp_out = out.with_extension("out");
    let result = (|| {
        copy_from(rom, skip, &tmp_src)?;
        apply(patch, &tmp_src, &tmp_out)?;
        let mut head = vec![0u8; usize::try_from(skip)?];
        File::open(rom)?.read_exact_at(&mut head, 0)?;
        let mut w = File::create(out)?;
        w.write_all(&head)?;
        std::io::copy(&mut File::open(&tmp_out)?, &mut w)?;
        anyhow::Ok(())
    })();
    let _ = fs::remove_file(&tmp_src);
    let _ = fs::remove_file(&tmp_out);
    result.map(|()| verified)
}

/// Size of a SNES copier header.
const COPIER_HEADER: usize = 512;

/// Applies `patch` as if `rom` had a (blank) copier header, keeping the
/// result only if its SNES internal header survives.
fn apply_with_copier_header(patch: &[u8], rom: &Path, out: &Path) -> anyhow::Result<()> {
    let tmp_src = out.with_extension("src");
    let tmp_out = out.with_extension("out");
    let result = (|| {
        let mut w = File::create(&tmp_src)?;
        w.write_all(&[0; COPIER_HEADER])?;
        std::io::copy(&mut File::open(rom)?, &mut w)?;
        drop(w);
        apply(patch, &tmp_src, &tmp_out)?;
        copy_from(&tmp_out, COPIER_HEADER as u64, &tmp_src)?;
        if snes_header_ok(&tmp_src) {
            fs::rename(&tmp_src, out)?;
        }
        anyhow::Ok(())
    })();
    let _ = fs::remove_file(&tmp_src);
    let _ = fs::remove_file(&tmp_out);
    result
}

/// Whether `rom` (headerless) has a plausible SNES internal header: a
/// printable title and a checksum/complement pair, at the LoROM, HiROM or
/// ExHiROM position.
fn snes_header_ok(rom: &Path) -> bool {
    let Ok(f) = File::open(rom) else {
        return false;
    };
    [0x7FC0u64, 0xFFC0, 0x40_FFC0].iter().any(|&at| {
        let mut h = [0u8; 32];
        if f.read_exact_at(&mut h, at).is_err() {
            return false;
        }
        let title_ok = h[..21].iter().all(|&c| (0x20..0x7F).contains(&c));
        let complement = u16::from_le_bytes([h[0x1C], h[0x1D]]);
        let checksum = u16::from_le_bytes([h[0x1E], h[0x1F]]);
        title_ok && complement ^ checksum == 0xFFFF
    })
}

fn copy_from(src: &Path, skip: u64, dst: &Path) -> anyhow::Result<()> {
    let mut r = File::open(src)?;
    std::io::Seek::seek(&mut r, std::io::SeekFrom::Start(skip))?;
    std::io::copy(&mut r, &mut File::create(dst)?)?;
    Ok(())
}

/// Applies `patch` to `source`, writing `target`.
pub fn apply(patch: &[u8], source: &Path, target: &Path) -> anyhow::Result<()> {
    apply_with(patch, source, target, &Control::default())
}

fn apply_with(patch: &[u8], source: &Path, target: &Path, ctl: &Control) -> anyhow::Result<()> {
    let result = match Format::detect(patch).context("not an IPS, UPS or BPS patch")? {
        Format::Ips => apply_ips(patch, source, target, ctl),
        Format::Ups => apply_ups(patch, source, target, ctl),
        Format::Bps => apply_bps(patch, source, target, ctl),
        Format::Ppf | Format::Vcdiff => bail!("PPF and xdelta patches are applied from their file"),
    };
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> anyhow::Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        let s = &self.buf[self.pos..end.context("patch is truncated")?];
        self.pos += n;
        Ok(s)
    }

    fn byte(&mut self) -> anyhow::Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    /// UPS/BPS variable-length number.
    fn number(&mut self) -> anyhow::Result<u64> {
        let mut data = 0u64;
        let mut shift = 1u64;
        loop {
            let x = self.byte()?;
            data = data
                .checked_add(
                    u64::from(x & 0x7f)
                        .checked_mul(shift)
                        .context("bad number")?,
                )
                .context("bad number")?;
            if x & 0x80 != 0 {
                return Ok(data);
            }
            shift = shift.checked_shl(7).context("bad number")?;
            data = data.checked_add(shift).context("bad number")?;
        }
    }
}

fn open_target(target: &Path) -> anyhow::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(target)
        .with_context(|| format!("creating {}", target.display()))
}

fn apply_ips(patch: &[u8], source: &Path, target: &Path, ctl: &Control) -> anyhow::Result<()> {
    copy_file(source, target, ctl)?;
    let out = OpenOptions::new().write(true).open(target)?;
    let mut r = Reader { buf: patch, pos: 5 };
    loop {
        let offset = r.bytes(3)?;
        if offset == b"EOF" {
            let rest = patch.len() - r.pos;
            if rest == 0 {
                break;
            }
            if rest == 3 {
                // Truncation extension: the target's final size.
                let t = r.bytes(3)?;
                out.set_len(u64::from(t[0]) << 16 | u64::from(t[1]) << 8 | u64::from(t[2]))?;
                break;
            }
        }
        let offset = u64::from(offset[0]) << 16 | u64::from(offset[1]) << 8 | u64::from(offset[2]);
        let size = r.bytes(2)?;
        let size = usize::from(size[0]) << 8 | usize::from(size[1]);
        if size > 0 {
            out.write_all_at(r.bytes(size)?, offset)?;
        } else {
            let run = r.bytes(2)?;
            let run = usize::from(run[0]) << 8 | usize::from(run[1]);
            let value = r.byte()?;
            out.write_all_at(&vec![value; run], offset)?;
        }
    }
    Ok(())
}

/// Checks the CRC32 footer of a UPS/BPS patch over the patch itself.
fn check_patch_crc(patch: &[u8]) -> anyhow::Result<(u32, u32)> {
    ensure!(patch.len() >= 16, "patch is truncated");
    let foot = &patch[patch.len() - 12..];
    let word = |i: usize| u32::from_le_bytes(foot[i..i + 4].try_into().expect("4 bytes"));
    ensure!(
        crc32fast::hash(&patch[..patch.len() - 4]) == word(8),
        "patch file is corrupted"
    );
    Ok((word(0), word(4)))
}

fn apply_ups(patch: &[u8], source: &Path, target: &Path, ctl: &Control) -> anyhow::Result<()> {
    let (_, target_crc) = check_patch_crc(patch)?;
    let mut r = Reader { buf: patch, pos: 4 };
    let _source_len = r.number()?;
    let target_len = r.number()?;
    // Bytes past the source's end count as zero: start from a copy, resized.
    copy_file(source, target, ctl)?;
    let out = OpenOptions::new().read(true).write(true).open(target)?;
    out.set_len(target_len)?;
    let end = patch.len() - 12;
    let mut pos = 0u64;
    let mut buf = Vec::new();
    while r.pos < end {
        pos += r.number()?;
        // A hunk: XOR bytes up to and including a zero.
        let start = r.pos;
        while r.byte()? != 0 {}
        let xor = &patch[start..r.pos];
        let n = usize::try_from((target_len.saturating_sub(pos)).min(xor.len() as u64))?;
        buf.resize(n, 0);
        out.read_exact_at(&mut buf, pos)?;
        for (b, x) in buf.iter_mut().zip(xor) {
            *b ^= x;
        }
        out.write_all_at(&buf, pos)?;
        pos += xor.len() as u64;
    }
    drop(out);
    ensure!(
        crc32_file(target, 0)? == target_crc,
        "patched ROM has the wrong checksum"
    );
    Ok(())
}

/// Sequential target writer that can read back what it wrote (BPS TargetCopy).
struct Out {
    file: File,
    buf: Vec<u8>,
    /// Target offset of `buf[0]`.
    buf_start: u64,
    crc: crc32fast::Hasher,
}

impl Out {
    fn pos(&self) -> u64 {
        self.buf_start + self.buf.len() as u64
    }

    fn write(&mut self, data: &[u8]) -> anyhow::Result<()> {
        self.crc.update(data);
        self.buf.extend_from_slice(data);
        if self.buf.len() >= OUT_BUFFER {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.file.write_all_at(&self.buf, self.buf_start)?;
        self.buf_start += self.buf.len() as u64;
        self.buf.clear();
        Ok(())
    }

    /// Reads already-written bytes at `at`.
    fn read(&self, at: u64, out: &mut [u8]) -> anyhow::Result<()> {
        let end = at + out.len() as u64;
        ensure!(end <= self.pos(), "patch reads past the written target");
        if at >= self.buf_start {
            let s = usize::try_from(at - self.buf_start)?;
            out.copy_from_slice(&self.buf[s..s + out.len()]);
        } else if end <= self.buf_start {
            self.file.read_exact_at(out, at)?;
        } else {
            let split = usize::try_from(self.buf_start - at)?;
            self.file.read_exact_at(&mut out[..split], at)?;
            let rest = out.len() - split;
            out[split..].copy_from_slice(&self.buf[..rest]);
        }
        Ok(())
    }
}

fn apply_bps(patch: &[u8], source: &Path, target: &Path, ctl: &Control) -> anyhow::Result<()> {
    let (_, target_crc) = check_patch_crc(patch)?;
    let src = File::open(source).with_context(|| format!("opening {}", source.display()))?;
    let source_size = src.metadata()?.len();
    let mut r = Reader { buf: patch, pos: 4 };
    let _source_len = r.number()?;
    let target_len = r.number()?;
    let meta = usize::try_from(r.number()?)?;
    r.bytes(meta)?;
    let mut out = Out {
        file: open_target(target)?,
        buf: Vec::with_capacity(OUT_BUFFER),
        buf_start: 0,
        crc: crc32fast::Hasher::new(),
    };
    let end = patch.len() - 12;
    let mut source_rel = 0u64;
    let mut target_rel = 0u64;
    let mut chunk = vec![0u8; 64 * 1024];
    let signed = |d: u64, base: u64| -> anyhow::Result<u64> {
        let delta = d >> 1;
        if d & 1 == 1 {
            base.checked_sub(delta)
                .context("patch seeks before the start")
        } else {
            base.checked_add(delta).context("patch seeks too far")
        }
    };
    while r.pos < end {
        if out.buf.is_empty() {
            // Just flushed: about every MiB of target.
            ctl.check()?;
            ctl.progress(out.pos(), target_len);
        }
        let data = r.number()?;
        let mut len = (data >> 2) + 1;
        ensure!(
            out.pos() + len <= target_len,
            "patch writes past the target size"
        );
        match data & 3 {
            // SourceRead: the source bytes at the same offset.
            0 => {
                let mut at = out.pos();
                ensure!(at + len <= source_size, "patch reads past the source");
                while len > 0 {
                    let n = usize::try_from(len.min(chunk.len() as u64))?;
                    src.read_exact_at(&mut chunk[..n], at)?;
                    out.write(&chunk[..n])?;
                    at += n as u64;
                    len -= n as u64;
                }
            }
            // TargetRead: bytes from the patch.
            1 => {
                let bytes = r.bytes(usize::try_from(len)?)?;
                out.write(bytes)?;
            }
            // SourceCopy: source bytes from a moving offset.
            2 => {
                source_rel = signed(r.number()?, source_rel)?;
                ensure!(
                    source_rel + len <= source_size,
                    "patch reads past the source"
                );
                while len > 0 {
                    let n = usize::try_from(len.min(chunk.len() as u64))?;
                    src.read_exact_at(&mut chunk[..n], source_rel)?;
                    out.write(&chunk[..n])?;
                    source_rel += n as u64;
                    len -= n as u64;
                }
            }
            // TargetCopy: already-written target bytes; may overlap what it writes.
            _ => {
                target_rel = signed(r.number()?, target_rel)?;
                while len > 0 {
                    let avail = out.pos().checked_sub(target_rel).filter(|&a| a > 0);
                    let avail = avail.context("patch copies from an unwritten target offset")?;
                    let n = usize::try_from(len.min(avail).min(chunk.len() as u64))?;
                    out.read(target_rel, &mut chunk[..n])?;
                    out.write(&chunk[..n])?;
                    target_rel += n as u64;
                    len -= n as u64;
                }
            }
        }
    }
    out.flush()?;
    ensure!(out.pos() == target_len, "patched ROM has the wrong size");
    ensure!(
        out.crc.clone().finalize() == target_crc,
        "patched ROM has the wrong checksum"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("patch-test-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }

        fn file(&self, name: &str, data: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, data).unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn number(mut n: u64, out: &mut Vec<u8>) {
        loop {
            let x = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(0x80 | x);
                return;
            }
            out.push(x);
            n -= 1;
        }
    }

    fn footer(mut p: Vec<u8>, source: &[u8], target: &[u8]) -> Vec<u8> {
        p.extend_from_slice(&crc32fast::hash(source).to_le_bytes());
        p.extend_from_slice(&crc32fast::hash(target).to_le_bytes());
        let crc = crc32fast::hash(&p);
        p.extend_from_slice(&crc.to_le_bytes());
        p
    }

    fn source() -> Vec<u8> {
        (0..3000u32).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[test]
    fn ips_records_rle_and_truncation() {
        let d = Dir::new("ips");
        let src = source();
        let s = d.file("s.bin", &src);
        let mut p = b"PATCH".to_vec();
        p.extend_from_slice(&[0, 0, 10, 0, 3, 1, 2, 3]); // 3 bytes at 10
        p.extend_from_slice(&[0, 0x0b, 0xb8, 0, 0, 0, 4, 9]); // RLE: 4 × 9 at 3000 (grows)
        p.extend_from_slice(b"EOF");
        let t = d.0.join("t.bin");
        apply(&p, &s, &t).unwrap();
        let mut want = src.clone();
        want[10..13].copy_from_slice(&[1, 2, 3]);
        want.extend_from_slice(&[9; 4]);
        assert_eq!(fs::read(&t).unwrap(), want);

        p.extend_from_slice(&[0, 0, 20]); // truncate to 20 bytes
        apply(&p, &s, &t).unwrap();
        assert_eq!(fs::read(&t).unwrap(), &want[..20]);
    }

    #[test]
    fn ups_xors_and_checks_crcs() {
        let d = Dir::new("ups");
        let src = source();
        let mut tgt = src.clone();
        tgt[5] ^= 0x55;
        tgt[6] ^= 0x01;
        tgt.extend_from_slice(&[7, 8]);
        let mut p = b"UPS1".to_vec();
        number(src.len() as u64, &mut p);
        number(tgt.len() as u64, &mut p);
        number(5, &mut p);
        p.extend_from_slice(&[0x55, 0x01, 0]);
        number(src.len() as u64 - 8, &mut p); // skip to the end of the source
        p.extend_from_slice(&[7, 8, 0]);
        let p = footer(p, &src, &tgt);
        let s = d.file("s.bin", &src);
        let t = d.0.join("t.bin");
        apply(&p, &s, &t).unwrap();
        assert_eq!(fs::read(&t).unwrap(), tgt);
        assert_eq!(source_crc(&p), Some(crc32fast::hash(&src)));

        let mut bad = p.clone();
        bad[6] ^= 1;
        assert!(apply(&bad, &s, &t).is_err());
        assert!(!t.exists(), "a failed patch leaves no target behind");
    }

    #[test]
    fn bps_all_actions() {
        let d = Dir::new("bps");
        let src = source();
        // target: 100 source bytes, "HELLO", 50 source bytes from 2000,
        // then a 40-byte run repeating the last 2 bytes (overlapping copy).
        let mut tgt = src[..100].to_vec();
        tgt.extend_from_slice(b"HELLO");
        tgt.extend_from_slice(&src[2000..2050]);
        for _ in 0..20 {
            let n = tgt.len();
            tgt.extend_from_slice(&[tgt[n - 2], tgt[n - 1]]);
        }
        let mut p = b"BPS1".to_vec();
        number(src.len() as u64, &mut p);
        number(tgt.len() as u64, &mut p);
        number(3, &mut p);
        p.extend_from_slice(b"m=1");
        number(99 << 2, &mut p); // SourceRead 100
        number((4 << 2) | 1, &mut p); // TargetRead 5
        p.extend_from_slice(b"HELLO");
        number((49 << 2) | 2, &mut p); // SourceCopy 50 from +2000
        number(2000 << 1, &mut p);
        number((39 << 2) | 3, &mut p); // TargetCopy 40 from 153
        number(153 << 1, &mut p);
        let p = footer(p, &src, &tgt);
        let s = d.file("s.bin", &src);
        let t = d.0.join("t.bin");
        apply(&p, &s, &t).unwrap();
        assert_eq!(fs::read(&t).unwrap(), tgt);
    }

    #[test]
    fn headered_rom_is_patched_without_its_header() {
        let d = Dir::new("hdr");
        let data = source();
        let mut rom = b"NES\x1a".to_vec();
        rom.extend_from_slice(&[0; 12]);
        rom.extend_from_slice(&data);
        let r = d.file("game.nes", &rom);
        // IPS made against the headerless ROM: offset 0 is the first data byte.
        let mut p = b"PATCH".to_vec();
        p.extend_from_slice(&[0, 0, 0, 0, 1, 0xAA]);
        p.extend_from_slice(b"EOF");
        let out = d.0.join("out.nes");
        let v = apply_to_rom(&p, &r, &out, Some(crc32fast::hash(&data))).unwrap();
        assert_eq!(v, Verified::Yes);
        let got = fs::read(&out).unwrap();
        assert_eq!(&got[..16], &rom[..16]);
        assert_eq!(got[16], 0xAA);
        assert_eq!(&got[17..], &data[1..]);

        // Unknown CRC: applied to the whole file, unverified.
        let v = apply_to_rom(&p, &r, &out, Some(1)).unwrap();
        assert_eq!(v, Verified::No);
        assert_eq!(fs::read(&out).unwrap()[0], 0xAA);
    }

    /// A 64 KiB HiROM image with a valid internal header at 0xFFC0.
    fn snes_rom() -> Vec<u8> {
        let mut rom = vec![0xA5u8; 0x10000];
        rom[0xFFC0..0xFFD5].copy_from_slice(b"TEST GAME            ");
        rom[0xFFDC..0xFFE0].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
        rom
    }

    #[test]
    fn snes_ips_for_a_headered_dump_is_shifted() {
        let d = Dir::new("snes-hdr");
        let rom = snes_rom();
        let r = d.file("game.sfc", &rom);
        // Made for a copier dump: offset 0xFFC0 is ROM offset 0xFDC0.
        let mut p = b"PATCH".to_vec();
        p.extend_from_slice(&[0x00, 0xFF, 0xC0, 0x00, 0x40]);
        p.extend_from_slice(&[0xEA; 0x40]);
        p.extend_from_slice(b"EOF");
        let out = d.0.join("out.sfc");
        apply_to_rom(&p, &r, &out, Some(crc32fast::hash(&rom))).unwrap();
        let got = fs::read(&out).unwrap();
        assert_eq!(got.len(), rom.len());
        assert_eq!(&got[0xFDC0..0xFE00], &[0xEA; 0x40]);
        assert_eq!(&got[0xFFC0..0xFFE0], &rom[0xFFC0..0xFFE0]);
    }

    #[test]
    fn snes_ips_for_a_headerless_dump_is_kept() {
        let d = Dir::new("snes-plain");
        let rom = snes_rom();
        let r = d.file("game.sfc", &rom);
        // Writes code below the header and renames the title: header still valid.
        let mut p = b"PATCH".to_vec();
        p.extend_from_slice(&[0x00, 0x10, 0x00, 0x00, 0x02, 0x60, 0x60]);
        p.extend_from_slice(&[0x00, 0xFF, 0xC0, 0x00, 0x04, b'E', b'N', b'G', b' ']);
        p.extend_from_slice(b"EOF");
        let out = d.0.join("out.sfc");
        apply_to_rom(&p, &r, &out, None).unwrap();
        let got = fs::read(&out).unwrap();
        assert_eq!(&got[0x1000..0x1002], &[0x60, 0x60]);
        assert_eq!(&got[0xFFC0..0xFFC4], b"ENG ");
    }

    #[test]
    fn bps_for_another_rom_is_refused() {
        let d = Dir::new("wrong");
        let src = source();
        let mut p = b"BPS1".to_vec();
        number(10, &mut p);
        number(10, &mut p);
        number(0, &mut p);
        let p = footer(p, b"other", b"x");
        let r = d.file("game.gba", &src);
        let err = apply_to_rom(&p, &r, &d.0.join("o"), None).unwrap_err();
        assert!(err.to_string().contains("different version"), "{err}");
    }
}
