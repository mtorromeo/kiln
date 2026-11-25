//! MainUI's favourites, `Roms/favourite.json`: one JSON object per line,
//! `{"label","launch","type","imgpath","rompath"}`, sorted by label without
//! regard to case. A game's `type` is 5; MainUI can also add apps (type 3),
//! which Kiln keeps but does not show.
//!
//! Lines are kept byte for byte, as in the recent list, because MainUI can
//! write bytes that are not UTF-8.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::library::games::{Rom, write_replace};

const GAME: i64 = 5;

fn read(file: &Path) -> io::Result<Vec<u8>> {
    match fs::read(file) {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|&b| b == b'\n')
        .filter(|l| !l.trim_ascii().is_empty())
}

fn parse(line: &[u8]) -> Option<Map<String, Value>> {
    serde_json::from_slice(line).ok()
}

fn rom(entry: &Map<String, Value>) -> Option<Rom> {
    if entry.get("type").and_then(Value::as_i64) != Some(GAME) {
        return None;
    }
    let get = |key: &str| entry.get(key).and_then(Value::as_str);
    let listed = get("launch")?;
    let (mut launch, rompath) = split_rompath(listed, get("rompath")?);
    // Onion's shortcuts to a system ("launch":"setstate") are not games.
    if !launch.starts_with('/') {
        return None;
    }
    // Search lists its own app as `launch` and the emulator's script
    // before the game. Kiln lists the emulator as `launch` and its own
    // script for the core before the game.
    let mut script = None;
    if launch != listed && is_emulator(listed) {
        script = Some(PathBuf::from(launch));
        launch = listed;
    }
    Some(Rom {
        label: get("label")?.to_owned(),
        launch: PathBuf::from(launch),
        rompath: PathBuf::from(rompath),
        imgpath: PathBuf::from(get("imgpath").unwrap_or("")),
        script,
    })
}

/// The games in a MainUI list (favourites, or the recent list, which has
/// the same lines), in file order.
pub fn load(file: &Path) -> Vec<Rom> {
    let data = read(file).unwrap_or_default();
    lines(&data)
        .filter_map(parse)
        .filter_map(|e| rom(&e))
        .collect()
}

/// Whether `rompath` is in the favourites.
pub fn contains(file: &Path, rompath: &Path) -> bool {
    load(file).iter().any(|r| r.rompath == rompath)
}

/// Whether `launch` is the script of an emulator, `Emu/<X>/…` or
/// `RApp/<X>/…`.
fn is_emulator(launch: &str) -> bool {
    let mut parts = Path::new(launch).components().rev().skip(2);
    parts
        .next()
        .is_some_and(|c| c.as_os_str() == "Emu" || c.as_os_str() == "RApp")
}

/// Games started from the Search app store `<launch script>:<rom>` as
/// `rompath`; runtime.sh splits it the same way and runs that script.
fn split_rompath<'a>(launch: &'a str, rompath: &'a str) -> (&'a str, &'a str) {
    rompath.split_once(':').unwrap_or((launch, rompath))
}

/// Whether a list line is for the game at `rompath`.
pub fn same_rom(line: &[u8], rompath: &Path) -> bool {
    let want = rompath.to_string_lossy();
    parse(line).is_some_and(|e| {
        e.get("rompath")
            .and_then(Value::as_str)
            .is_some_and(|r| split_rompath("", r).1 == want)
    })
}

