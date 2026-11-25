//! Full names of arcade sets, as the game list shows them: from the
//! firmware's list of names (MainUI's `arcade-rom-names.txt`, the
//! RG35XXSP's `arcade-plus.csv`), then from Kiln's FBNeo list.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead};
use std::path::Path;

use crate::finder::index::set_title;
use crate::finder::model::systems::SetList;

/// Full names of the `wanted` shortnames, from the system's arcade list
/// and then from Kiln's FBNeo list. The stock Miyoo firmware has no list
/// file, so there every name comes from Kiln's. A BIOS of Kiln's list is
/// named `[BIOS] …`, as in MainUI's file, so that `hidebios` hides it.
pub fn titles(path: &Path, wanted: &HashSet<&str>) -> HashMap<String, String> {
    let mut titles = file_titles(path, wanted);
    for &short in wanted {
        if titles.contains_key(short) {
            continue;
        }
        if let Some(t) = set_title(SetList::Arcade, short) {
            let title = if t.bios {
                format!("[BIOS] {}", t.title)
            } else {
                t.title.to_owned()
            };
            titles.insert(short.to_owned(), title);
        }
    }
    titles
}

/// Full names of the `wanted` shortnames, from the system's arcade list.
/// Only the wanted lines are kept, because the file has some 30,000. Two
/// formats are read (see [`line_names`]).
fn file_titles(path: &Path, wanted: &HashSet<&str>) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    let Ok(file) = fs::File::open(path) else {
        return titles;
    };
    let mut reader = io::BufReader::new(file);
    let mut line = Vec::new();
    while titles.len() < wanted.len() {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&line);
        let Some((short, name)) = line_names(&line) else {
            continue;
        };
        if wanted.contains(short) && !name.is_empty() {
            titles.insert(short.to_owned(), name.to_owned());
        }
    }
    titles
}

/// The shortname and full name of one line of an arcade list:
/// - MainUI's `arcade-rom-names.txt`: `shortname<TAB>"Full name"`;
/// - the RG35XXSP's `arcade-plus.csv`: `shortname,"Chinese name","Full
///   name",`, with the Chinese name written as `\u{4e2d}` escapes.
fn line_names(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some((short, name)) = line.split_once('\t') {
        let name = name.trim();
        let name = name
            .strip_prefix('"')
            .and_then(|n| n.strip_suffix('"'))
            .unwrap_or(name);
        return Some((short.trim(), name));
    }
    let (short, rest) = line.split_once(',')?;
    // The quoted fields hold no quotes: the third quote opens the full name.
    let mut quoted = rest.split('"').skip(1).step_by(2);
    quoted.next()?;
    Some((short.trim(), quoted.next()?.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_namess() {
        assert_eq!(
            line_names("jojo\t\"JoJo's Venture\"\r\n"),
            Some(("jojo", "JoJo's Venture"))
        );
        assert_eq!(
            line_names("1943,\"1943\\u{4e2d}\\u{9014}\",\"1943: The Battle of Midway (Euro)\",\n"),
            Some(("1943", "1943: The Battle of Midway (Euro)"))
        );
        assert_eq!(line_names("broken,\"only one\"\n"), None);
        assert_eq!(line_names("\n"), None);
    }

    #[test]
    fn the_firmware_list_comes_before_fbneo() {
        let dir = std::env::temp_dir().join(format!("kiln-arcade-names-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("arcade-rom-names.txt");
        fs::write(
            &file,
            "avspp\t\"Alien vs Predator (Plus)\"\ncaptcomm\t\"Captain Commando\"\n",
        )
        .expect("names");
        let titles = titles(
            &file,
            &HashSet::from(["avspp", "captcomm", "1941", "nothing"]),
        );
        assert_eq!(titles["avspp"], "Alien vs Predator (Plus)");
        assert_eq!(
            titles["captcomm"], "Captain Commando",
            "the firmware's name wins"
        );
        assert_eq!(
            titles["1941"], "1941: Counter Attack (World 900227)",
            "FBNeo's list"
        );
        assert!(!titles.contains_key("nothing"));
        assert_eq!(
            super::titles(&dir.join("missing"), &HashSet::from(["neogeo"]))["neogeo"],
            "[BIOS] Neo Geo",
            "no file: every name from FBNeo's list"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
