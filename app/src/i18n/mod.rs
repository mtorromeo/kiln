//! Translations of the user interface.
//!
//! The English text in the code is the gettext msgid. build.rs compiles
//! `po/<code>.po` into the tables below, where `<code>` is the name of
//! MainUI's language file (`it` for `it.lang`). Kiln follows the `language`
//! key of system.json, and falls back to the English text for a language
//! without a `.po` file and for each message without a translation.
//!
//! `tr!("Delete {label}?", label = x)` fills `{name}` placeholders after the
//! lookup, so a translation can move them. `trn!` picks a plural form and
//! always has `{n}`. `trc!` adds a msgctxt, and `tr_noop!` marks a literal
//! in a static table that the code passes to [`lookup`] later.
//! `tools/extract-strings.py` collects the literals of these macros into
//! `po/kiln.pot`.

use std::fmt::{Display, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(test)]
#[allow(dead_code)]
mod po;

/// The translation of one language.
pub struct Lang {
    /// MainUI's language file without `.lang`.
    pub code: &'static str,
    /// Index of the plural form for a count.
    pub plural: fn(u64) -> u64,
    /// (msgid, forms), sorted by msgid. A message without msgid_plural has
    /// one form.
    pub messages: &'static [(&'static str, &'static [&'static str])],
}

include!(concat!(env!("OUT_DIR"), "/i18n.rs"));

/// 0 is English, `i + 1` is `LANGS[i]`. Global rather than per thread,
/// because the finder's worker also composes messages.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// Selects the language of a MainUI language file, such as `it.lang`.
pub fn set_language(file: &str) {
    let code = file.strip_suffix(".lang").unwrap_or(file);
    let i = LANGS
        .iter()
        .position(|l| l.code == code)
        .map_or(0, |i| i + 1);
    CURRENT.store(i, Ordering::Relaxed);
}

/// The codes of the languages that have a catalogue.
pub fn codes() -> impl Iterator<Item = &'static str> {
    LANGS.iter().map(|l| l.code)
}

/// The code of the current language, as in its MainUI file (`it`,
/// `pt-BR`), or `en`.
pub fn code() -> &'static str {
    current().map_or("en", |l| l.code)
}

fn current() -> Option<&'static Lang> {
    CURRENT
        .load(Ordering::Relaxed)
        .checked_sub(1)
        .and_then(|i| LANGS.get(i))
}

fn find(lang: &Lang, id: &str) -> Option<&'static [&'static str]> {
    lang.messages
        .binary_search_by(|m| m.0.cmp(id))
        .ok()
        .map(|i| lang.messages[i].1)
}

fn lookup_in(lang: Option<&Lang>, id: &'static str) -> &'static str {
    lang.and_then(|l| find(l, id))
        .and_then(|f| f.first().copied())
        .unwrap_or(id)
}

fn lookup_n_in(
    lang: Option<&Lang>,
    one: &'static str,
    other: &'static str,
    n: u64,
) -> &'static str {
    if let Some(l) = lang
        && let Some(forms) = find(l, one)
        && let Some(s) = usize::try_from((l.plural)(n))
            .ok()
            .and_then(|i| forms.get(i))
    {
        return s;
    }
    if n == 1 { one } else { other }
}

