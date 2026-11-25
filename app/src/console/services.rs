//! Onion's network services, as the Tweaks app sets them: Samba, HTTP, SSH,
//! FTP, Telnet and VNC.
//!
//! Each service has a flag file in `.tmp_update/config/`. Onion's network
//! script reads the flags and starts or stops the servers. VNC has no part
//! in the script: Tweaks starts `vncserver` itself, and Kiln does the same
//! in `net.rs`. The Samba shares are the `available` lines of `smb.conf`.

use std::io;
use std::path::Path;

/// A service that Onion's network script starts and stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Smbd,
    Http,
    Ssh,
    Ftp,
    Telnet,
}

impl Service {
    pub const ALL: [Service; 5] = [
        Service::Smbd,
        Service::Http,
        Service::Ssh,
        Service::Ftp,
        Service::Telnet,
    ];

    /// The first argument of `update_networking.sh`.
    pub fn script_name(self) -> &'static str {
        match self {
            Service::Smbd => "smbd",
            Service::Http => "http",
            Service::Ssh => "ssh",
            Service::Ftp => "ftp",
            Service::Telnet => "telnet",
        }
    }

    /// The flag file that turns the service on.
    pub fn flag(self) -> &'static str {
        match self {
            Service::Smbd => ".smbdState",
            Service::Http => ".httpState",
            Service::Ssh => ".sshState",
            Service::Ftp => ".ftpState",
            Service::Telnet => ".telnetState",
        }
    }

    /// The flag file that turns on the login, for the services that have one.
    pub fn auth_flag(self) -> Option<&'static str> {
        match self {
            Service::Http => Some(".authhttpState"),
            Service::Ssh => Some(".authsshState"),
            Service::Ftp => Some(".authftpState"),
            Service::Smbd | Service::Telnet => None,
        }
    }

    /// The protocol's name, the same in every language.
    pub fn label(self) -> &'static str {
        match self {
            Service::Smbd => "Samba",
            Service::Http => "HTTP",
            Service::Ssh => "SSH",
            Service::Ftp => "FTP",
            Service::Telnet => "Telnet",
        }
    }
}

pub const VNC_FLAG: &str = ".vncServer";
/// Holds the VNC framerate as a number.
pub const VNC_FPS_FILE: &str = ".vncfps";
pub const VNC_FPS_MIN: u8 = 1;
pub const VNC_FPS_MAX: u8 = 20;
/// Present when the services keep running during games. Tweaks shows the
/// opposite setting, "Disable services in game".
pub const KEEP_ALIVE_FLAG: &str = ".keepServicesAlive";

/// The state of every service, read from the flag files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Services {
    pub on: [bool; 5],
    pub auth: [bool; 5],
    pub vnc: bool,
    pub keep_alive: bool,
}

impl Services {
    pub fn read(config_dir: &Path) -> Self {
        let mut s = Self {
            vnc: flag(config_dir, VNC_FLAG),
            keep_alive: flag(config_dir, KEEP_ALIVE_FLAG),
            ..Self::default()
        };
        for (i, service) in Service::ALL.into_iter().enumerate() {
            s.on[i] = flag(config_dir, service.flag());
            s.auth[i] = service.auth_flag().is_some_and(|f| flag(config_dir, f));
        }
        s
    }

    pub fn is_on(&self, service: Service) -> bool {
        self.on[service as usize]
    }

    pub fn set_on(&mut self, service: Service, on: bool) {
        self.on[service as usize] = on;
    }

    pub fn has_auth(&self, service: Service) -> bool {
        self.auth[service as usize]
    }

    pub fn set_auth(&mut self, service: Service, on: bool) {
        self.auth[service as usize] = on;
    }
}

pub fn flag(config_dir: &Path, key: &str) -> bool {
    config_dir.join(key).exists()
}

/// Sets a flag the way Onion's `config_flag_set` does: `key` exists when
/// the flag is on and `key_` exists when it is off.
pub fn set_flag(config_dir: &Path, key: &str, on: bool) -> io::Result<()> {
    let shown = config_dir.join(key);
    let hidden = config_dir.join(format!("{key}_"));
    let (create, remove) = if on { (shown, hidden) } else { (hidden, shown) };
    std::fs::File::create(create)?;
    match std::fs::remove_file(remove) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The VNC framerate that Tweaks saved, or its default of 20.
pub fn vnc_fps(config_dir: &Path) -> u8 {
    std::fs::read_to_string(config_dir.join(VNC_FPS_FILE))
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .map_or(VNC_FPS_MAX, |v| v.clamp(VNC_FPS_MIN, VNC_FPS_MAX))
}

pub fn set_vnc_fps(config_dir: &Path, fps: u8) -> io::Result<()> {
    std::fs::write(config_dir.join(VNC_FPS_FILE), fps.to_string())
}

/// A share in `smb.conf` that has an `available` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// The name between the brackets.
    pub section: String,
    /// The name Tweaks shows: a `__` prefix marks a share of the whole SD
    /// card, shown without the prefix and with " (!)".
    pub name: String,
    pub available: bool,
}

