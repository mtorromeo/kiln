//! The windows: instructions, copies from the source and the target, and
//! the checksums.

use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::header::{byte, header_of, int, int_in, read_header};
use crate::secondary::{self, Secondary};
use crate::source::Source;
use crate::{Control, Error, Result, corrupt, io_at};

/// Largest target window or section accepted, to keep memory bounded.
/// xdelta3 makes 8 MB windows; the sections of the real patches tried were
/// at most 1.1 MB.
const MAX_WINDOW: u64 = 16 << 20;

const VCD_SOURCE: u8 = 0x01;
const VCD_TARGET: u8 = 0x02;
const VCD_ADLER32: u8 = 0x04;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Noop,
    Add,
    Run,
    Copy(u8),
}

#[derive(Clone, Copy)]
struct Inst {
    op: Op,
    size: u8,
}

const NOOP: Inst = Inst {
    op: Op::Noop,
    size: 0,
};

/// RFC 3284's default code table.
fn code_table() -> [[Inst; 2]; 256] {
    let mut t = [[NOOP; 2]; 256];
    let mut i = 0;
    let mut push = |a: Inst, b: Inst| {
        t[i] = [a, b];
        i += 1;
    };
    let add = |size| Inst { op: Op::Add, size };
    let copy = |size, mode| Inst {
        op: Op::Copy(mode),
        size,
    };
    push(
        Inst {
            op: Op::Run,
            size: 0,
        },
        NOOP,
    );
    for size in 0..=17 {
        push(add(size), NOOP);
    }
    for mode in 0..9 {
        push(copy(0, mode), NOOP);
        for size in 4..=18 {
            push(copy(size, mode), NOOP);
        }
    }
    for mode in 0..6 {
        for a in 1..=4 {
            for c in 4..=6 {
                push(add(a), copy(c, mode));
            }
        }
    }
    for mode in 6..9 {
        for a in 1..=4 {
            push(add(a), copy(4, mode));
        }
    }
    for mode in 0..9 {
        push(copy(4, mode), add(1));
    }
    assert_eq!(i, 256);
    t
}

const S_NEAR: usize = 4;
const S_SAME: usize = 3;

struct AddrCache {
    near: [u64; S_NEAR],
    next: usize,
    same: Vec<u64>,
}

impl AddrCache {
    fn new() -> Self {
        Self {
            near: [0; S_NEAR],
            next: 0,
            same: vec![0; S_SAME * 256],
        }
    }

    fn reset(&mut self) {
        self.near = [0; S_NEAR];
        self.next = 0;
        self.same.fill(0);
    }

    fn decode(&mut self, here: u64, mode: u8, addrs: &mut &[u8]) -> Result<u64> {
        let mode = usize::from(mode);
        let addr = match mode {
            0 => int_in(addrs)?,
            1 => here
                .checked_sub(int_in(addrs)?)
                .ok_or_else(|| corrupt("bad copy address"))?,
            m if m < 2 + S_NEAR => self.near[m - 2]
                .checked_add(int_in(addrs)?)
                .ok_or_else(|| corrupt("bad copy address"))?,
            m if m < 2 + S_NEAR + S_SAME => {
                let (&b, rest) = addrs
                    .split_first()
                    .ok_or_else(|| corrupt("address section is truncated"))?;
                *addrs = rest;
                self.same[(m - 2 - S_NEAR) * 256 + usize::from(b)]
            }
            _ => return Err(corrupt("bad copy mode")),
        };
        self.near[self.next] = addr;
        self.next = (self.next + 1) % S_NEAR;
        let n = self.same.len() as u64;
        self.same[(addr % n) as usize] = addr;
        Ok(addr)
    }
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    b << 16 | a
}

/// Whether every window of a decoded patch had a checksum, so that the
/// whole target was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    AllWindows,
    NotAll,
}

