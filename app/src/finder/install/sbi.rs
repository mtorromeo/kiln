//! LibCrypt SBI files of PlayStation discs.
//!
//! Many PAL discs have LibCrypt copy protection. pcsx_rearmed reads the
//! protection's subchannel data from `<disc>.sbi`, the disc file with its
//! extension replaced. The files come from the GitHub repository
//! opsxcq/psx-cue-sbi-collection. `data/sbi.tsv` (`tools/gen-sbi.py`) lists
//! them by serial, with the Redump names of the discs that have that serial.
//! A disc matches by its Redump name, or by a serial in its file name.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, bail, ensure};

use crate::systems::folders::RomFolder;

const DATA: &str = include_str!("../../../data/sbi.tsv");
const RAW: &str = "https://raw.githubusercontent.com/opsxcq/psx-cue-sbi-collection/master/";
/// The files are 228 or 452 bytes; anything much larger is not one.
const MAX_SIZE: usize = 64 << 10;

struct Catalogue {
    /// Lowercase Redump disc name to the file's path in the repository.
    by_name: HashMap<String, &'static str>,
    /// Serial, letters and digits only, to the file's path.
    by_serial: HashMap<&'static str, &'static str>,
}

static CATALOGUE: LazyLock<Catalogue> = LazyLock::new(|| {
    let mut c = Catalogue {
        by_name: HashMap::new(),
        by_serial: HashMap::new(),
    };
    for line in DATA.lines() {
        let mut cols = line.split('\t');
        let (Some(serial), Some(path)) = (cols.next(), cols.next()) else {
            continue;
        };
        c.by_serial.insert(serial, path);
        for name in cols
            .next()
            .unwrap_or("")
            .split('|')
            .filter(|n| !n.is_empty())
        {
            c.by_name.insert(name.to_lowercase(), path);
        }
    }
    c
});

/// Whether the system's discs can have LibCrypt.
pub fn applies(system: &RomFolder) -> bool {
    system.is_system(57)
}

/// The disc files of the game file `game`: the discs an `.m3u` lists, or
/// the file itself.
pub fn discs(game: &Path) -> Vec<PathBuf> {
    if game
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u"))
    {
        crate::library::removal::m3u_discs(game)
    } else {
        vec![game.to_owned()]
    }
}

/// The repository path of the SBI file for the disc named `stem`.
pub fn lookup(stem: &str) -> Option<&'static str> {
    let c = &*CATALOGUE;
    if let Some(path) = c.by_name.get(&stem.to_lowercase()) {
        return Some(path);
    }
    serials(stem).find_map(|s| c.by_serial.get(s.as_str()).copied())
}

/// The serials in `name`, such as "SLES-02965", "SCES_003.11" or
/// "SLES02965", as letters and digits only.
fn serials(name: &str) -> impl Iterator<Item = String> + '_ {
    let b = name.as_bytes();
    (0..b.len()).filter_map(move |i| {
        let rest = &b[i..];
        let prefix = rest.get(..4)?;
        let ok = prefix[0].eq_ignore_ascii_case(&b'S')
            && matches!(prefix[1].to_ascii_uppercase(), b'C' | b'L')
            && matches!(prefix[2].to_ascii_uppercase(), b'E' | b'U' | b'P')
            && prefix[3].eq_ignore_ascii_case(&b'S');
        if !ok || (i > 0 && b[i - 1].is_ascii_alphanumeric()) {
            return None;
        }
        let mut j = 4;
        if matches!(rest.get(j), Some(b'-' | b'_' | b' ')) {
            j += 1;
        }
        let mut digits = String::new();
        while digits.len() < 5 {
            match rest.get(j) {
                Some(d) if d.is_ascii_digit() => digits.push(*d as char),
                Some(b'.') if digits.len() == 3 => {}
                _ => return None,
            }
            j += 1;
        }
        if rest.get(j).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        Some(format!(
            "{}{digits}",
            String::from_utf8_lossy(prefix).to_uppercase()
        ))
    })
}

/// The SBI file a disc file needs next to it.
pub fn sbi_path(disc: &Path) -> PathBuf {
    disc.with_extension("sbi")
}

/// The discs of `game` that have an SBI file in the catalogue but none next
/// to them, with the file's repository path.
pub fn missing(game: &Path) -> Vec<(PathBuf, &'static str)> {
    discs(game)
        .into_iter()
        .filter(|d| !sbi_path(d).exists())
        .filter_map(|d| {
            let stem = d.file_stem()?.to_string_lossy().into_owned();
            Some((d, lookup(&stem)?))
        })
        .collect()
}

fn url(path: &str) -> anyhow::Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(RAW).expect("base URL parses");
    url.path_segments_mut()
        .map_err(|()| anyhow::anyhow!("base URL has no path"))?
        .pop_if_empty()
        .extend(path.split('/'));
    Ok(url)
}

/// Checks that `data` looks like an SBI file: the magic "SBI\0" and a small
/// size.
fn check(data: &[u8]) -> anyhow::Result<()> {
    ensure!(data.starts_with(b"SBI\0"), "not an SBI file");
    ensure!(data.len() <= MAX_SIZE, "SBI file of {} bytes", data.len());
    Ok(())
}

