//! Save sync: keeping the Saves of this console in step with a Sync
//! storage.
//!
//! [`record`] keeps what Kiln knew of each file at its last Sync with one
//! Sync storage. [`decide`] turns the record and the two sides of a file
//! into what to do with it. [`file`] does it for one file on a share.
//! [`layout`] names a game's Saves and Savestates on the storage,
//! [`shared`] finds the games whose files are one file here, [`writers`]
//! keeps who wrote each file there, [`scan`] finds the games whose files
//! changed, [`status`] tells the user where a game stands, [`listings`]
//! reads the storage's folders once for a Bulk sync, and [`thread`] runs
//! the Syncs.

pub mod compat;
pub mod decide;
pub mod file;
pub mod layout;
pub mod listings;
pub mod record;
pub mod scan;
pub mod shared;
pub mod status;
pub mod thread;
pub mod writers;
