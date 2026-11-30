//! The scan at start: the games whose Saves or Savestates changed since
//! their last Sync, found without the network.
//!
//! Kiln looks at the Saves of the games in the record and of the games in
//! MainUI's recent list. Onion adds a game to the recent list however it
//! starts (Kiln, MainUI, the GameSwitcher), so a game played for the first
//! time is there. A Save whose size or time differs from the record, a
//! Save the record does not have, and a Save the record has but the card
//! lacks all count. The time may go back, so any difference counts. With
//! Savestates on, the same goes for each Savestate of the game's core.

use std::collections::HashSet;

use super::layout::{self, Game};
use super::record::Record;
use super::status;
use crate::library::games::Rom;
use crate::paths::Paths;

/// The games of the record and of `recent` that need a Game sync, each
/// once. With `states`, a change of a Savestate counts too.
pub fn changed(paths: &Paths, record: &Record, recent: &[Rom], states: bool) -> Vec<Game> {
    let mut seen = HashSet::new();
    let candidates = record.games().cloned().chain(recent.iter().map(Game::of));
    candidates
        .filter(|game| seen.insert(game.rompath.clone()))
        .filter(|game| {
            layout::game_files(paths, &game.rom())
                .is_some_and(|files| status::of(record, &files, states).needs_sync())
        })
        .collect()
}
