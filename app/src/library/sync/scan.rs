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

use super::file::{LocalFile as _, Save, State};
use super::layout::{self, Game};
use super::record::Record;
use crate::library::games::Rom;
use crate::paths::Paths;

/// The games of the record and of `recent` that need a Game sync, each
/// once. With `states`, a change of a Savestate counts too.
pub fn changed(paths: &Paths, record: &Record, recent: &[Rom], states: bool) -> Vec<Game> {
    let mut seen = HashSet::new();
    let candidates = record.games().cloned().chain(recent.iter().map(Game::of));
    candidates
        .filter(|game| seen.insert(game.rompath.clone()))
        .filter(|game| needs_sync(paths, record, game, states))
        .collect()
}

/// Whether a file of `game` differs from what the record has of it.
fn needs_sync(paths: &Paths, record: &Record, game: &Game, states: bool) -> bool {
    let Some(files) = layout::game_files(paths, &game.rom()) else {
        return false;
    };
    let differs = |remote: &str, stamp: Option<_>| record.get(remote).map(|e| e.stamp) != stamp;
    let saves = files.files.iter().any(|placed| {
        let save = Save {
            saves: &files.saves,
            kind: placed.kind,
        };
        differs(&placed.remote, save.stamp().ok().flatten())
    });
    saves || (states && states_changed(record, &files))
}

/// Whether a Savestate of the game is new, changed or gone since the
/// record.
fn states_changed(record: &Record, files: &layout::GameFiles) -> bool {
    let folder = &files.states_folder;
    let stamp = |name: &str| {
        let local = State {
            states: &files.states,
            name,
        };
        local.stamp().ok().flatten()
    };
    let here = files.states.names().unwrap_or_default();
    let changed_here = here
        .iter()
        .any(|name| record.get(&folder.file(name)).map(|e| e.stamp) != stamp(name));
    changed_here
        || record
            .paths_under(&folder.dir)
            .map(|p| &p[folder.dir.len()..])
            .any(|name| files.states.owns(name) && !here.iter().any(|h| h == name))
}
