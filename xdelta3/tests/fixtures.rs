//! Patches made by xdelta3 3.1.0 (`tests/data/make-fixtures.sh`) from
//! `source.bin` to `target.bin`, one per secondary compressor.

use std::fs;
use std::path::{Path, PathBuf};

use xdelta3::{Checked, Control, Error, apply, header_of, probe};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn out(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("xdelta3-fixture-{}-{name}", std::process::id()))
}

fn check(name: &str, secondary: Option<u8>) {
    let patch = data(&format!("{name}.xdelta"));
    assert_eq!(header_of(&patch).unwrap().secondary, secondary);
    let target = out(name);
    let checked = apply(&patch, &[data("source.bin")], &target, &Control::default())
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(checked, Checked::AllWindows);
    let got = fs::read(&target).unwrap();
    let _ = fs::remove_file(&target);
    assert!(
        got == fs::read(data("target.bin")).unwrap(),
        "{name}: the patched file differs from target.bin"
    );
    assert_eq!(probe(&patch, &[data("source.bin")]).unwrap(), Some(true));
    assert_eq!(
        probe(&patch, &[data("target.bin")]).unwrap(),
        Some(false),
        "{name}: another source"
    );
}

#[test]
fn no_secondary_compression() {
    check("none", None);
}

#[test]
fn lzma() {
    check("lzma", Some(2));
}

#[test]
fn djw() {
    check("djw", Some(1));
}

/// xdelta3 3.1.0 can't decode this one itself: its encoder runs every
/// section through FGK, and sends some uncompressed, but its decoder's tree
/// misses those.
#[test]
fn fgk() {
    check("fgk", Some(16));
}

#[test]
fn a_wrong_source_is_refused() {
    let target = out("wrong");
    let err = apply(
        &data("djw.xdelta"),
        &[data("target.bin")],
        &target,
        &Control::default(),
    )
    .unwrap_err();
    assert!(matches!(err, Error::WrongSource(_)), "{err}");
    assert!(!target.exists(), "a failed patch leaves no target behind");
}

#[test]
fn damaged_sections_are_errors_not_panics() {
    for name in ["djw", "fgk", "lzma"] {
        let patch = fs::read(data(&format!("{name}.xdelta"))).unwrap();
        for at in (40..patch.len()).step_by(97) {
            for flip in [0x01u8, 0x80, 0xFF] {
                let mut bad = patch.clone();
                bad[at] ^= flip;
                let p = out(&format!("bad-{name}"));
                fs::write(&p, &bad).unwrap();
                let t = out(&format!("bad-{name}-out"));
                let _ = apply(&p, &[data("source.bin")], &t, &Control::default());
                let _ = fs::remove_file(&t);
                let _ = fs::remove_file(&p);
            }
        }
    }
}

/// Decodes every xdelta file in `$XDELTA3_SAMPLES` against a blank source:
/// the sections must line up with the windows.
#[test]
#[ignore = "needs a folder of real patches"]
fn real_patches_decode() {
    let dir = PathBuf::from(std::env::var("XDELTA3_SAMPLES").expect("XDELTA3_SAMPLES"));
    let src = out("blank.bin");
    fs::File::create(&src).unwrap().set_len(1 << 30).unwrap();
    let (mut ok, mut failed) = (0, Vec::new());
    let (mut largest, mut largest_section) = ((0, 0), 0);
    for e in fs::read_dir(&dir).unwrap().flatten() {
        let p = e.path();
        let Ok(h) = header_of(&p) else { continue };
        if let Ok((w, sec)) = xdelta3::window_sizes(&p) {
            largest = largest.max((w, sec));
            largest_section = largest_section.max(sec);
        }
        match xdelta3::check_structure(&p, &src) {
            Ok(()) => ok += 1,
            Err(err) => failed.push(format!("{} ({:?}): {err}", p.display(), h.secondary)),
        }
    }
    let _ = fs::remove_file(&src);
    eprintln!("{ok} decoded; largest window {largest:?}, largest section {largest_section}");
    for f in &failed {
        eprintln!("FAILED {f}");
    }
    assert!(ok > 0);
}

/// Applies `$XDELTA3_PATCH` to `$XDELTA3_SOURCE` and compares the result
/// with `$XDELTA3_TARGET`.
#[test]
#[ignore = "needs XDELTA3_PATCH, XDELTA3_SOURCE and XDELTA3_TARGET"]
fn decode_from_env() {
    let var = |v| PathBuf::from(std::env::var(v).expect(v));
    let target = out("env");
    let r = apply(
        &var("XDELTA3_PATCH"),
        &[var("XDELTA3_SOURCE")],
        &target,
        &Control::default(),
    );
    let same = r.is_ok() && fs::read(&target).unwrap() == fs::read(var("XDELTA3_TARGET")).unwrap();
    let _ = fs::remove_file(&target);
    assert!(same, "{r:?}");
}
