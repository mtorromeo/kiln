//! PPF patches (Playstation Patch File, versions 1 to 3).
//!
//! A PPF is a list of (offset, bytes) records written over a copy of the
//! disc image. Version 2 records the image's size, and versions 2 and 3 can
//! carry 1024 bytes of the original image at 0x9320 (the primary volume
//! descriptor), which tells the right image from another. Version 3 can add
//! undo data, which is skipped. An optional FILE_ID.DIZ text ends the file.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

use crate::finder::install::patch_io::{Control, Verified, copy_files, images_len, read_images_at};

/// Where the block check's 1024 bytes are in a BIN image (and a GI one).
const BLOCK_CHECK_BIN: u64 = 0x9320;
const BLOCK_CHECK_GI: u64 = 0x80A0;
const BLOCK_LEN: usize = 1024;
const DIZ_BEGIN: &[u8] = b"@BEGIN_FILE_ID.DIZ";
const DIZ_END: &[u8] = b"@END_FILE_ID.DIZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub version: u8,
    /// Size of the image the patch was made for (version 2).
    pub image_size: Option<u64>,
    /// Offset and bytes of the original image the patch checks.
    pub block: Option<(u64, Vec<u8>)>,
    undo: bool,
    /// Where the records start and end in the patch file.
    records: (u64, u64),
}

/// Reads the header of the PPF at `path`.
pub fn header_of(path: &Path) -> anyhow::Result<Header> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    let mut head = [0u8; 60];
    let n = read_up_to(&mut f, &mut head)?;
    ensure!(n >= 56 && head.starts_with(b"PPF"), "not a PPF patch");
    let version = match &head[3..5] {
        b"10" => 1,
        b"20" => 2,
        b"30" => 3,
        _ => bail!("unknown PPF version"),
    };
    let block = |f: &mut File, at: u64, image_at: u64| -> anyhow::Result<(u64, Vec<u8>)> {
        let mut b = vec![0u8; BLOCK_LEN];
        f.read_exact_at(&mut b, at).context("patch is truncated")?;
        Ok((image_at, b))
    };
    let (image_size, block, undo, start) = match version {
        1 => (None, None, false, 56),
        2 => {
            ensure!(n >= 60, "patch is truncated");
            let size = u32::from_le_bytes(head[56..60].try_into()?);
            let b = block(&mut f, 60, BLOCK_CHECK_BIN)?;
            (Some(u64::from(size)), Some(b), false, 60 + BLOCK_LEN as u64)
        }
        _ => {
            ensure!(n >= 60, "patch is truncated");
            let at = if head[56] == 1 {
                BLOCK_CHECK_GI
            } else {
                BLOCK_CHECK_BIN
            };
            let (b, start) = if head[57] != 0 {
                (Some(block(&mut f, 60, at)?), 60 + BLOCK_LEN as u64)
            } else {
                (None, 60)
            };
            (None, b, head[58] != 0, start)
        }
    };
    let end = records_end(&mut f, len)?;
    ensure!(end >= start, "patch is truncated");
    Ok(Header {
        version,
        image_size,
        block,
        undo,
        records: (start, end),
    })
}

fn read_up_to(f: &mut File, buf: &mut [u8]) -> anyhow::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// End of the records: the start of the FILE_ID.DIZ, or the end of the file.
fn records_end(f: &mut File, len: u64) -> anyhow::Result<u64> {
    // The text is at most 3072 bytes, plus the markers and its length.
    let tail_len = len.min(8192);
    let mut tail = vec![0u8; usize::try_from(tail_len)?];
    f.read_exact_at(&mut tail, len - tail_len)?;
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).rposition(|w| w == needle);
    match (find(&tail, DIZ_BEGIN), find(&tail, DIZ_END)) {
        (Some(b), Some(e)) if e > b => Ok(len - tail_len + b as u64),
        _ => Ok(len),
    }
}

/// Checks `image`, its files read as one, against what the patch records
/// of the original image.
pub fn check(h: &Header, image: &[PathBuf]) -> anyhow::Result<Verified> {
    let mut verified = Verified::No;
    if let Some(size) = h.image_size {
        ensure!(
            images_len(image)? == size,
            "this patch is for a different version of the game (image size {size})"
        );
        verified = Verified::Yes;
    }
    if let Some((at, want)) = &h.block {
        let mut got = vec![0u8; want.len()];
        read_images_at(image, *at, &mut got).context("the image is too small for this patch")?;
        ensure!(
            got == *want,
            "this patch is for a different version of the game"
        );
        verified = Verified::Yes;
    }
    Ok(verified)
}

