//! The size of gpSP's own save file (see [`super::SaveAdapter::GpspSav`]).
//!
//! gpSP keeps the battery RAM of every game in one 128 KiB buffer, filled
//! with 0xFF before the game starts. Through RetroArch's `.srm` it shows
//! the whole buffer. Its own `.sav` holds only the bytes of the
//! cartridge's chip, and gpSP takes the chip's type from the file's size
//! when it loads one (`load_backup` in gpSP's `gba_memory.c`): 512 bytes
//! or 8 KiB are an EEPROM, 32 KiB an SRAM, 64 KiB and 128 KiB a Flash
//! chip. A file of the wrong size gives the game a chip it does not have.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// The sizes gpSP knows, smallest first.
const SIZES: [usize; 5] = [0x200, 0x2000, 0x8000, 0x10000, 0x20000];

/// The size of gpSP's whole buffer, which a `.srm` of gpSP has.
pub(super) const BUFFER: usize = 0x20000;

/// The bytes of a Save on the card for the storage's `data`: a Save that
/// is shorter than the buffer is padded with 0xFF to the whole buffer,
/// as gpSP keeps it.
pub(super) fn to_buffer(data: &[u8]) -> Cow<'_, [u8]> {
    if data.len() >= BUFFER {
        return Cow::Borrowed(data);
    }
    let mut whole = data.to_vec();
    whole.resize(BUFFER, 0xFF);
    Cow::Owned(whole)
}

/// The kinds of backup chip, as the save library's name in a ROM tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chip {
    Eeprom,
    Sram,
    Flash64,
    Flash128,
}

/// The names of Nintendo's save libraries that games carry, each ending
/// with a version (`SRAM_V113`), and the chip each one drives. A longer
/// name comes before the shorter one it ends with.
const LIBRARIES: [(&[u8], Chip); 6] = [
    (b"FLASH1M", Chip::Flash128),
    (b"FLASH512", Chip::Flash64),
    (b"FLASH", Chip::Flash64),
    (b"SRAM_F", Chip::Sram),
    (b"SRAM", Chip::Sram),
    (b"EEPROM", Chip::Eeprom),
];

/// How many bytes of the Save `data` go to gpSP's file of the game at
/// `content`. `here` is the size of the file on the card. A Save shorter
/// than gpSP's buffer came from a core that wrote the chip only, and is
/// kept whole. A whole buffer is cut to the size of the file here when it
/// is one gpSP knows, else to the chip that the ROM's save library names.
/// The cut never drops a byte that is not 0xFF.
pub fn size(data: &[u8], here: Option<u64>, content: &Path) -> usize {
    if data.len() != BUFFER {
        return data.len();
    }
    let used = data.iter().rposition(|&b| b != 0xFF).map_or(0, |i| i + 1);
    let wanted = match here.and_then(|n| usize::try_from(n).ok()) {
        Some(n) if SIZES.contains(&n) => n,
        _ => match chip(content) {
            Some(Chip::Sram) => 0x8000,
            Some(Chip::Flash64) => 0x10000,
            Some(Chip::Flash128) => 0x20000,
            Some(Chip::Eeprom) if used > 0x200 => 0x2000,
            Some(Chip::Eeprom) => 0x200,
            None => 0,
        },
    };
    let least = wanted.max(used);
    SIZES.into_iter().find(|&s| s >= least).unwrap_or(BUFFER)
}

/// The chip of the game at `content`, a ROM or a zip that holds one.
/// `None` when the ROM cannot be read or names no save library.
fn chip(content: &Path) -> Option<Chip> {
    let is_zip = content
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    let found = if is_zip {
        let mut archive = zip::ZipArchive::new(File::open(content).ok()?).ok()?;
        let index = (0..archive.len()).find(|&i| {
            archive.by_index(i).is_ok_and(|e| {
                e.is_file()
                    && e.name()
                        .is_ok_and(|n| n.to_ascii_lowercase().ends_with(".gba"))
            })
        })?;
        let entry = archive.by_index(index).ok()?;
        find_library(entry)
    } else {
        find_library(File::open(content).ok()?)
    };
    found.ok().flatten()
}

