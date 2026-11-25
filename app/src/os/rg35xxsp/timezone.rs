//! The time zone, which the firmware leaves at UTC.
//!
//! The firmware is Ubuntu: `/etc/timezone` names the zone and
//! `/etc/localtime` links to its file in `/usr/share/zoneinfo`. Kiln
//! changes both, so RetroArch and the firmware's programs get the zone
//! too. musl takes a zone name in `TZ` and reads its file from
//! `/usr/share/zoneinfo`, so Kiln's own clock follows `TZ` (see
//! `os::timezone::set`).

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use crate::os::timezone::UTC;

/// Where the firmware keeps the zone, under a root folder (`/` on the
/// console).
#[derive(Debug, Clone)]
pub struct Files {
    pub zoneinfo: PathBuf,
    pub localtime: PathBuf,
    pub name: PathBuf,
}

impl Files {
    pub fn new(root: &Path) -> Self {
        Self {
            zoneinfo: root.join("usr/share/zoneinfo"),
            localtime: root.join("etc/localtime"),
            name: root.join("etc/timezone"),
        }
    }

    /// The zone the firmware is set to, `Etc/UTC` when it names none.
    pub fn current(&self) -> String {
        fs::read_to_string(&self.name)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| UTC.to_owned())
    }

    /// The zones of `zone.tab`, one per area of a country, sorted. Each
    /// is `Region/City` or `Region/Area/City`, and its file exists.
    pub fn list(&self) -> Vec<String> {
        let Ok(tab) = fs::read_to_string(self.zoneinfo.join("zone.tab")) else {
            return Vec::new();
        };
        let mut zones: Vec<String> = tab
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split('\t').nth(2))
            .filter(|z| z.contains('/') && self.zoneinfo.join(z).is_file())
            .map(str::to_owned)
            .collect();
        zones.sort();
        zones.dedup();
        zones
    }

    /// Sets the firmware's zone: `/etc/timezone` and the `/etc/localtime`
    /// link, each replaced through a new file and a rename.
    pub fn set(&self, zone: &str) -> io::Result<()> {
        let target = self.zoneinfo.join(zone);
        if !valid(zone) || !target.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no time zone {zone}"),
            ));
        }
        let tmp = with_suffix(&self.localtime, ".kiln");
        let _ = fs::remove_file(&tmp);
        symlink(&target, &tmp)?;
        fs::rename(&tmp, &self.localtime)?;
        let tmp = with_suffix(&self.name, ".kiln");
        fs::write(&tmp, format!("{zone}\n"))?;
        fs::rename(&tmp, &self.name)
    }
}

/// A zone name with no way out of the zoneinfo folder.
fn valid(zone: &str) -> bool {
    !zone.is_empty()
        && !zone.starts_with('/')
        && zone
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn root(name: &str) -> (TempDir, Files) {
        let dir = std::env::temp_dir().join(format!("kiln-test-tz-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let files = Files::new(&dir);
        for zone in ["Etc/UTC", "Europe/Rome", "America/Argentina/Buenos_Aires"] {
            let path = files.zoneinfo.join(zone);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, "TZif").expect("zone");
        }
        fs::write(
            files.zoneinfo.join("zone.tab"),
            "# comment\n\
             IT\t+4154+01229\tEurope/Rome\n\
             AR\t-3436-05827\tAmerica/Argentina/Buenos_Aires\n\
             XX\t+0000+00000\tEurope/Missing\n\
             SM\t+4355+01228\tEurope/Rome\n",
        )
        .expect("zone.tab");
        fs::create_dir_all(dir.join("etc")).expect("etc");
        symlink(files.zoneinfo.join(UTC), &files.localtime).expect("link");
        fs::write(&files.name, "Etc/UTC\n").expect("timezone");
        (TempDir(dir), files)
    }

    #[test]
    fn lists_the_zones_that_exist() {
        let (_dir, files) = root("list");
        assert_eq!(
            files.list(),
            ["America/Argentina/Buenos_Aires", "Europe/Rome"]
        );
    }

    #[test]
    fn sets_the_name_and_the_link() {
        let (_dir, files) = root("set");
        assert_eq!(files.current(), UTC);
        files.set("Europe/Rome").expect("set");
        assert_eq!(files.current(), "Europe/Rome");
        assert_eq!(
            fs::read_link(&files.localtime).expect("link"),
            files.zoneinfo.join("Europe/Rome")
        );
    }

    #[test]
    fn refuses_a_zone_it_does_not_have() {
        let (_dir, files) = root("refuse");
        assert!(files.set("Europe/Missing").is_err());
        assert!(files.set("../../etc/passwd").is_err());
        assert!(files.set("").is_err());
        assert_eq!(files.current(), UTC);
    }
}