/// Applies the PPF at `patch` to `image`, its files read as one, writing
/// `target`.
pub fn apply(
    patch: &Path,
    image: &[PathBuf],
    target: &Path,
    ctl: &Control,
) -> anyhow::Result<Verified> {
    let h = header_of(patch)?;
    let verified = check(&h, image)?;
    let result = (|| {
        let image_len = images_len(image)?;
        // The copy is most of the work, and reports the progress.
        copy_files(image, target, ctl)?;
        let out = OpenOptions::new().write(true).open(target)?;
        let mut n = 0u32;
        records(patch, &h, |offset, data| {
            ensure!(
                offset + data.len() as u64 <= image_len,
                "the patch writes past the end of the image: it was made for another image \
                 (a single-file .bin of a multi-track disc?)"
            );
            out.write_all_at(data, offset)?;
            n = n.wrapping_add(1);
            if n.is_multiple_of(4096) {
                ctl.check()?;
            }
            Ok(())
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(target);
    }
    result.map(|()| verified)
}

/// Calls `f` with each record's offset and bytes.
fn records(
    patch: &Path,
    h: &Header,
    mut f: impl FnMut(u64, &[u8]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut file = File::open(patch)?;
    file.seek(SeekFrom::Start(h.records.0))?;
    let mut r = BufReader::new(file).take(h.records.1 - h.records.0);
    let offset_len = if h.version == 3 { 8 } else { 4 };
    let mut data = [0u8; 255];
    loop {
        let mut off = [0u8; 8];
        match r.read(&mut off[..1])? {
            0 => return Ok(()),
            _ => r
                .read_exact(&mut off[1..offset_len])
                .context("patch is truncated")?,
        }
        let mut n = [0u8; 1];
        r.read_exact(&mut n).context("patch is truncated")?;
        let n = usize::from(n[0]);
        r.read_exact(&mut data[..n]).context("patch is truncated")?;
        if h.undo {
            std::io::copy(&mut (&mut r).take(n as u64), &mut std::io::sink())?;
        }
        f(u64::from_le_bytes(off), &data[..n])?;
    }
}

/// The highest byte a patch writes, plus one: the smallest image it fits.
pub fn extent(patch: &Path) -> anyhow::Result<u64> {
    let h = header_of(patch)?;
    let mut end = 0;
    records(patch, &h, |offset, data| {
        end = end.max(offset + data.len() as u64);
        Ok(())
    })?;
    Ok(end)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("ppf-test-{}-{name}", std::process::id()));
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

    fn image() -> Vec<u8> {
        (0..0xA000u32).map(|i| (i * 31 % 253) as u8).collect()
    }

    fn diz(p: &mut Vec<u8>, len_bytes: usize) {
        let text = b"a patch";
        p.extend_from_slice(DIZ_BEGIN);
        p.extend_from_slice(text);
        p.extend_from_slice(DIZ_END);
        p.extend_from_slice(&(text.len() as u32).to_le_bytes()[..len_bytes]);
    }

    fn ppf3(img: &[u8], block: bool, undo: bool) -> Vec<u8> {
        let mut p = b"PPF30\x02".to_vec();
        p.extend_from_slice(&[b' '; 50]);
        p.extend_from_slice(&[0, u8::from(block), u8::from(undo), 0]);
        if block {
            p.extend_from_slice(&img[0x9320..0x9320 + BLOCK_LEN]);
        }
        for (off, data) in [(16u64, &b"HELLO"[..]), (0x9FF0, &b"END"[..])] {
            p.extend_from_slice(&off.to_le_bytes());
            p.push(data.len() as u8);
            p.extend_from_slice(data);
            if undo {
                let o = usize::try_from(off).unwrap();
                p.extend_from_slice(&img[o..o + data.len()]);
            }
        }
        diz(&mut p, 2);
        p
    }

    fn want(img: &[u8]) -> Vec<u8> {
        let mut w = img.to_vec();
        w[16..21].copy_from_slice(b"HELLO");
        w[0x9FF0..0x9FF3].copy_from_slice(b"END");
        w
    }

    #[test]
    fn ppf3_with_and_without_checks() {
        let d = Dir::new("v3");
        let img = image();
        let i = d.file("game.bin", &img);
        let t = d.0.join("out.bin");
        for (block, undo) in [(false, false), (true, true), (true, false), (false, true)] {
            let p = d.file("p.ppf", &ppf3(&img, block, undo));
            let v = apply(&p, std::slice::from_ref(&i), &t, &Control::default()).unwrap();
            assert_eq!(
                fs::read(&t).unwrap(),
                want(&img),
                "block {block} undo {undo}"
            );
            assert_eq!(v == Verified::Yes, block);
        }

        let mut other = img.clone();
        other[0x9400] ^= 1;
        let o = d.file("other.bin", &other);
        let p = d.file("p.ppf", &ppf3(&img, true, false));
        fs::remove_file(&t).unwrap();
        assert!(apply(&p, std::slice::from_ref(&o), &t, &Control::default()).is_err());
        assert!(!t.exists());
    }

    #[test]
    fn ppf2_checks_the_size_and_ppf1_does_not() {
        let d = Dir::new("v2");
        let img = image();
        let i = d.file("game.bin", &img);
        let t = d.0.join("out.bin");
        let mut p = b"PPF20\x01".to_vec();
        p.extend_from_slice(&[b' '; 50]);
        p.extend_from_slice(&(img.len() as u32).to_le_bytes());
        p.extend_from_slice(&img[0x9320..0x9320 + BLOCK_LEN]);
        for (off, data) in [(16u32, &b"HELLO"[..]), (0x9FF0, &b"END"[..])] {
            p.extend_from_slice(&off.to_le_bytes());
            p.push(data.len() as u8);
            p.extend_from_slice(data);
        }
        let mut with_diz = p.clone();
        diz(&mut with_diz, 4);
        let pf = d.file("p.ppf", &with_diz);
        assert_eq!(
            apply(&pf, std::slice::from_ref(&i), &t, &Control::default()).unwrap(),
            Verified::Yes
        );
        assert_eq!(fs::read(&t).unwrap(), want(&img));
        let short = d.file("short.bin", &img[..0x9800]);
        let err = apply(&pf, std::slice::from_ref(&short), &t, &Control::default()).unwrap_err();
        assert!(err.to_string().contains("different version"), "{err}");

        let mut p1 = b"PPF10\x00".to_vec();
        p1.extend_from_slice(&[b' '; 50]);
        p1.extend_from_slice(&16u32.to_le_bytes());
        p1.push(5);
        p1.extend_from_slice(b"HELLO");
        let pf = d.file("p1.ppf", &p1);
        assert_eq!(
            apply(&pf, std::slice::from_ref(&i), &t, &Control::default()).unwrap(),
            Verified::No
        );
        assert_eq!(&fs::read(&t).unwrap()[16..21], b"HELLO");
    }

    /// Reads every PPF in `$KILN_PATCH_SAMPLES` record by record.
    #[test]
    #[ignore = "needs a folder of real patches"]
    fn real_patches_parse() {
        let dir = PathBuf::from(std::env::var("KILN_PATCH_SAMPLES").expect("KILN_PATCH_SAMPLES"));
        let (mut ok, mut failed) = (0, 0);
        for e in fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            let Ok(h) = header_of(&p) else { continue };
            match extent(&p) {
                Ok(end) => {
                    ok += 1;
                    eprintln!(
                        "v{} size {:?} block {} undo {} extent {end}: {}",
                        h.version,
                        h.image_size,
                        h.block.is_some(),
                        h.undo,
                        p.display()
                    );
                }
                Err(err) => {
                    failed += 1;
                    eprintln!("FAILED {}: {err:#}", p.display());
                }
            }
        }
        eprintln!("{ok} parsed, {failed} failed");
        assert!(ok > 0);
    }

    #[test]
    fn writes_past_the_image_are_refused() {
        let d = Dir::new("past");
        let img = image();
        let i = d.file("game.bin", &img[..0x9F00]);
        let p = d.file("p.ppf", &ppf3(&img, false, false));
        let t = d.0.join("out.bin");
        let err = apply(&p, std::slice::from_ref(&i), &t, &Control::default()).unwrap_err();
        assert!(err.to_string().contains("past the end"), "{err}");
        assert!(!t.exists());
    }
}
