//! What the layers share: the source and system descriptions, the names and
//! categories of games, the saved queue and its jobs, the account, the
//! paths and the ROM folders on the cards. Nothing here fetches anything.

pub mod credentials;
pub mod glob;
pub mod indexfile;
pub mod jobs;
pub mod names;
pub mod paths;
pub mod roms;
pub mod sources;
pub mod systems;