/// The chip of the first save library named in `rom`, read 1 MiB at a
/// time: a ROM is up to 32 MiB.
fn find_library(mut rom: impl Read) -> io::Result<Option<Chip>> {
    const CHUNK: usize = 1 << 20;
    // The longest name and its `_V`, carried over from the chunk before.
    const KEEP: usize = 10;
    let mut buf = vec![0u8; KEEP + CHUNK];
    let mut kept = 0;
    loop {
        let n = rom.read(&mut buf[kept..])?;
        if n == 0 {
            return Ok(None);
        }
        let end = kept + n;
        let window = &buf[..end];
        for i in 0..window.len().saturating_sub(1) {
            if window[i] == b'_' && window[i + 1] == b'V' {
                let before = &window[..i];
                if let Some((_, chip)) = LIBRARIES.iter().find(|(name, _)| before.ends_with(name)) {
                    return Ok(Some(*chip));
                }
            }
        }
        let keep = end.min(KEEP);
        buf.copy_within(end - keep..end, 0);
        kept = keep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder for one test's ROMs, removed when the test ends.
    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new(test: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kiln-test-gpsp-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir");
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn rom(dir: &Dir, name: &str, data: &[u8]) -> std::path::PathBuf {
        let path = dir.0.join(name);
        std::fs::write(&path, data).expect("rom");
        path
    }

    /// A ROM with `library` in it, across the edge of the first 1 MiB.
    fn rom_with(library: &[u8]) -> Vec<u8> {
        let mut data = vec![0u8; (1 << 20) - 4];
        data.extend_from_slice(library);
        data.extend_from_slice(&[0u8; 64]);
        data
    }

    fn save(used: usize) -> Vec<u8> {
        let mut data = vec![0xFF; BUFFER];
        data[..used].fill(0x12);
        data
    }

    #[test]
    fn reads_the_save_library_of_the_rom() {
        for (library, chip) in [
            (&b"SRAM_V113"[..], Chip::Sram),
            (b"SRAM_F_V100", Chip::Sram),
            (b"FLASH_V126", Chip::Flash64),
            (b"FLASH512_V131", Chip::Flash64),
            (b"FLASH1M_V103", Chip::Flash128),
            (b"EEPROM_V124", Chip::Eeprom),
        ] {
            let data = rom_with(library);
            assert_eq!(find_library(&data[..]).expect("read"), Some(chip));
        }
        assert_eq!(find_library(&b"no library"[..]).expect("read"), None);
    }

    #[test]
    fn cuts_a_whole_buffer_to_the_chip() {
        let dir = Dir::new("cuts");
        let sram = rom(&dir, "sram.gba", &rom_with(b"SRAM_V113"));
        // Fire Emblem's Save from gpSP through RetroArch: 0x73a0 bytes used.
        assert_eq!(size(&save(0x73a0), None, &sram), 0x8000);
        assert_eq!(size(&save(0x10), None, &sram), 0x8000);
        assert_eq!(
            size(&save(0x9000), None, &sram),
            0x10000,
            "never drops data"
        );
        let flash = rom(&dir, "flash.gba", &rom_with(b"FLASH1M_V103"));
        assert_eq!(size(&save(0x10), None, &flash), 0x20000);
        let eeprom = rom(&dir, "eeprom.gba", &rom_with(b"EEPROM_V124"));
        assert_eq!(size(&save(0x100), None, &eeprom), 0x200);
        assert_eq!(size(&save(0x1000), None, &eeprom), 0x2000);
        // The file here tells the chip.
        assert_eq!(size(&save(0x10), Some(0x10000), &sram), 0x10000);
        // Without a ROM, the smallest chip that holds the data.
        let none = Path::new("/nonexistent/Game.gba");
        assert_eq!(size(&save(0x73a0), None, none), 0x8000);
        assert_eq!(size(&save(0), None, none), 0x200);
        // A Save of the chip only is kept whole.
        assert_eq!(size(&[0x12; 0x2000], None, &flash), 0x2000);
    }

    #[test]
    fn reads_a_rom_in_a_zip() {
        use std::io::Write as _;
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("Game.gba", options).expect("entry");
        zip.write_all(&rom_with(b"FLASH_V126")).expect("write");
        let data = zip.finish().expect("zip").into_inner();
        let dir = Dir::new("zip");
        assert_eq!(chip(&rom(&dir, "Game.zip", &data)), Some(Chip::Flash64));
    }
}
