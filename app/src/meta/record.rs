//! What ScreenScraper said about one game, kept as
//! `cache/meta/<system>/<stem>.json`, with the id of the folder's main
//! system, so the panel never waits for the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::Info;

/// A game ScreenScraper did not know, or whose description it had only in
/// another language, is asked again after this long.
const RETRY_AFTER_SECS: u64 = 30 * 24 * 3600;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// Unix time of the lookup.
    pub checked: u64,
    /// The CRC32 values of the game's file, so they are read only once.
    pub crcs: Vec<u32>,
    /// ScreenScraper's facts; `None` when it does not know the game.
    pub info: Option<Info>,
    /// Language code of `info.description`.
    pub lang: String,
    /// The language asked for at the lookup. When `lang` differs from it,
    /// ScreenScraper had no description in that language.
    pub asked_lang: String,
    /// The ScreenScraper systems the lookup asked, in order.
    pub systems: Vec<u32>,
    /// The system of the game ScreenScraper found.
    pub system: Option<u32>,
}

impl Record {
    pub fn path(cache: &Path, system: crate::systems::SystemId, stem: &str) -> PathBuf {
        cache
            .join("meta")
            .join(system.to_string())
            .join(format!("{stem}.json"))
    }

    pub fn load(path: &Path) -> Option<Record> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        crate::fsutil::write_atomic(path, &serde_json::to_vec(self)?)
    }

    /// Whether ScreenScraper should be asked (again): never asked, the game
    /// was unknown a month ago, the description is in another language than
    /// `lang` because the lookup asked for another one, or ScreenScraper had
    /// no description in `lang` a month ago.
    pub fn stale(&self, lang: &str) -> bool {
        let old = now().saturating_sub(self.checked) > RETRY_AFTER_SECS;
        match &self.info {
            None => old,
            Some(_) if self.checked == 0 => true,
            Some(_) if self.lang == lang || lang == "en" => false,
            Some(_) => self.asked_lang != lang || old,
        }
    }
}

impl Record {
    /// Whether a lookup that found nothing asked other systems than
    /// `systems`, the folder's systems of now: the folder's systems
    /// changed, so ScreenScraper is asked again.
    pub fn asked_other(&self, systems: &[u32]) -> bool {
        let sorted = |s: &[u32]| {
            let mut s = s.to_vec();
            s.sort_unstable();
            s
        };
        self.checked != 0 && self.info.is_none() && sorted(&self.systems) != sorted(systems)
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staleness() {
        let unknown = Record {
            checked: now(),
            ..Record::default()
        };
        assert!(!unknown.stale("it"));
        let old = Record {
            checked: now() - RETRY_AFTER_SECS - 1,
            ..Record::default()
        };
        assert!(old.stale("it"));
        let known = Record {
            checked: 1,
            info: Some(Info::default()),
            lang: "it".into(),
            ..Record::default()
        };
        assert!(!known.stale("it"));
        assert!(known.stale("fr"));
        assert!(!known.stale("en"));
        // Asked in Italian, the description came only in English.
        let fallback = Record {
            checked: now(),
            info: Some(Info::default()),
            lang: "en".into(),
            asked_lang: "it".into(),
            ..Record::default()
        };
        assert!(!fallback.stale("it"));
        assert!(fallback.stale("fr"));
        let old_fallback = Record {
            checked: now() - RETRY_AFTER_SECS - 1,
            ..fallback
        };
        assert!(old_fallback.stale("it"));
    }

    #[test]
    fn other_systems_ask_again() {
        let r = Record {
            checked: now(),
            systems: vec![21, 2],
            ..Record::default()
        };
        assert!(!r.asked_other(&[2, 21]));
        assert!(r.asked_other(&[21]));
        let found = Record {
            info: Some(Info::default()),
            ..r.clone()
        };
        assert!(!found.asked_other(&[21]));
    }

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("kiln-record-{}", std::process::id()));
        let path = Record::path(&dir, 9, "Tetris (World)");
        let r = Record {
            checked: 5,
            crcs: vec![1, 2],
            info: Some(Info {
                genre: "Puzzle".into(),
                rating: Some(17),
                ..Info::default()
            }),
            lang: "en".into(),
            asked_lang: "it".into(),
            systems: vec![9, 10],
            system: Some(9),
        };
        r.save(&path).unwrap();
        assert_eq!(Record::load(&path), Some(r));
        fs::remove_dir_all(&dir).unwrap();
    }
}
