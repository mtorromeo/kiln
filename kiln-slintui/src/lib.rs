//! Slint on handheld consoles without a windowing system: the Miyoo Mini
//! Flip (feature `miyoo`) and the Anbernic RG35XXSP (feature `rg35xxsp`).
//!
//! The software renderer draws into a RAM buffer, and [`Screen`] copies the
//! dirty area to `/dev/fb0` with page flipping. Buttons come from the
//! evdev device of the console. Background threads wake the UI loop through a
//! [`Waker`] eventfd that the loop's `poll` waits on together with the
//! buttons. [`fonts`] adds a fallback font for the scripts the bundled font
//! lacks.

pub mod fb;
pub mod fonts;
pub mod input;
mod screen;
mod waker;

pub use input::{KeyState, keys};
pub use screen::{Driver, Screen};
pub use waker::Waker;

/// Logs to stderr. Every crate logs warnings. This crate and `target` (the
/// app's crate name with underscores, e.g. `kiln`) also log info.
pub fn init_logging(target: &'static str) {
    use tracing_subscriber::filter::{LevelFilter, Targets};
    use tracing_subscriber::prelude::*;
    let filter = Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target(target, LevelFilter::INFO)
        .with_target("kiln_slintui", LevelFilter::INFO);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(std::io::stderr),
        )
        .with(filter)
        .init();
}
