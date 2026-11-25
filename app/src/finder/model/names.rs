//! ROM name parsing (No-Intro / Redump conventions) and search matching.
//!
//! A No-Intro name is `Title (Region) (Tag) (Tag)...`, optionally prefixed by
//! `[BIOS] `. The first parenthesized group is the region.

use serde::{Deserialize, Serialize};

/// Flags derived from a ROM name: one bit per [`Category`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags(u8);

impl Flags {
    #[cfg(test)]
    pub fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag of `mask` is set.
    pub fn intersects(self, mask: Flags) -> bool {
        self.0 & mask.0 != 0
    }
}

impl std::ops::BitOr for Flags {
    type Output = Flags;
    fn bitor(self, rhs: Flags) -> Flags {
        Flags(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Flags {
    fn bitor_assign(&mut self, rhs: Flags) {
        self.0 |= rhs.0;
    }
}

/// A kind of non-retail ROM that the ROM lists can leave out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Category {
    Bios,
    Beta,
    Proto,
    Demo,
    Pirate,
    Unlicensed,
    Aftermarket,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Bios,
        Category::Beta,
        Category::Proto,
        Category::Demo,
        Category::Pirate,
        Category::Unlicensed,
        Category::Aftermarket,
    ];

    pub fn flag(self) -> Flags {
        Flags(1 << self as u8)
    }

    /// Plural name, as in "betas hidden".
    pub fn label(self) -> &'static str {
        match self {
            Category::Bios => "BIOS",
            Category::Beta => tr!("betas"),
            Category::Proto => tr!("protos"),
            Category::Demo => tr!("demos"),
            Category::Pirate => tr!("pirates"),
            Category::Unlicensed => tr!("unlicensed"),
            Category::Aftermarket => tr!("aftermarket"),
        }
    }
}

/// Leading words of a tag, and the category it marks.
const TAG_WORDS: &[(&str, Category)] = &[
    ("beta", Category::Beta),
    ("proto", Category::Proto),
    ("prototype", Category::Proto),
    ("demo", Category::Demo),
    ("sample", Category::Demo),
    ("auto demo", Category::Demo),
    ("pirate", Category::Pirate),
    ("bootleg", Category::Pirate),
    ("unl", Category::Unlicensed),
    ("aftermarket", Category::Aftermarket),
];

/// Splits `label` into the title and the tag part (`"(USA) (Rev 1)"`).
pub fn split_title(label: &str) -> (&str, &str) {
    match label.find(" (") {
        Some(i) => (&label[..i], &label[i + 1..]),
        None => (label, ""),
    }
}

/// Flags for a ROM label (file name without extension, or a DAT description).
pub fn flags(label: &str) -> Flags {
    let mut f = Flags::default();
    if label.starts_with("[BIOS]") {
        f |= Category::Bios.flag();
    }
    let (_, tags) = split_title(label);
    for tag in tags.split('(').filter_map(|t| t.split(')').next()) {
        for (words, cat) in TAG_WORDS {
            if starts_with_words(tag, words) {
                f |= cat.flag();
            }
        }
    }
    f
}

/// Whether `tag` starts with `words` (ASCII, any case) followed by the end of
/// the tag, a space or a comma: "Demo, Kiosk" starts with "demo", "Demolition"
/// doesn't.
fn starts_with_words(tag: &str, words: &str) -> bool {
    tag.get(..words.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(words))
        && matches!(tag.as_bytes().get(words.len()), None | Some(b' ' | b','))
}

/// Strips the archive extension, or the `.png` of a PICO-8 cart, from a
/// file name.
pub fn strip_ext(name: &str) -> &str {
    name.strip_suffix(".zip")
        .or_else(|| name.strip_suffix(".png"))
        .unwrap_or(name)
}

/// Folds `c` to lowercase ASCII where it is a Latin letter with a diacritic.
fn fold(c: char) -> char {
    match c {
        'à'..='å' | 'À'..='Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è'..='ë' | 'È'..='Ë' => 'e',
        'ì'..='ï' | 'Ì'..='Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò'..='ö' | 'ø' | 'Ò'..='Ö' | 'Ø' => 'o',
        'ù'..='ü' | 'Ù'..='Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        'ß' => 's',
        c => c.to_ascii_lowercase(),
    }
}

/// Writes the search form of `s` into `out`: lowercase, accents folded,
/// punctuation as spaces. Reuses `out` to avoid allocating per entry.
pub fn normalize_into(s: &str, out: &mut String) {
    out.clear();
    for c in s.chars().map(fold) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
}

