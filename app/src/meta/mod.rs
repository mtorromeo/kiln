//! Facts about a game for the info panel: release year, genre, developer,
//! description and rating.
//!
//! Two sources fill them in:
//! - `App/Kiln/meta/<system>.tsv`, made from libretro-database by
//!   `tools/gen-meta.py` and shipped with Kiln ([`offline`]);
//! - ScreenScraper, fetched by the worker and kept as one file per game under
//!   `cache/meta/` ([`record`], `crate::finder::screenscraper`).

pub mod crc;
pub mod offline;
pub mod record;

use serde::{Deserialize, Serialize};

/// One game's facts, merged from both sources for the panel.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    pub year: String,
    pub genre: String,
    pub developer: String,
    pub publisher: String,
    pub players: String,
    pub description: String,
    /// ScreenScraper's rating, out of 20.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<u8>,
}

impl Info {
    /// Fills the empty fields of `self` from `other`.
    pub fn fill_from(&mut self, other: &Info) {
        for (mine, theirs) in [
            (&mut self.year, &other.year),
            (&mut self.genre, &other.genre),
            (&mut self.developer, &other.developer),
            (&mut self.publisher, &other.publisher),
            (&mut self.players, &other.players),
            (&mut self.description, &other.description),
        ] {
            if mine.is_empty() && !theirs.is_empty() {
                mine.clone_from(theirs);
            }
        }
        if self.rating.is_none() {
            self.rating = other.rating;
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Info::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_keeps_the_first_source() {
        let mut a = Info {
            year: "1994".into(),
            ..Info::default()
        };
        let b = Info {
            year: "1995".into(),
            genre: "Platform".into(),
            rating: Some(18),
            ..Info::default()
        };
        a.fill_from(&b);
        assert_eq!(a.year, "1994");
        assert_eq!(a.genre, "Platform");
        assert_eq!(a.rating, Some(18));
    }
}
