//! Small read-only facts about the device: clock, storage, languages.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Sets `TZ` from the timezone file ([`crate::paths::Paths::tz`]). musl reads `TZ` on every
/// localtime call. Call it before starting any thread.
pub fn init_timezone(tz_file: &Path) {
    let Ok(tz) = fs::read_to_string(tz_file) else {
        return;
    };
    let tz = tz.trim();
    if !tz.is_empty() {
        // SAFETY: called from main before any other thread exists.
        unsafe { std::env::set_var("TZ", tz) };
    }
}

/// Local time as `HH:MM`.
pub fn clock() -> String {
    // SAFETY: time() with a null pointer only returns the time; localtime_r
    // writes into the zeroed tm we own.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

/// Used and total bytes of the filesystem at `path`.
pub fn storage(path: &Path) -> Option<(u64, u64)> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct we own from a valid C string.
    let st = unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        st
    };
    let block = st.f_frsize as u64;
    let total = st.f_blocks as u64 * block;
    let free = st.f_bfree as u64 * block;
    Some((total - free, total))
}

pub fn format_size(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.0} MB", b / MB)
    }
}

pub fn onion_version(file: &Path) -> String {
    fs::read_to_string(file)
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| tr!("unknown").into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    /// File name, the value of `language` in system.json.
    pub file: String,
    /// The file's `lang` entry, e.g. "English".
    pub name: String,
}

/// The names of the languages that Kiln has a catalogue for, by MainUI's
/// language file name, as MainUI's `.lang` files give them.
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("ar", "العربية (Arabic)"),
    ("bn", "বাংলা (Bengali)"),
    ("by", "Беларуская (Belarusian)"),
    ("ca", "Català (Catalan)"),
    ("ch", "简体中文 (Simplified Chinese)"),
    ("cht", "繁體中文 (Traditional Chinese)"),
    ("cs", "Česky (Czech)"),
    ("de", "Deutsch (German)"),
    ("en", "English"),
    ("es", "Español (Spanish)"),
    ("fi", "Suomi (Finnish)"),
    ("fr", "Français (French)"),
    ("gl", "Galego (Galician)"),
    ("gr", "Ελληνικά (Greek)"),
    ("hu", "Magyar (Hungarian)"),
    ("id", "Indonesia"),
    ("it", "Italiano (Italian)"),
    ("ja-ryu", "うちなーぐちー（Uchinaguchi）"),
    ("ja", "日本語（Japanese）"),
    ("ko", "한국어 (Korean)"),
    ("lt", "Lithuanian"),
    ("nl", "Nederlands (Dutch)"),
    ("no", "Norsk Bokmål (Norwegian)"),
    ("oc", "Occitan"),
    ("pl", "Polski (Polish)"),
    ("pt-BR", "Português Brasileiro (Brazilian Portuguese)"),
    ("pt", "Português (Portuguese)"),
    ("ro", "Română (Romanian)"),
    ("ru", "Русский (Russian)"),
    ("sv", "Svenska (Swedish)"),
    ("tr", "Türkçe (Turkish)"),
    ("uk", "Українська (Ukrainian)"),
    ("vi", "Tiếng Việt (Vietnamese)"),
];

/// English and the languages of Kiln's catalogues, sorted by name, for a
/// console without MainUI's `.lang` files.
pub fn builtin_languages() -> Vec<Language> {
    let mut out: Vec<Language> = std::iter::once("en")
        .chain(crate::i18n::codes())
        .map(|code| Language {
            file: format!("{code}.lang"),
            name: LANGUAGE_NAMES
                .iter()
                .find(|(c, _)| *c == code)
                .map_or(code, |(_, n)| n)
                .to_owned(),
        })
        .collect();
    out.sort_by_key(|l| l.name.to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(
            format_size(32 * 1024 * 1024 * 1024 + 400 * 1024 * 1024),
            "32.4 GB"
        );
        assert_eq!(format_size(512 * 1024 * 1024), "512 MB");
    }
}