/// Writes `data` as the SBI file of `disc`, through a `.part` file.
fn save(disc: &Path, data: &[u8]) -> anyhow::Result<()> {
    check(data)?;
    let dest = sbi_path(disc);
    let part = dest.with_extension("sbi.part");
    fs::write(&part, data).with_context(|| format!("writing {}", part.display()))?;
    fs::rename(&part, &dest).with_context(|| format!("moving to {}", dest.display()))
}

/// Downloads the missing SBI files of the game file `game` (a `.cue`,
/// `.chd`, `.m3u` and so on). Returns how many it saved.
pub async fn fetch(http: &reqwest::Client, game: &Path) -> anyhow::Result<usize> {
    let mut saved = 0;
    for (disc, path) in missing(game) {
        let url = url(path)?;
        let resp = http
            .get(url.clone())
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .with_context(|| format!("fetching {url}"))?;
        if !resp.status().is_success() {
            bail!("{url}: HTTP {}", resp.status());
        }
        let data = resp
            .bytes()
            .await
            .with_context(|| format!("reading {url}"))?;
        save(&disc, &data).with_context(|| format!("SBI file of {}", disc.display()))?;
        tracing::info!("saved {}", sbi_path(&disc).display());
        saved += 1;
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("kiln-test-sbi-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const FF9_DISC2: &str = "emuparadise.me/Final Fantasy IX (E) (Disc 2) [SLES-12965]/\
                             Final Fantasy IX (E) (Disc 2) [SLES-12965].sbi";

    #[test]
    fn finds_discs_by_redump_name_and_by_serial() {
        assert_eq!(
            lookup("Final Fantasy IX (Europe) (Disc 2)"),
            Some(FF9_DISC2)
        );
        assert_eq!(
            lookup("final fantasy ix (europe) (disc 2)"),
            Some(FF9_DISC2)
        );
        assert_eq!(lookup("FF9 CD2 [SLES-12965]"), Some(FF9_DISC2));
        assert_eq!(lookup("FF9 SLES_129.65"), Some(FF9_DISC2));
        assert_eq!(lookup("Final Fantasy IX (USA) (Disc 2)"), None);
        assert_eq!(lookup("XSLES-12965"), None, "a serial starts a word");
        assert_eq!(lookup("SLES-129651"), None, "a serial has five digits");
    }

    #[test]
    fn every_catalogue_row_has_a_redump_name() {
        for line in DATA.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            assert_eq!(cols.len(), 3, "{line}");
            assert!(!cols[2].is_empty(), "{line}");
            assert!(cols[1].ends_with(".sbi"), "{line}");
        }
    }

    #[test]
    fn missing_lists_the_discs_without_their_file() {
        let t = TempDir::new("missing");
        let hidden = t.0.join(".Final Fantasy IX (Europe)");
        fs::create_dir_all(&hidden).unwrap();
        for d in 1..=2 {
            fs::write(
                hidden.join(format!("Final Fantasy IX (Europe) (Disc {d}).cue")),
                "",
            )
            .unwrap();
        }
        fs::write(hidden.join("Final Fantasy IX (Europe) (Disc 1).sbi"), "").unwrap();
        let m3u = t.0.join("Final Fantasy IX (Europe).m3u");
        fs::write(
            &m3u,
            ".Final Fantasy IX (Europe)/Final Fantasy IX (Europe) (Disc 1).cue\n\
             .Final Fantasy IX (Europe)/Final Fantasy IX (Europe) (Disc 2).cue\n",
        )
        .unwrap();
        let disc2 = hidden.join("Final Fantasy IX (Europe) (Disc 2).cue");
        assert_eq!(missing(&m3u), [(disc2.clone(), FF9_DISC2)]);
        assert!(missing(&t.0.join("Tetris (USA).cue")).is_empty());

        save(&disc2, b"SBI\0rest").unwrap();
        assert_eq!(
            fs::read(hidden.join("Final Fantasy IX (Europe) (Disc 2).sbi")).unwrap(),
            b"SBI\0rest"
        );
        assert!(missing(&m3u).is_empty());
    }

    #[test]
    fn rejects_what_is_not_an_sbi_file() {
        let t = TempDir::new("check");
        let disc = t.0.join("Game.cue");
        assert!(save(&disc, b"<html>404</html>").is_err());
        assert!(save(&disc, &[b"SBI\0".as_slice(), &vec![0; MAX_SIZE]].concat()).is_err());
        assert!(!sbi_path(&disc).exists());
    }

    #[test]
    fn url_encodes_each_segment() {
        assert_eq!(
            url("emuparadise.me/Italian Job, The (E) [SLES-03489]/a b.sbi")
                .unwrap()
                .as_str(),
            "https://raw.githubusercontent.com/opsxcq/psx-cue-sbi-collection/master/\
             emuparadise.me/Italian%20Job,%20The%20(E)%20[SLES-03489]/a%20b.sbi"
        );
    }

    /// Downloads a real file. Run with `--ignored`.
    #[tokio::test]
    #[ignore]
    async fn downloads_an_sbi_file() {
        let t = TempDir::new("net");
        let cue = t.0.join("MediEvil (Europe).cue");
        fs::write(&cue, "").unwrap();
        let http = reqwest::Client::new();
        assert_eq!(fetch(&http, &cue).await.unwrap(), 1);
        let data = fs::read(t.0.join("MediEvil (Europe).sbi")).unwrap();
        assert!(data.starts_with(b"SBI\0"));
    }
}
