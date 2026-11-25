//! The time zone that Settings sets, where Kiln can (`CAPS.time_zone`).
//!
//! Kiln keeps the zone in the `time_zone` key of its `settings.json` and
//! reads it only from there. On the RG35XXSP Kiln also pushes it to the
//! firmware's `/etc/localtime`, for RetroArch and the firmware's programs
//! (`rg35xxsp::timezone`). On the stock Miyoo firmware only Kiln's clock
//! uses it (`miyoo::timezone`). On Onion, Tweaks sets the zone and Kiln
//! only reads Onion's TZ string.

use std::io;

use crate::paths::Paths;

pub use crate::os::zone::UTC;

/// The zone of an empty `time_zone` key: the firmware's on the
/// RG35XXSP, Kiln's old `App/Kiln/timezone` file on the stock Miyoo
/// firmware. Kiln reads it once, to fill the key.
pub fn import(paths: &Paths) -> Option<String> {
    #[cfg(feature = "miyoo")]
    return super::miyoo::timezone::import(&paths.app_dir.join("timezone"));
    #[cfg(feature = "rg35xxsp")]
    {
        let _ = paths;
        Some(super::rg35xxsp::timezone::Files::new(std::path::Path::new("/")).current())
    }
}

/// Sets `TZ` when Kiln starts, from the `time_zone` key, or from the
/// firmware's zone while the key is empty. On Onion, from Tweaks' TZ
/// string in `Paths::tz`.
pub fn init(paths: &Paths, zone: &str) {
    if !super::CAPS.time_zone {
        crate::console::device::init_timezone(&paths.tz);
        return;
    }
    let zone = if zone.is_empty() {
        import(paths).unwrap_or_else(|| UTC.to_owned())
    } else {
        zone.to_owned()
    };
    apply(&zone);
}

/// The zones to choose from, sorted, without UTC.
pub fn list() -> Vec<String> {
    #[cfg(feature = "miyoo")]
    return super::miyoo::timezone::list();
    #[cfg(feature = "rg35xxsp")]
    return super::rg35xxsp::timezone::Files::new(std::path::Path::new("/")).list();
}

/// Pushes the zone to the firmware, where it has one, and gives it to
/// Kiln's clock. The caller saves it in `settings.json`.
pub fn set(zone: &str) -> io::Result<()> {
    #[cfg(feature = "miyoo")]
    if super::miyoo::timezone::tz_string(zone).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no time zone {zone}"),
        ));
    }
    #[cfg(feature = "rg35xxsp")]
    super::rg35xxsp::timezone::Files::new(std::path::Path::new("/")).set(zone)?;
    apply(zone);
    Ok(())
}

/// Sets `TZ` for a zone. musl reads `TZ` again whenever it changes, so
/// Kiln's clock uses the new value from its next reading.
fn apply(zone: &str) {
    // On the RG35XXSP musl takes the zone's name and reads its file from
    // /usr/share/zoneinfo. The stock Miyoo firmware has no zoneinfo, so
    // Kiln gives musl the zone's POSIX TZ string.
    #[cfg(feature = "miyoo")]
    let Some(tz) = super::miyoo::timezone::tz_string(zone) else {
        return;
    };
    #[cfg(feature = "rg35xxsp")]
    let tz = zone;
    // SAFETY: Kiln's other threads read the environment only through
    // std::env, which takes the same lock as set_var, and only the main
    // thread, which calls this, asks libc for the local time.
    unsafe { std::env::set_var("TZ", tz) };
}

/// The region of a zone: `Europe` for `Europe/Rome`.
pub fn region(zone: &str) -> &str {
    zone.split_once('/').map_or(zone, |(r, _)| r)
}

/// A zone's name without its region, as people write it:
/// `Argentina / Buenos Aires` for `America/Argentina/Buenos_Aires`.
pub fn city(zone: &str) -> String {
    let rest = zone.split_once('/').map_or(zone, |(_, c)| c);
    rest.replace('_', " ").replace('/', " / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_region_and_the_city() {
        assert_eq!(region("Europe/Rome"), "Europe");
        assert_eq!(city("Europe/Rome"), "Rome");
        assert_eq!(
            city("America/Argentina/Buenos_Aires"),
            "Argentina / Buenos Aires"
        );
    }
}
