//! Downloading games: the catalogues of each folder's download sources
//! (`.kiln.toml`), the transports that fetch their files, a BitTorrent
//! client, romhacking.net patches and libretro thumbnails. PICO-8 carts
//! come from the Lexaloffle BBS.
//!
//! The layers, from the bottom up:
//!
//! - `model`: the descriptions that every layer reads, and the saved queue;
//! - `transport`: fetching a file or a range of it, one module per scheme;
//! - `torrent`: the `.torrent` bytes, the BitTorrent transport, the piece
//!   cache, and the zip directory reader that reads ranges of any transport;
//! - `opener`: picks the transport of a URL;
//! - `index`: the catalogue of a source, read from its listing or index;
//! - `install`: the patch formats, the ROM folders' library and the images;
//! - `lists` and `worker`: the rows the pages show, and the worker that runs
//!   the queue, with the events it reports.
//!
//! The UI side is in `app::finder`; this module has no Slint code.

pub mod arcade_names;
pub mod events;
pub mod gameinfo;
pub mod index;
pub mod install;
pub mod lists;
pub mod model;
pub mod opener;
pub mod screenscraper;
#[cfg(test)]
pub mod testserver;
pub mod torrent;
pub mod torrentzip;
pub mod transport;
pub mod worker;
