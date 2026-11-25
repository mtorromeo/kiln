//! CRC32 of a game file, the key of libretro-database and ScreenScraper.

use std::fs::File;
use std::path::Path;

use crate::finder::install::patch;

/// A raw ROM larger than this is not hashed: reading it from the SD card
/// takes too long, and no cartridge system Kiln knows is this large.
const MAX_RAW: u64 = 64 * 1024 * 1024;

/// The game's file as ScreenScraper wants it: CRC32 and size of the ROM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RomHash {
    pub crc: u32,
    pub size: u64,
}

/// The ROM inside a zip, from its central directory: nothing is
/// decompressed. `None` unless the zip holds one file.
pub fn zip_rom(path: &Path) -> Option<RomHash> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return None;
    }
    let mut archive = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
    if archive.len() != 1 {
        return None;
    }
    let f = archive.by_index_raw(0).ok()?;
    Some(RomHash {
        crc: f.crc32(),
        size: f.size(),
    })
}

/// The name of the one file inside the zip `path`, from its central
/// directory. `None` for another file or a zip of several files.
pub fn zip_inner_name(path: &Path) -> Option<String> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return None;
    }
    let mut archive = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
    if archive.len() != 1 {
        return None;
    }
    let f = archive.by_index_raw(0).ok()?;
    let name = f.name().ok()?.into_owned();
    Some(name)
}

/// The CRC32 values a game may be listed under: a zip's ROM, or for a raw
/// file the whole file and, when it has a copier header, the data after it.
/// Reads the whole file in the raw case, so it runs on the worker.
pub fn crcs(path: &Path) -> Vec<u32> {
    if let Some(rom) = zip_rom(path) {
        return vec![rom.crc];
    }
    let Ok(meta) = path.metadata() else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_RAW || is_archive(path) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(c) = patch::crc32_file(path, 0) {
        out.push(c);
    }
    if let Ok(skip) = patch::header_len(path)
        && skip > 0
        && let Ok(c) = patch::crc32_file(path, skip)
    {
        out.push(c);
    }
    out
}

fn is_archive(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        ["zip", "7z", "rar", "chd", "pbp", "m3u", "cue", "iso"]
            .iter()
            .any(|x| e.eq_ignore_ascii_case(x))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_the_crc_of_a_zipped_rom() {
        let dir = std::env::temp_dir().join(format!("kiln-crc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Game (USA).zip");
        let mut z = zip::ZipWriter::new(File::create(&path).unwrap());
        z.start_file("Game (USA).gb", zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"hello rom").unwrap();
        z.finish().unwrap();
        let want = crc32fast::hash(b"hello rom");
        assert_eq!(zip_rom(&path), Some(RomHash { crc: want, size: 9 }));
        assert_eq!(crcs(&path), vec![want]);

        let raw = dir.join("Game (USA).gb");
        std::fs::write(&raw, b"hello rom").unwrap();
        assert_eq!(crcs(&raw), vec![want]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
