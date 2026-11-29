//! Save sync: keeping the Saves of this console in step with a Sync
//! storage.
//!
//! [`record`] keeps what Kiln knew of each file at its last Sync with one
//! Sync storage. [`decide`] turns the record and the two sides of a file
//! into what to do with it. [`file`] does it for one file on a share.
//! [`layout`] names a game's Saves on the storage, [`scan`] finds the
//! games whose Saves changed, and [`thread`] runs the Syncs.

pub mod decide;
pub mod file;
pub mod layout;
pub mod record;
pub mod scan;
pub mod thread;