/// The section name of a `[name]` line.
fn section_of(line: &str) -> Option<&str> {
    line.trim().strip_prefix('[')?.strip_suffix(']')
}

/// The value of an `available = 1` line.
fn available_of(line: &str) -> Option<bool> {
    let (key, value) = line.split_once('=')?;
    (key.trim() == "available").then(|| value.trim() == "1")
}

pub fn parse_shares(conf: &str) -> Vec<Share> {
    let mut shares = Vec::new();
    let mut section: Option<&str> = None;
    for line in conf.lines() {
        if let Some(s) = section_of(line) {
            section = Some(s).filter(|s| *s != "global" && !s.is_empty());
            continue;
        }
        let (Some(s), Some(available)) = (section, available_of(line)) else {
            continue;
        };
        if shares.iter().any(|sh: &Share| sh.section == s) {
            continue;
        }
        let name = match s.strip_prefix("__") {
            Some(rest) => format!("{rest} (!)"),
            None => s.to_owned(),
        };
        shares.push(Share {
            section: s.to_owned(),
            name,
            available,
        });
    }
    shares
}

/// `conf` with the `available` line of `section` set to `on`, and every
/// other byte kept. `None` when the section has no such line.
pub fn set_available(conf: &str, section: &str, on: bool) -> Option<String> {
    let mut out = String::with_capacity(conf.len());
    let mut current: Option<&str> = None;
    let mut done = false;
    for line in conf.split_inclusive('\n') {
        if let Some(s) = section_of(line) {
            current = Some(s);
        } else if !done && current == Some(section) && available_of(line).is_some() {
            let eol = &line[line.trim_end_matches(['\r', '\n']).len()..];
            out.push_str(&format!("available = {}{eol}", u8::from(on)));
            done = true;
            continue;
        }
        out.push_str(line);
    }
    done.then_some(out)
}

/// Writes `smb.conf` through a temporary file and a rename.
pub fn write_conf(path: &Path, conf: &str) -> io::Result<()> {
    let tmp = path.with_extension("conf.tmp");
    std::fs::write(&tmp, conf)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const CONF: &str = "## Onion smb.conf\n\n[global]\n\nworkgroup = workgroup\n\
        available = 1\n\n[BIOS]\nvalid users = onion\npath = /mnt/SDCARD/BIOS\n\
        available = 1\n\n[Video filters]\npath = /mnt/SDCARD/RetroArch\n\
        available = 1\n\n[NoLine]\npath = /x\n\n[__SDCARD]\npath = /mnt/SDCARD/\n\
        public = 0\navailable = 0\n";

    fn tempdir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kiln-test-services-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn shares_skip_global_and_sections_without_available() {
        let shares = parse_shares(CONF);
        let names: Vec<_> = shares.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["BIOS", "Video filters", "SDCARD (!)"]);
        assert_eq!(shares[2].section, "__SDCARD");
        assert!(shares[0].available);
        assert!(!shares[2].available);
    }

    #[test]
    fn set_available_changes_one_line() {
        let out = set_available(CONF, "__SDCARD", true).unwrap();
        assert_eq!(
            out,
            CONF.replace("public = 0\navailable = 0", "public = 0\navailable = 1")
        );
        let out = set_available(CONF, "BIOS", false).unwrap();
        assert!(out.contains("/BIOS\navailable = 0\n"));
        assert!(out.contains("/RetroArch\navailable = 1\n"));
        assert!(set_available(CONF, "NoLine", true).is_none());
        assert!(set_available(CONF, "Missing", true).is_none());
    }

    #[test]
    fn flags_follow_onion() {
        let dir = tempdir("flags");
        set_flag(&dir, ".sshState", true).unwrap();
        assert!(dir.join(".sshState").exists());
        assert!(!dir.join(".sshState_").exists());
        set_flag(&dir, ".sshState", false).unwrap();
        assert!(!dir.join(".sshState").exists());
        assert!(dir.join(".sshState_").exists());
        let s = Services::read(&dir);
        assert!(!s.is_on(Service::Ssh));
        set_flag(&dir, ".authftpState", true).unwrap();
        assert!(Services::read(&dir).has_auth(Service::Ftp));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn vnc_fps_defaults_and_clamps() {
        let dir = tempdir("fps");
        assert_eq!(vnc_fps(&dir), 20);
        set_vnc_fps(&dir, 7).unwrap();
        assert_eq!(vnc_fps(&dir), 7);
        std::fs::write(dir.join(VNC_FPS_FILE), "0").unwrap();
        assert_eq!(vnc_fps(&dir), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
