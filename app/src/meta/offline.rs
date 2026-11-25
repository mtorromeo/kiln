//! The facts shipped with Kiln: `App/Kiln/meta/<system>.tsv`, one row per
//! game, made by `tools/gen-meta.py` from libretro-database.
//!
//! Columns: name (file stem), crc32, year, month, genre, developer,
//! publisher, players, description. Values write tabs, newlines and
//! backslashes as `\t`, `\n` and `\\`. The rows are sorted by name, so a
//! name is found by binary search over the line starts.

use std::fs;
use std::path::Path;

use super::Info;
use crate::finder::model::names;

/// One system's file, read whole. The largest (PlayStation, with
/// descriptions) is about 3.5 MB.
#[derive(Debug)]
pub struct Table {
    text: String,
    /// Byte offset of each line.
    lines: Vec<u32>,
}

impl Table {
    /// Reads `path`. `None` when the system has no file.
    pub fn load(path: &Path) -> Option<Table> {
        let text = fs::read_to_string(path).ok()?;
        Some(Table::parse(text))
    }

    pub fn parse(text: String) -> Table {
        let mut lines = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            if !line.trim_end().is_empty() {
                lines.push(start as u32);
            }
            start += line.len();
        }
        Table { text, lines }
    }

    fn line(&self, i: usize) -> &str {
        let start = self.lines[i] as usize;
        let rest = &self.text[start..];
        rest.split('\n').next().unwrap_or(rest)
    }

    fn name(&self, i: usize) -> &str {
        let line = self.line(i);
        line.split('\t').next().unwrap_or(line)
    }

    /// The game whose file is `stem`, else the one whose CRC32 is `crc`,
    /// else the first with the same title (tags left out).
    pub fn find(&self, stem: &str, crc: &[u32]) -> Option<Info> {
        self.by_name(stem)
            .or_else(|| crc.iter().find_map(|&c| self.by_crc(c)))
            .or_else(|| self.by_title(stem))
            .map(|i| row_info(self.line(i)))
    }

    fn by_name(&self, stem: &str) -> Option<usize> {
        self.lines
            .binary_search_by(|&start| {
                let rest = &self.text[start as usize..];
                let name = rest.split(['\t', '\n']).next().unwrap_or(rest);
                name.cmp(stem)
            })
            .ok()
    }

    fn by_crc(&self, crc: u32) -> Option<usize> {
        let want = format!("{crc:08X}");
        (0..self.lines.len()).find(|&i| self.line(i).split('\t').nth(1) == Some(want.as_str()))
    }

    /// The row with the same title as `stem`, preferring the regions the
    /// facts most often come from.
    fn by_title(&self, stem: &str) -> Option<usize> {
        let mut want = String::new();
        names::game_key(stem, &mut want);
        if want.trim().is_empty() {
            return None;
        }
        let mut key = String::new();
        let rank = |name: &str| {
            let tags = names::split_title(name).1;
            ["World", "USA", "Europe"]
                .iter()
                .position(|r| tags.contains(r))
                .unwrap_or(3)
        };
        (0..self.lines.len())
            .filter(|&i| {
                names::game_key(self.name(i), &mut key);
                key == want
            })
            .min_by_key(|&i| rank(self.name(i)))
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn row_info(line: &str) -> Info {
    let mut cols = line.split('\t').skip(2).map(unescape);
    let mut next = || cols.next().unwrap_or_default();
    let (year, month) = (next(), next());
    let year = match month.parse::<u8>() {
        Ok(m @ 1..=12) if !year.is_empty() => format!("{year}-{m:02}"),
        _ => year,
    };
    Info {
        year,
        genre: next(),
        developer: next(),
        publisher: next(),
        players: next(),
        description: next(),
        rating: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSV: &str = "2020 Super Baseball (Japan)\tE95A3DD7\t1993\t3\tSports\tPallas\tSNK\t\t\n\
        Arc the Lad III (Japan)\t\t1999\t10\tRole-playing (RPG)\tG-Craft\tSony\t1\tLine one\\nline two\\ttab\n\
        Super Metroid (Japan, USA) (En,Ja)\tD63ED5F8\t1994\t3\tAdventure\tNintendo R&D1\tNintendo\t\t\n";

    #[test]
    fn finds_by_name_crc_and_title() {
        let t = Table::parse(TSV.to_owned());
        let a = t.find("Arc the Lad III (Japan)", &[]).unwrap();
        assert_eq!(a.year, "1999-10");
        assert_eq!(a.players, "1");
        assert_eq!(a.description, "Line one\nline two\ttab");
        let b = t.find("sm", &[0x1234, 0xD63ED5F8]).unwrap();
        assert_eq!(b.developer, "Nintendo R&D1");
        let c = t.find("Super Metroid (Europe) (En,Fr,De)", &[]).unwrap();
        assert_eq!(c.genre, "Adventure");
        let t = Table::parse(
            "Game (Europe)\t\t\t\t\tEU dev\t\t\t\nGame (Japan)\t\t\t\t\tJP dev\t\t\t\n\
             Game (USA)\t\t\t\t\tUS dev\t\t\t\n"
                .to_owned(),
        );
        assert_eq!(t.find("Game", &[]).unwrap().developer, "US dev");
        assert!(t.find("Tetris (World)", &[]).is_none());
    }

    #[test]
    fn keeps_a_year_without_month() {
        let t = Table::parse("A\t\t1990\t\tPuzzle\t\t\t\t\n".to_owned());
        assert_eq!(t.find("A", &[]).unwrap().year, "1990");
    }
}
