//! The scan at start: the games whose Saves changed since their last Sync,
//! found without the network.
//!
//! Kiln looks at the Saves of the games in the record and of the games in
//! MainUI's recent list. Onion adds a game to the recent list however it
//! starts (Kiln, MainUI, the GameSwitcher), so a game played for the first
//! time is there. A Save whose size or time differs from the record, a
//! Save the record does not have, and a Save the record has but the card
//! lacks all count. The time may go back, so any difference counts.

use std::collections::HashSet;

use super::file::{LocalFile as _, Save};
use super::layout::{self, Game};
use super::record::Record;
use crate::library::games::Rom;
use crate::paths::Paths;

/// The games of the record and of `recent` that need a Game sync, each
/// once.
pub fn changed(paths: &Paths, record: &Record, recent: &[Rom]) -> Vec<Game> {
    let mut seen = HashSet::new();
    let candidates = record.games().cloned().chain(recent.iter().map(Game::of));
    candidates
        .filter(|game| seen.insert(game.rompath.clone()))
        .filter(|game| needs_sync(paths, record, game))
        .collect()
}

/// Whether a Save of `game` differs from what the record has of it.
fn needs_sync(paths: &Paths, record: &Record, game: &Game) -> bool {
    let Some(files) = layout::game_files(paths, &game.rom()) else {
        return false;
    };
    files.files.iter().any(|placed| {
        let save = Save {
            saves: &files.saves,
            kind: placed.kind,
        };
        let stamp = save.stamp().ok().flatten();
        let known = record.get(&placed.remote).map(|e| e.stamp);
        stamp != known
    })
}