/// The translation of `id` in the current language.
pub fn lookup(id: &'static str) -> &'static str {
    lookup_in(current(), id)
}

/// The translation of `ctx_id`, which is msgctxt, U+0004 and msgid as
/// `trc!` builds it. Without one it is the msgid.
pub fn lookup_ctx(ctx_id: &'static str) -> &'static str {
    lookup_ctx_in(current(), ctx_id)
}

fn lookup_ctx_in(lang: Option<&Lang>, ctx_id: &'static str) -> &'static str {
    let t = lookup_in(lang, ctx_id);
    if std::ptr::eq(t, ctx_id) {
        return ctx_id.split_once('\u{4}').map_or(ctx_id, |(_, id)| id);
    }
    t
}

/// The plural form of `one`/`other` for `n` in the current language.
pub fn lookup_n(one: &'static str, other: &'static str, n: u64) -> &'static str {
    lookup_n_in(current(), one, other, n)
}

/// Replaces each `{name}` with its value. `{{` and `}}` are literal braces;
/// an unknown name stays as it is.
pub fn format(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let brace = &rest[i..=i];
        let after = &rest[i + 1..];
        if after.starts_with(brace) {
            out.push_str(brace);
            rest = &after[1..];
            continue;
        }
        if brace == "{"
            && let Some(end) = after.find('}')
            && let Some((_, v)) = args.iter().find(|(k, _)| *k == &after[..end])
        {
            let _ = write!(out, "{v}");
            rest = &after[end + 1..];
            continue;
        }
        out.push_str(brace);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Turns a `tr!`/`trn!` argument, `name` or `name = value`, into a pair.
#[macro_export]
macro_rules! tr_arg {
    ($k:ident) => {
        (stringify!($k), &$k as &dyn ::std::fmt::Display)
    };
    ($k:ident, $v:expr) => {
        (stringify!($k), &$v as &dyn ::std::fmt::Display)
    };
}

/// The translation of a literal: `&'static str` without arguments, `String`
/// with `name` or `name = value` arguments for its `{name}` placeholders.
#[macro_export]
macro_rules! tr {
    ($id:literal) => {
        $crate::i18n::lookup($id)
    };
    ($id:literal, $($k:ident $(= $v:expr)?),+ $(,)?) => {
        $crate::i18n::format($crate::i18n::lookup($id), &[$($crate::tr_arg!($k $(, $v)?)),+])
    };
}

/// `tr!` with a msgctxt first, for an English word with two meanings:
/// `trc!("network security", "Open")`.
#[macro_export]
macro_rules! trc {
    ($ctx:literal, $id:literal) => {
        $crate::i18n::lookup_ctx(concat!($ctx, "\u{4}", $id))
    };
}

/// Marks a literal for `tools/extract-strings.py` where `tr!` can't run,
/// as in a static table. The code translates it later with [`lookup`].
#[macro_export]
macro_rules! tr_noop {
    ($id:literal) => {
        $id
    };
}

/// The translation of `one` or `other` for the count `n`, as a `String`.
/// `{n}` is the count; more arguments work as in `tr!`.
#[macro_export]
macro_rules! trn {
    ($one:literal, $other:literal, $n:expr $(, $k:ident $(= $v:expr)?)* $(,)?) => {{
        let n = $n;
        $crate::i18n::format(
            $crate::i18n::lookup_n($one, $other, n as u64),
            &[("n", &n as &dyn ::std::fmt::Display) $(, $crate::tr_arg!($k $(, $v)?))*],
        )
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plural_pl(n: u64) -> u64 {
        if n == 1 {
            0
        } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
            1
        } else {
            2
        }
    }

    static TEST: Lang = Lang {
        code: "xx",
        plural: plural_pl,
        messages: &[
            ("Delete {label}?", &["{label} löschen?"]),
            ("Games", &["Giochi"]),
            ("network security\u{4}Open", &["Aperta"]),
            ("{n} file", &["{n} plik", "{n} pliki", "{n} plików"]),
        ],
    };

    #[test]
    fn looks_up_translations() {
        assert_eq!(lookup_in(Some(&TEST), "Games"), "Giochi");
        assert_eq!(lookup_in(Some(&TEST), "Recent"), "Recent");
        assert_eq!(lookup_in(None, "Games"), "Games");
        assert_eq!(
            lookup_ctx_in(Some(&TEST), "network security\u{4}Open"),
            "Aperta"
        );
        assert_eq!(lookup_ctx_in(None, "network security\u{4}Open"), "Open");
        assert_eq!(lookup_ctx_in(Some(&TEST), "button\u{4}Open"), "Open");
        assert_eq!(
            lookup_n_in(Some(&TEST), "{n} file", "{n} files", 3),
            "{n} pliki"
        );
        assert_eq!(
            lookup_n_in(Some(&TEST), "{n} file", "{n} files", 5),
            "{n} plików"
        );
        assert_eq!(lookup_n_in(None, "{n} file", "{n} files", 1), "{n} file");
        assert_eq!(lookup_n_in(None, "{n} file", "{n} files", 0), "{n} files");
        assert_eq!(
            lookup_n_in(Some(&TEST), "{n} game", "{n} games", 2),
            "{n} games"
        );
    }

    #[test]
    fn fills_placeholders() {
        let label = "Tetris";
        let t = lookup_in(Some(&TEST), "Delete {label}?");
        assert_eq!(format(t, &[tr_arg!(label)]), "Tetris löschen?");
        assert_eq!(format("{b} {a} {b}", &[("a", &1), ("b", &"x")]), "x 1 x");
        assert_eq!(format("{{a}} {a} }} {", &[("a", &2)]), "{a} 2 } {");
        assert_eq!(format("{missing} {a", &[("a", &2)]), "{missing} {a");
    }

    #[test]
    fn macros_default_to_english() {
        // Tests never select a language, so they get the English text.
        let ssid = "Home";
        assert_eq!(tr!("Games"), "Games");
        assert_eq!(
            tr!("Connected to {ssid} ({ip})", ssid, ip = "10.0.0.2"),
            "Connected to Home (10.0.0.2)"
        );
        assert_eq!(trn!("{n} file", "{n} files", 2usize), "2 files");
        assert_eq!(
            trn!("{n} file of {what}", "{n} files of {what}", 1, what = "x"),
            "1 file of x"
        );
    }

    #[test]
    fn unknown_language_is_english() {
        set_language("zz.lang");
        assert!(current().is_none());
    }
}