/// Outcome of [`decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decoded {
    /// Whether every window had a checksum.
    Done(bool),
    /// [`Limit::FirstWindow`]: whether the first window's Adler-32 matched
    /// (`None` when the patch has none).
    FirstWindow(Option<bool>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limit {
    All,
    /// Decode the first window only, without writing it, to probe the source.
    FirstWindow,
    /// Decode every window without checksums or writing: checks the
    /// patch's structure against any source.
    Unchecked,
}

/// Applies the patch at `patch` to `sources`, read as one file, writing
/// `target`. On an error the target is removed.
pub fn apply(patch: &Path, sources: &[PathBuf], target: &Path, ctl: &Control) -> Result<Checked> {
    let out = File::create(target).map_err(|e| io_at(target, e))?;
    let result = decode(patch, sources, Some(&out), Limit::All, ctl).map(|d| match d {
        Decoded::Done(true) => Checked::AllWindows,
        _ => Checked::NotAll,
    });
    if result.is_err() {
        drop(out);
        let _ = std::fs::remove_file(target);
    }
    result
}

/// Whether the patch's first window decodes against `sources` with a
/// matching checksum: `None` when the patch carries no checksums. A patch
/// this decoder can't read is an error, not a mismatch.
pub fn probe(patch: &Path, sources: &[PathBuf]) -> Result<Option<bool>> {
    secondary::check_supported(header_of(patch)?.secondary)?;
    match decode(
        patch,
        sources,
        None,
        Limit::FirstWindow,
        &Control::default(),
    ) {
        Ok(Decoded::FirstWindow(m)) => Ok(m),
        Ok(Decoded::Done(_)) => Ok(None),
        // Reads outside the source, or nonsense from it: not this one.
        Err(Error::WrongSource(_) | Error::SourceTooShort | Error::Corrupt(_)) => Ok(Some(false)),
        Err(e) => Err(e),
    }
}

/// Decodes every window of `patch` against `source` without checking or
/// writing anything: the sections must line up with the windows. For tests
/// on real patches whose source is not at hand.
pub fn check_structure(patch: &Path, source: &Path) -> Result<()> {
    decode(
        patch,
        &[source.to_owned()],
        None,
        Limit::Unchecked,
        &Control::default(),
    )
    .map(|_| ())
}

/// Largest target window and section of `patch`, without decoding it.
pub fn window_sizes(patch: &Path) -> Result<(u64, u64)> {
    let mut r = BufReader::new(File::open(patch).map_err(|e| io_at(patch, e))?);
    read_header(&mut r)?;
    let (mut window, mut section) = (0, 0);
    while let Ok(ind) = byte(&mut r) {
        if ind & (VCD_SOURCE | VCD_TARGET) != 0 {
            int(&mut r)?;
            int(&mut r)?;
        }
        int(&mut r)?;
        window = window.max(int(&mut r)?);
        byte(&mut r)?;
        let lens = [int(&mut r)?, int(&mut r)?, int(&mut r)?];
        if ind & VCD_ADLER32 != 0 {
            r.read_exact(&mut [0u8; 4])?;
        }
        for len in lens {
            section = section.max(len);
            std::io::copy(&mut (&mut r).take(len), &mut std::io::sink())?;
        }
    }
    Ok((window, section))
}

fn decode(
    patch: &Path,
    sources: &[PathBuf],
    out: Option<&File>,
    limit: Limit,
    ctl: &Control,
) -> Result<Decoded> {
    let pf = File::open(patch).map_err(|e| io_at(patch, e))?;
    let patch_len = pf.metadata()?.len();
    let mut r = CountingReader {
        inner: BufReader::with_capacity(64 << 10, pf),
        pos: 0,
    };
    let header = read_header(&mut r)?;
    secondary::check_supported(header.secondary)?;
    let mut src = Source::open(sources)?;
    let table = code_table();
    let mut cache = AddrCache::new();
    let mut written = 0u64;
    let mut all_checked = true;
    let mut streams: [Option<Secondary>; 3] = [None, None, None];
    let mut window = Vec::new();
    let (mut data, mut inst, mut addr) = (Vec::new(), Vec::new(), Vec::new());
    loop {
        let ind = match byte(&mut r) {
            Ok(b) => b,
            Err(_) if r.pos == patch_len => break,
            Err(e) => return Err(e),
        };
        ctl.check()?;
        if ind & !0x07 != 0 || (ind & VCD_SOURCE != 0 && ind & VCD_TARGET != 0) {
            return Err(corrupt("bad window indicator"));
        }
        let (seg_len, seg_pos) = if ind & (VCD_SOURCE | VCD_TARGET) != 0 {
            (int(&mut r)?, int(&mut r)?)
        } else {
            (0, 0)
        };
        let _delta_len = int(&mut r)?;
        let target_len = int(&mut r)?;
        if target_len > MAX_WINDOW {
            return Err(corrupt("patch window is too large"));
        }
        let delta_ind = byte(&mut r)?;
        if delta_ind & !0x07 != 0 {
            return Err(corrupt("bad delta indicator"));
        }
        if delta_ind != 0 && header.secondary.is_none() {
            return Err(corrupt(
                "patch sections are compressed but the header names no compressor",
            ));
        }
        let data_len = int(&mut r)?;
        let inst_len = int(&mut r)?;
        let addr_len = int(&mut r)?;
        if data_len.max(inst_len).max(addr_len) > MAX_WINDOW {
            return Err(corrupt("patch window is too large"));
        }
        let checksum = if ind & VCD_ADLER32 != 0 {
            let mut b = [0u8; 4];
            r.read_exact(&mut b)
                .map_err(|_| corrupt("patch is truncated"))?;
            Some(u32::from_be_bytes(b))
        } else {
            None
        };
        for (k, buf, len) in [
            (0, &mut data, data_len),
            (1, &mut inst, inst_len),
            (2, &mut addr, addr_len),
        ] {
            buf.resize(len as usize, 0);
            r.read_exact(buf)
                .map_err(|_| corrupt("patch is truncated"))?;
            let Some(id) = header.secondary else {
                continue;
            };
            let compressed = delta_ind & (1 << k) != 0;
            if !compressed && !Secondary::follows_skipped(id) {
                continue;
            }
            let stream = match &mut streams[k] {
                Some(s) => s,
                slot => slot.insert(Secondary::new(id)?),
            };
            if compressed {
                *buf = stream.decode(buf, MAX_WINDOW)?;
            } else {
                stream.skipped(buf);
            }
        }
        // The source segment is read as the copies need it, because xdelta3
        // makes it as large as the whole source. It comes from the source
        // file, or from the target written so far.
        let mut target_seg = None;
        if ind & VCD_SOURCE != 0 && seg_pos + seg_len > src.len {
            return Err(Error::SourceTooShort);
        }
        if ind & VCD_TARGET != 0 {
            if seg_pos + seg_len > written {
                return Err(corrupt("bad target segment"));
            }
            if limit != Limit::Unchecked {
                let out = out.ok_or_else(|| corrupt("patch copies from the target"))?;
                target_seg = Some(Source::new(vec![out.try_clone()?])?);
            }
        }
        window.clear();
        window.reserve(target_len as usize);
        cache.reset();
        let (mut d, mut ins, mut ad) = (&data[..], &inst[..], &addr[..]);
        while let Some((&code, rest)) = ins.split_first() {
            ins = rest;
            for i in table[usize::from(code)] {
                if i.op == Op::Noop {
                    continue;
                }
                let size = if i.size == 0 {
                    int_in(&mut ins)?
                } else {
                    u64::from(i.size)
                };
                if window.len() as u64 + size > target_len {
                    return Err(corrupt("patch writes past the target window"));
                }
                let size = size as usize;
                match i.op {
                    Op::Add => {
                        if size > d.len() {
                            return Err(corrupt("data section is truncated"));
                        }
                        window.extend_from_slice(&d[..size]);
                        d = &d[size..];
                    }
                    Op::Run => {
                        let (&b, rest) = d
                            .split_first()
                            .ok_or_else(|| corrupt("data section is truncated"))?;
                        d = rest;
                        window.resize(window.len() + size, b);
                    }
                    Op::Copy(mode) => {
                        let here = seg_len + window.len() as u64;
                        let a = cache.decode(here, mode, &mut ad)?;
                        if a >= here {
                            return Err(corrupt("bad copy address"));
                        }
                        if a < seg_len {
                            let from_seg = size.min((seg_len - a) as usize);
                            let at = window.len();
                            window.resize(at + from_seg, 0);
                            match &mut target_seg {
                                Some(t) => t.read(seg_pos + a, &mut window[at..])?,
                                None if ind & VCD_TARGET != 0 => {} // Unchecked
                                None => src.read(seg_pos + a, &mut window[at..])?,
                            }
                            // A copy may run on from the segment into the window.
                            for k in 0..size - from_seg {
                                let b = window[k];
                                window.push(b);
                            }
                        } else {
                            // May overlap what it writes: byte by byte.
                            let from = (a - seg_len) as usize;
                            for k in 0..size {
                                let b = window[from + k];
                                window.push(b);
                            }
                        }
                    }
                    Op::Noop => unreachable!(),
                }
            }
        }
        if window.len() as u64 != target_len || !d.is_empty() || !ad.is_empty() {
            return Err(corrupt("patch window has the wrong size"));
        }
        let ok = checksum.map(|c| adler32(&window) == c);
        all_checked &= ok.is_some();
        match limit {
            Limit::FirstWindow => return Ok(Decoded::FirstWindow(ok)),
            Limit::Unchecked => {
                written += target_len;
                continue;
            }
            Limit::All => {}
        }
        if ok == Some(false) {
            return Err(Error::WrongSource(
                "the patched file has the wrong checksum: the patch is for another source".into(),
            ));
        }
        let out = out.ok_or_else(|| corrupt("no target"))?;
        out.write_all_at(&window, written)?;
        written += target_len;
        ctl.progress(r.pos, patch_len);
    }
    if let Some(mut out) = out {
        out.flush()?;
    }
    Ok(Decoded::Done(all_checked))
}

struct CountingReader<R> {
    inner: R,
    pos: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let d =
                std::env::temp_dir().join(format!("xdelta3-test-{}-{name}", std::process::id()));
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

    fn put_int(mut n: u64, out: &mut Vec<u8>) {
        let mut digits = vec![(n & 0x7f) as u8];
        n >>= 7;
        while n > 0 {
            digits.push((n & 0x7f) as u8 | 0x80);
            n >>= 7;
        }
        digits.reverse();
        out.extend_from_slice(&digits);
    }

    /// One window: `inst` and `addr` are raw sections.
    struct Window {
        source: Option<(u64, u64)>,
        target_len: u64,
        data: Vec<u8>,
        inst: Vec<u8>,
        addr: Vec<u8>,
        adler: Option<u32>,
    }

    fn encode(app: Option<&[u8]>, windows: &[Window]) -> Vec<u8> {
        let mut p = vec![0xD6, 0xC3, 0xC4, 0];
        p.push(if app.is_some() { 0x04 } else { 0 });
        if let Some(app) = app {
            put_int(app.len() as u64, &mut p);
            p.extend_from_slice(app);
        }
        for w in windows {
            let mut ind = 0;
            if w.source.is_some() {
                ind |= VCD_SOURCE;
            }
            if w.adler.is_some() {
                ind |= VCD_ADLER32;
            }
            p.push(ind);
            if let Some((len, pos)) = w.source {
                put_int(len, &mut p);
                put_int(pos, &mut p);
            }
            let mut body = Vec::new();
            put_int(w.target_len, &mut body);
            body.push(0);
            put_int(w.data.len() as u64, &mut body);
            put_int(w.inst.len() as u64, &mut body);
            put_int(w.addr.len() as u64, &mut body);
            if let Some(a) = w.adler {
                body.extend_from_slice(&a.to_be_bytes());
            }
            body.extend_from_slice(&w.data);
            body.extend_from_slice(&w.inst);
            body.extend_from_slice(&w.addr);
            put_int(body.len() as u64, &mut p);
            p.extend_from_slice(&body);
        }
        p
    }

    fn source() -> Vec<u8> {
        (0..5000u32).map(|i| (i * 13 % 251) as u8).collect()
    }

    #[test]
    fn code_table_matches_the_rfc() {
        let t = code_table();
        assert!(t[0][0].op == Op::Run && t[0][0].size == 0);
        assert!(t[1][0].op == Op::Add && t[1][0].size == 0);
        assert!(t[18][0].op == Op::Add && t[18][0].size == 17);
        assert!(t[19][0].op == Op::Copy(0) && t[19][0].size == 0);
        assert!(t[20][0].op == Op::Copy(0) && t[20][0].size == 4);
        assert!(t[162][0].op == Op::Copy(8) && t[162][0].size == 18);
        let i = t[163];
        assert!(i[0].op == Op::Add && i[0].size == 1 && i[1].op == Op::Copy(0) && i[1].size == 4);
        let i = t[247];
        assert!(i[0].op == Op::Copy(0) && i[0].size == 4 && i[1].op == Op::Add && i[1].size == 1);
        let i = t[255];
        assert!(i[0].op == Op::Copy(8) && i[1].op == Op::Add);
    }

    #[test]
    fn decodes_add_run_copies_and_checks_adler() {
        let d = Dir::new("all");
        let src = source();
        // Window 1 (source 1000..3000): COPY 100 from seg 0 (mode 0, size
        // in inst), ADD "HI", RUN 5 × 7, COPY 20 from target-window 2
        // (overlapping, mode 1 HERE), COPY 4 from seg 500 via code 247
        // (COPY 4 mode 0 + ADD 1 "Z").
        let mut want = src[1000..1100].to_vec();
        want.extend_from_slice(b"HI");
        want.extend_from_slice(&[7; 5]);
        for k in 0..20 {
            let b = want[2 + k];
            want.push(b);
        }
        want.extend_from_slice(&src[1500..1504]);
        want.push(b'Z');
        let mut inst = vec![19];
        put_int(100, &mut inst);
        inst.push(3); // ADD size 2
        inst.push(0); // RUN size 0
        put_int(5, &mut inst);
        inst.push(19 + 16); // COPY size 0 mode 1
        put_int(20, &mut inst);
        inst.push(247);
        let mut addr = Vec::new();
        put_int(0, &mut addr); // self 0
        // HERE: here is 2000 + 107 and the address 2000 + 2, so 105 back.
        put_int(105, &mut addr);
        put_int(500, &mut addr);
        let mut data = b"HI".to_vec();
        data.push(7);
        data.push(b'Z');
        // Window 2: no source, ADD 3.
        let w2 = Window {
            source: None,
            target_len: 3,
            data: b"end".to_vec(),
            inst: vec![4],
            addr: vec![],
            adler: Some(adler32(b"end")),
        };
        let p = encode(
            Some(b"out.bin//in.bin/"),
            &[
                Window {
                    source: Some((2000, 1000)),
                    target_len: want.len() as u64,
                    data,
                    inst,
                    addr,
                    adler: Some(adler32(&want)),
                },
                w2,
            ],
        );
        let pf = d.file("p.xdelta", &p);
        let s = d.file("s.bin", &src);
        let t = d.0.join("t.bin");
        apply(&pf, std::slice::from_ref(&s), &t, &Control::default()).unwrap();
        let mut full = want.clone();
        full.extend_from_slice(b"end");
        assert_eq!(fs::read(&t).unwrap(), full);
        assert_eq!(
            header_of(&pf).unwrap().source_name().as_deref(),
            Some("in.bin")
        );
        assert_eq!(probe(&pf, std::slice::from_ref(&s)).unwrap(), Some(true));

        // The same source in two files, read as one.
        let parts = [d.file("a.bin", &src[..1200]), d.file("b.bin", &src[1200..])];
        let t2 = d.0.join("t2.bin");
        apply(&pf, &parts, &t2, &Control::default()).unwrap();
        assert_eq!(fs::read(&t2).unwrap(), full);

        let other = d.file("o.bin", &vec![0u8; 5000]);
        assert_eq!(
            probe(&pf, std::slice::from_ref(&other)).unwrap(),
            Some(false)
        );
        assert!(apply(&pf, std::slice::from_ref(&other), &t, &Control::default()).is_err());
        assert!(!t.exists(), "a failed patch leaves no target behind");

        let short = d.file("short.bin", &src[..2500]);
        let err = apply(&pf, std::slice::from_ref(&short), &t, &Control::default()).unwrap_err();
        assert!(matches!(err, Error::SourceTooShort), "{err}");
    }

    #[test]
    fn stop_leaves_no_target() {
        let d = Dir::new("stop");
        let src = source();
        let p = encode(
            None,
            &[Window {
                source: None,
                target_len: 1,
                data: b"x".to_vec(),
                inst: vec![2],
                addr: vec![],
                adler: None,
            }],
        );
        let pf = d.file("p.xdelta", &p);
        let s = d.file("s.bin", &src);
        let t = d.0.join("t.bin");
        let stop = std::sync::atomic::AtomicBool::new(true);
        let ctl = Control {
            stop: Some(&stop),
            ..Control::default()
        };
        assert!(matches!(
            apply(&pf, std::slice::from_ref(&s), &t, &ctl),
            Err(Error::Stopped)
        ));
        assert!(!t.exists());
    }

    #[test]
    fn unknown_compressors_are_unsupported() {
        let d = Dir::new("sec");
        let pf = d.file("p.xdelta", &[0xD6, 0xC3, 0xC4, 0, 0x01, 99]);
        let s = d.file("s.bin", b"x");
        let err = apply(
            &pf,
            std::slice::from_ref(&s),
            &d.0.join("t"),
            &Control::default(),
        )
        .unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
        let err = probe(&pf, std::slice::from_ref(&s)).unwrap_err();
        assert!(
            matches!(err, Error::Unsupported(_)),
            "a probe reports it too: {err}"
        );
    }
}