/// Writes the grouping key of `label` into `out`: its title without tags, in
/// search form, so that the regions and revisions of a game share one key.
pub fn game_key(label: &str, out: &mut String) {
    normalize_into(split_title(label).0, out);
}

/// A search query: every word must appear in the label, in any order.
#[derive(Debug, Clone, Default)]
pub struct Query {
    words: Vec<String>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let mut norm = String::new();
        normalize_into(text, &mut norm);
        Self {
            words: norm.split_whitespace().map(str::to_owned).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Matches against a label normalized with [`normalize_into`]: each query
    /// word must start a word of the label ("te" finds "Tetris", not "Aftermarket").
    pub fn matches_normalized(&self, normalized: &str) -> bool {
        self.words.iter().all(|w| {
            normalized
                .split(' ')
                .any(|word| word.starts_with(w.as_str()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_title_and_tags() {
        assert_eq!(
            split_title("Tetris (World) (Rev 1)"),
            ("Tetris", "(World) (Rev 1)")
        );
        assert_eq!(split_title("Tetris"), ("Tetris", ""));
    }

    #[test]
    fn flags_detect_each_category() {
        let has = |l: &str, c: Category| flags(l).contains(c.flag());
        assert!(has(
            "[BIOS] Nintendo Game Boy Boot ROM (World)",
            Category::Bios
        ));
        assert!(has(
            "Addams Family, The (USA) (Beta 2) (1993-04-22)",
            Category::Beta
        ));
        assert!(has("10-Pin Bowling (USA) (Proto)", Category::Proto));
        assert!(has("Game (Europe) (Demo, Kiosk)", Category::Demo));
        assert!(has("Action 52 (USA) (Unl)", Category::Unlicensed));
        assert!(has("Sonic the Hedgehog (USA) (Auto Demo)", Category::Demo));
        assert!(has(
            "Micro Mages (World) (Aftermarket) (Unl)",
            Category::Aftermarket
        ));
        assert!(has(
            "Micro Mages (World) (Aftermarket) (Unl)",
            Category::Unlicensed
        ));
        assert_eq!(flags("Game (USA) (Automatic)"), Flags::default());
        let both = flags("Super Mario World (China) (Unl) (Pirate)");
        assert!(both.contains(Category::Unlicensed.flag() | Category::Pirate.flag()));
        assert!(!both.contains(Category::Beta.flag()));
        assert_eq!(flags("Tetris (World) (Rev 1)"), Flags::default());
        // "Demolition Man" must not count as a demo.
        assert_eq!(flags("Demolition Man (USA)"), Flags::default());
        assert_eq!(flags("Pirates! Gold (USA)"), Flags::default());
        assert_eq!(flags("Unlimited Saga (Japan)"), Flags::default());
    }

    #[test]
    fn flags_intersect_a_mask() {
        let unl = flags("Action 52 (USA) (Unl)");
        assert!(unl.intersects(Category::Beta.flag() | Category::Unlicensed.flag()));
        assert!(!unl.intersects(Category::Beta.flag()));
        assert!(!unl.intersects(Flags::default()));
    }

    #[test]
    fn query_matches_words_in_any_order_ignoring_case_and_accents() {
        let mut norm = String::new();
        normalize_into(
            "Pokémon - Red Version (USA, Europe) (SGB Enhanced)",
            &mut norm,
        );
        assert!(Query::new("red pokemon").matches_normalized(&norm));
        assert!(Query::new("POKÉMON  usa").matches_normalized(&norm));
        assert!(!Query::new("blue pokemon").matches_normalized(&norm));
        assert!(
            Query::new("poke red").matches_normalized(&norm),
            "words match as prefixes"
        );
        assert!(
            !Query::new("ed").matches_normalized(&norm),
            "but not in the middle of a word"
        );
    }

    #[test]
    fn variants_share_a_game_key() {
        let key = |l: &str| {
            let mut k = String::new();
            game_key(l, &mut k);
            k
        };
        assert_eq!(key("Tetris (World) (Rev 1)"), key("Tetris (Japan)"));
        assert_eq!(key("Pokémon - Red (USA)"), key("Pokemon - Red (Europe)"));
        assert_ne!(key("Tetris 2 (USA)"), key("Tetris (USA)"));
    }

    #[test]
    fn empty_query_matches_everything() {
        let q = Query::new("  - ");
        assert!(q.is_empty());
        assert!(q.matches_normalized("anything"));
    }
}
