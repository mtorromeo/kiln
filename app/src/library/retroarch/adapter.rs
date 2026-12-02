//! Save adapters: how a core keeps a game's battery RAM on the card,
//! against the Save that Kiln keeps on the Sync storage.
//!
//! Most cores give RetroArch their battery RAM, which RetroArch writes as
//! `<stem>.srm`, and the Save on the storage is that file's bytes. A core
//! that keeps a file of its own, or bytes of another length, has an
//! adapter here that names its file and gives the bytes to write there.
//! [`SaveAdapter::of`] picks one from the core and its options. An
//! emulator that is not a RetroArch core has its own adapter, which
//! [`crate::library::native`] gives.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use super::{Config, Core, checked_name, gpsp};

/// How a core keeps a game's battery RAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveAdapter {
    /// RetroArch's `<stem>.srm`, the bytes the core shows it.
    Srm,
    /// gpSP's own `<stem>.sav`, which gpSP cores before September 2020
    /// write with their option `gpsp_save_method` at "gpSP", the first
    /// value and so the default. The file is as long as the cartridge's
    /// backup chip, and gpSP takes the chip's type from that size (see
    /// [`gpsp`]). `content` is the game.
    GpspSav { content: PathBuf },
    /// gpSP's `<stem>.srm` in a core without `gpsp_save_method`: the whole
    /// 128 KiB buffer, which RetroArch writes compressed (RZIP). The card
    /// keeps the buffer; the Save on the storage is the bytes of the chip
    /// (see [`gpsp`]). `content` is the game.
    GpspSrm { content: PathBuf },
    /// DraStic's `<stem>.dsv`: the cartridge's backup memory, then the
    /// 122 bytes of DeSmuME's footer. The Save on the storage is the
    /// whole file, because every console with DraStic runs the same build
    /// (see [`crate::library::native`]).
    DraStic,
    /// `sms.elf`'s `.smsplus/sram/<stem>.sav`, the Master System emulator
    /// of the stock Miyoo firmware: the cartridge's RAM, 32 KiB, the same
    /// bytes as PicoDrive's `.srm` (see [`crate::library::native`]).
    #[cfg(feature = "miyoo")]
    SmsPlus,
}

impl SaveAdapter {
    /// The adapter of `core` running `content`. `options` gives the core
    /// options RetroArch reads for the game. It is called only for a gpSP
    /// core whose `.so` has the option, so no other core reads an `.opt`
    /// file.
    pub fn of(core: &Core, options: impl FnOnce() -> Config, content: &Path) -> SaveAdapter {
        if core.library_name != "gpSP" {
            return SaveAdapter::Srm;
        }
        let content = content.to_path_buf();
        if checked_name(&core.so, &["gpsp_save_method"]).is_none() {
            return SaveAdapter::GpspSrm { content };
        }
        if options()
            .get("gpsp_save_method")
            .is_none_or(|v| v != "libretro")
        {
            SaveAdapter::GpspSav { content }
        } else {
            SaveAdapter::Srm
        }
    }

    /// The name of the battery RAM's file on the card, for the game's
    /// `stem`.
    pub fn file_name(&self, stem: &str) -> String {
        match self {
            SaveAdapter::Srm => format!("{stem}.srm"),
            SaveAdapter::GpspSav { .. } => format!("{stem}.sav"),
            SaveAdapter::GpspSrm { .. } => format!("{stem}.srm"),
            #[cfg(feature = "miyoo")]
            SaveAdapter::SmsPlus => format!("{stem}.sav"),
            SaveAdapter::DraStic => format!("{stem}.dsv"),
        }
    }

    /// The bytes of the Save `data` that go to the battery RAM's file on
    /// the card. `here` is the size of the file there now.
    pub fn to_card<'a>(&self, data: &'a [u8], here: Option<u64>) -> Cow<'a, [u8]> {
        match self {
            SaveAdapter::Srm | SaveAdapter::DraStic => Cow::Borrowed(data),
            #[cfg(feature = "miyoo")]
            SaveAdapter::SmsPlus => Cow::Borrowed(data),
            SaveAdapter::GpspSav { content } => {
                Cow::Borrowed(&data[..gpsp::size(data, here, content)])
            }
            SaveAdapter::GpspSrm { .. } => gpsp::to_buffer(data),
        }
    }

    /// The Save on the storage for the bytes `data` of the battery RAM's
    /// file on the card, the inverse of [`SaveAdapter::to_card`]. `here`
    /// is the size of that file.
    pub fn to_storage<'a>(&self, data: &'a [u8], here: Option<u64>) -> &'a [u8] {
        match self {
            SaveAdapter::GpspSav { content } | SaveAdapter::GpspSrm { content } => {
                &data[..gpsp::size(data, here, content)]
            }
            _ => data,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::SaveAdapter;
    use crate::library::retroarch::Core;

    #[test]
    fn only_a_gpsp_core_with_the_option_reads_the_options() {
        let content = Path::new("/sd/Roms/GB/Game.gb");
        let gambatte = Core::named("Gambatte");
        let adapter = SaveAdapter::of(
            &gambatte,
            || panic!("a core other than gpSP reads no options"),
            content,
        );
        assert_eq!(adapter, SaveAdapter::Srm);
        // A gpSP whose .so has no gpsp_save_method reads no options either,
        // and keeps the whole buffer in its .srm.
        let dir = std::env::temp_dir().join(format!("kiln-test-adapter-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        let mut gpsp = Core::named("gpSP");
        gpsp.so = dir.join("gpsp_libretro.so");
        fs::write(&gpsp.so, b"\x7fELF\0gpSP\0").expect("so");
        let adapter = SaveAdapter::of(
            &gpsp,
            || panic!("a gpSP without the option reads no options"),
            content,
        );
        fs::remove_dir_all(&dir).expect("clean up");
        assert_eq!(
            adapter,
            SaveAdapter::GpspSrm {
                content: content.to_path_buf()
            }
        );
    }

    #[test]
    fn a_gpsp_srm_is_cut_to_the_chip_and_padded_back() {
        let adapter = SaveAdapter::GpspSrm {
            content: Path::new("/sd/Roms/GBA/Missing.gba").to_path_buf(),
        };
        assert_eq!(adapter.file_name("Game"), "Game.srm");
        // A buffer with a little Save at its start: 512 bytes go to storage.
        let mut buffer = vec![0xFF_u8; 0x20000];
        buffer[200] = 0x5A;
        let storage = adapter.to_storage(&buffer, Some(181));
        assert_eq!(storage.len(), 0x200);
        assert_eq!(storage[200], 0x5A);
        // Back on the card the Save is the whole buffer again.
        let card = adapter.to_card(storage, Some(181));
        assert_eq!(card.len(), 0x20000);
        assert_eq!(&card[..], &buffer[..]);
    }
}
