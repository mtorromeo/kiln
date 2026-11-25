//! The time zone on the stock Miyoo firmware, which has none.
//!
//! The firmware's root filesystem is read-only and has no zoneinfo files,
//! so Kiln cannot set `/etc/localtime`. musl takes a POSIX TZ string in
//! `TZ`, such as `CET-1CEST,M3.5.0,M10.5.0/3`, and needs no file for it.
//! `data/zones.tsv` (`tools/gen-zones.py`) maps each zone of `zone.tab` to
//! the string of its current rules. Kiln keeps the zone's name in
//! `settings.json` and sets `TZ` from the table, so the zone applies to
//! Kiln's own clock. The firmware's programs and the games keep UTC.

use std::fs;
use std::path::Path;

use crate::os::zone::UTC;

const ZONES: &str = include_str!("../../../data/zones.tsv");

/// The zones of the table, sorted.
pub fn list() -> Vec<String> {
    ZONES
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(zone, _)| zone.to_owned())
        .collect()
}

/// The TZ string of a zone. UTC has its own.
pub fn tz_string(zone: &str) -> Option<&'static str> {
    if zone == UTC {
        return Some("UTC0");
    }
    ZONES
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(z, _)| *z == zone)
        .map(|(_, tz)| tz)
}

/// The zone in Kiln's old `App/Kiln/timezone` file, when it names one
/// Kiln knows. Kiln read the zone from there before it kept it in
/// `settings.json`.
pub fn import(file: &Path) -> Option<String> {
    fs::read_to_string(file)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|z| tz_string(z).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_the_zones() {
        assert_eq!(tz_string("Europe/Rome"), Some("CET-1CEST,M3.5.0,M10.5.0/3"));
        assert_eq!(tz_string(UTC), Some("UTC0"));
        assert_eq!(tz_string("Europe/Missing"), None);
        let zones = list();
        assert!(zones.len() > 300);
        assert!(zones.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn imports_the_old_file() {
        let dir = std::env::temp_dir().join(format!("kiln-test-stock-tz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("timezone");
        assert_eq!(import(&file), None);
        fs::write(&file, "Asia/Tokyo\n").unwrap();
        assert_eq!(import(&file).as_deref(), Some("Asia/Tokyo"));
        fs::write(&file, "Nowhere/City\n").unwrap();
        assert_eq!(import(&file), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
