//! Kiln: a main user interface for handheld consoles.
//!
//! On the Miyoo Mini Flip and Mini Plus, with Onion OS or the stock
//! firmware, Kiln runs in MainUI's place (see [`home`]), or as an app from
//! MainUI's Apps menu. It writes the same files as MainUI, so the two can be
//! used side by side. On the Anbernic RG35XXSP
//! it replaces the stock frontend. [`os`] holds what differs between the
//! two.

#[macro_use]
mod i18n;

mod app;
mod console;
mod finder;
mod fsutil;
mod library;
mod meta;
mod net;
mod os;
mod paths;
mod settings;
mod systems;

use kiln_slintui::Screen;

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    if let Some(status) = key_down_query() {
        std::process::exit(status);
    }
    kiln_slintui::init_logging("kiln");
    let paths = os::paths();
    let settings_file = finder::model::paths::Paths::new(&paths.app_dir).settings;
    os::timezone::init(&paths, &settings::time_zone(&settings_file));
    init_ca_file();

    let mut screen = Screen::open()?;
    let family = load_fonts(&paths)?;
    let ui = AppWindow::new().map_err(|e| anyhow::anyhow!("{e:?}"))?;
    ui.set_font_family(family.into());
    screen.show(&ui)?;

    let net = net::spawn(paths.clone())?;
    os::spawn_power_key();
    app::home::catch_sigterm(net.wake_fd());
    let mut app = app::App::new(ui, paths, net);
    app.render();
    screen.run(&mut app);
    app.flush();
    tracing::info!("exiting");
    Ok(())
}

/// `kiln --key-down <code>` exits with 0 while the button with that key
/// code is held, and with 1 otherwise. The wrapper that runs Kiln in the
/// stock Miyoo MainUI's place checks SELECT with it, because that firmware
/// has neither `evtest` nor Onion's `detectKey`.
fn key_down_query() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--key-down") {
        return None;
    }
    let Some(code) = args.next().and_then(|a| a.parse::<usize>().ok()) else {
        eprintln!("usage: kiln --key-down <key code>");
        return Some(2);
    };
    Some(if key_down(code) { 0 } else { 1 })
}

/// Whether the input device reports `code` as held (`EVIOCGKEY`).
fn key_down(code: usize) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(device) = std::fs::File::open(kiln_slintui::input::DEVICE) else {
        return false;
    };
    // One bit per key code up to KEY_MAX (0x2ff).
    let mut bits = [0u8; 96];
    // EVIOCGKEY(len) is _IOC(_IOC_READ, 'E', 0x18, len).
    let request = (2u32 << 30) | ((bits.len() as u32) << 16) | (u32::from(b'E') << 8) | 0x18;
    // SAFETY: the kernel writes at most `bits.len()` bytes into `bits`,
    // which lives until the call returns.
    let r = unsafe { libc::ioctl(device.as_raw_fd(), request as _, bits.as_mut_ptr()) };
    r >= 0
        && bits
            .get(code / 8)
            .is_some_and(|b| b & (1 << (code % 8)) != 0)
}

/// Points `SSL_CERT_FILE` at the system's CA store when nothing set it.
/// Call it before starting any thread.
fn init_ca_file() {
    if let Some(file) = os::CA_FILE
        && std::env::var_os("SSL_CERT_FILE").is_none()
    {
        // SAFETY: called from main before any other thread exists.
        unsafe { std::env::set_var("SSL_CERT_FILE", file) };
    }
}

/// Registers the main font and the fallbacks, and returns the main font's
/// family. The main font is the one `settings.json` names, else the bundled
/// Noto Sans, else Onion's wqy-microhei. The fallbacks, in order, are Noto
/// Sans, the other fonts of `App/Kiln/fonts/` (Arabic, Bengali, Hangul) and
/// wqy-microhei, so a font without some glyphs still shows every character.
fn load_fonts(paths: &paths::Paths) -> anyhow::Result<String> {
    use kiln_slintui::fonts;
    use std::path::{Path, PathBuf};
    let settings = finder::model::paths::Paths::new(&paths.app_dir).settings;
    let configured = settings::main_font(&settings, &paths.app_dir);
    let mains: Vec<&Path> = configured
        .iter()
        .chain([&paths.font, &paths.fallback_font])
        .map(PathBuf::as_path)
        .collect();
    let mut main = None;
    for path in mains {
        match fonts::add_main(path) {
            Ok(family) => {
                tracing::info!("font: {family} ({})", path.display());
                main = Some((path, family));
                break;
            }
            Err(e) => tracing::warn!("font: {e:#}"),
        }
    }
    // Slint would panic on the first text it draws.
    let (main, family) = main.ok_or_else(|| anyhow::anyhow!("no font could be loaded"))?;
    let fallbacks = std::iter::once(paths.font.clone())
        .chain(script_fonts(&paths.font))
        .chain([paths.fallback_font.clone()])
        .filter(|p| p != main);
    for path in fallbacks {
        // Without wqy-microhei, text outside Latin (Japanese, game and
        // network names) doesn't show, but Kiln still works.
        if let Err(e) = fonts::add_fallback(&path) {
            tracing::warn!("fallback font: {e:#}");
        }
    }
    Ok(family)
}

/// The font files next to `font` other than `font`, sorted by name.
fn script_fonts(font: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Some(Ok(dir)) = font.parent().map(std::fs::read_dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = dir
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p != font)
        .filter(|p| {
            p.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| ["ttf", "otf", "ttc"].contains(&x.to_ascii_lowercase().as_str()))
        })
        .collect();
    files.sort();
    files
}