/// Adds `rom` where its label sorts, replacing an entry for the same file.
pub fn add(file: &Path, rom: &Rom) -> io::Result<()> {
    let data = read(file)?;
    let entry = json!({
        "label": rom.label,
        "launch": rom.launch.to_string_lossy(),
        "type": GAME,
        "imgpath": rom.imgpath.to_string_lossy(),
        "rompath": rom.list_rompath(),
    });
    let key = rom.label.to_lowercase();
    let mut out = Vec::new();
    let mut added = false;
    for line in lines(&data).filter(|l| !same_rom(l, &rom.rompath)) {
        let after = parse(line)
            .and_then(|e| {
                e.get("label")
                    .and_then(Value::as_str)
                    .map(str::to_lowercase)
            })
            .is_some_and(|label| label > key);
        if after && !added {
            out.extend_from_slice(format!("{entry}\n").as_bytes());
            added = true;
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    if !added {
        out.extend_from_slice(format!("{entry}\n").as_bytes());
    }
    write_replace(file, &out)
}

/// Removes the entries for `rompath`. It works on the recent list too.
pub fn remove(file: &Path, rompath: &Path) -> io::Result<()> {
    let data = read(file)?;
    let mut out = Vec::new();
    for line in lines(&data).filter(|l| !same_rom(l, rompath)) {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    write_replace(file, &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(label: &str) -> Rom {
        Rom {
            label: label.into(),
            launch: "/mnt/SDCARD/Emu/GB/launch.sh".into(),
            rompath: format!("/mnt/SDCARD/Emu/GB/../../Roms/GB/{label}.gb").into(),
            imgpath: format!("/mnt/SDCARD/Emu/GB/../../Roms/GB/Imgs/{label}.png").into(),
            script: None,
        }
    }

    #[test]
    fn reads_search_entries_and_skips_shortcuts() {
        let dir = std::env::temp_dir().join(format!("kiln-test-recent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("recentlist.json");
        fs::write(
            &file,
            "{\"label\":\"Pac\",\"rompath\":\"/E/GBA/launch.sh:/R/GBA/Pac.gba\",\"imgpath\":\"\",\
             \"launch\":\"/E/SEARCH/../../App/Search/launch.sh\",\"type\":5}\n\
             {\"label\":\"Sega MS\",\"rompath\":\"/E/MS\",\"imgpath\":\"\",\"launch\":\"setstate\",\"type\":5}\n",
        )
        .expect("write");
        let roms = load(&file);
        assert_eq!(roms.len(), 1);
        assert_eq!(roms[0].launch, Path::new("/E/GBA/launch.sh"));
        assert_eq!(roms[0].rompath, Path::new("/R/GBA/Pac.gba"));
        assert_eq!(roms[0].script, None);
        remove(&file, Path::new("/R/GBA/Pac.gba")).expect("remove");
        assert!(
            fs::read_to_string(&file)
                .expect("read")
                .starts_with("{\"label\":\"Sega MS\"")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_and_writes_core_scripts() {
        let dir = std::env::temp_dir().join(format!("kiln-test-core-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("favourite.json");
        let line = "{\"label\":\"Demon Front\",\"launch\":\"/S/Emu/ARCADE/launch.sh\",\"type\":5,\
                    \"imgpath\":\"\",\"rompath\":\"/S/App/Kiln/cores/fbneo_libretro.sh:/R/IGS/dmnfrnt.zip\"}";
        fs::write(&file, format!("{line}\n")).expect("write");
        let roms = load(&file);
        assert_eq!(roms[0].launch, Path::new("/S/Emu/ARCADE/launch.sh"));
        assert_eq!(roms[0].rompath, Path::new("/R/IGS/dmnfrnt.zip"));
        assert_eq!(
            roms[0].script.as_deref(),
            Some(Path::new("/S/App/Kiln/cores/fbneo_libretro.sh"))
        );
        fs::remove_file(&file).expect("remove");
        add(&file, &roms[0]).expect("add");
        assert_eq!(
            fs::read_to_string(&file).expect("read"),
            format!("{line}\n")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_sorts_dedups_and_keeps_other_lines() {
        let dir = std::env::temp_dir().join(format!("kiln-test-fav-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("favourite.json");

        add(&file, &rom("Tetris")).expect("add");
        add(&file, &rom("alleyway")).expect("add");
        let app = b"{\"label\":\"Kiln\",\"rompath\":\"\x80\xff\",\"type\":3}";
        let mut data = fs::read(&file).expect("read");
        data.extend_from_slice(app);
        data.push(b'\n');
        fs::write(&file, data).expect("write");
        add(&file, &rom("Mario")).expect("add");
        add(&file, &rom("Tetris")).expect("add again");

        let labels: Vec<_> = load(&file).into_iter().map(|r| r.label).collect();
        assert_eq!(labels, ["alleyway", "Mario", "Tetris"]);
        assert!(contains(&file, &rom("Mario").rompath));
        let data = fs::read(&file).expect("read");
        assert!(data.split(|&b| b == b'\n').any(|l| l == app));
        let first = data.split(|&b| b == b'\n').next().expect("line");
        assert_eq!(
            std::str::from_utf8(first).expect("utf-8"),
            "{\"label\":\"alleyway\",\"launch\":\"/mnt/SDCARD/Emu/GB/launch.sh\",\"type\":5,\
             \"imgpath\":\"/mnt/SDCARD/Emu/GB/../../Roms/GB/Imgs/alleyway.png\",\
             \"rompath\":\"/mnt/SDCARD/Emu/GB/../../Roms/GB/alleyway.gb\"}"
        );

        remove(&file, &rom("Mario").rompath).expect("remove");
        assert!(!contains(&file, &rom("Mario").rompath));
        assert_eq!(load(&file).len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
