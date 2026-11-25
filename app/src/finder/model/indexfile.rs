//! Index files: a source with `as = "index"` points to a TSV file whose rows
//! are its catalogue.
//!
//! The file is UTF-8. Its first line is [`HEADER`]. Each other line is one
//! file, with the columns of [`Row`] in order: `name`, `size`, `url`,
//! `crc32` and `label`. Empty trailing columns may be left out. A relative
//! `url` is resolved against the index's URL, and an empty one is the
//! index's folder followed by `name`. The source's `include` and `exclude`
//! apply to the rows.
//!
//! The index is read line by line ([`read`]), and reading stops after the
//! number of rows the caller allows, so a large index does not have to fit
//! in RAM.

use std::io::BufRead;

use anyhow::{Context, Result, bail, ensure};
use url::Url;

/// The first line of an index file.
pub const HEADER: &str = "#kiln-index 1";

/// One file of an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The file's name, also the name it is installed under. It may hold
    /// `/` for a file in a subfolder.
    pub name: String,
    /// The size in bytes.
    pub size: u64,
    /// The file's URL, resolved against the index's URL.
    pub url: String,
    /// The CRC-32 the download is checked against.
    pub crc32: Option<u32>,
    /// Overrides the source's `label` for this row.
    pub label: Option<String>,
}

/// The rows of the index `text`, read from `index_url`.
#[cfg(test)]
pub fn parse(text: &str, index_url: &str) -> Result<Vec<Row>> {
    read(text.as_bytes(), index_url, usize::MAX, |_| true)
}

/// Reads the rows of the index in `input`, read from `index_url`, that
/// `keep` accepts, and stops after `limit` of them. `keep` sees every row,
/// so a caller can also write each row elsewhere and keep none.
pub fn read(
    mut input: impl BufRead,
    index_url: &str,
    limit: usize,
    mut keep: impl FnMut(&Row) -> bool,
) -> Result<Vec<Row>> {
    let base = Url::parse(index_url).with_context(|| format!("reading the URL {index_url:?}"))?;
    let mut line = String::new();
    let mut rows = Vec::new();
    let mut number = 0usize;
    loop {
        line.clear();
        if input.read_line(&mut line).context("reading the index")? == 0 {
            break;
        }
        number += 1;
        let text = line.trim_end_matches(['\n', '\r']);
        if number == 1 {
            let text = text.trim_start_matches('\u{feff}');
            ensure!(
                text == HEADER,
                "the index does not start with {HEADER:?} but with {text:?}"
            );
            continue;
        }
        if text.trim().is_empty() {
            continue;
        }
        let row = parse_row(text, &base).with_context(|| format!("line {number} of the index"))?;
        if !keep(&row) {
            continue;
        }
        rows.push(row);
        if rows.len() >= limit {
            break;
        }
    }
    ensure!(number > 0, "the index is empty");
    Ok(rows)
}

/// One line of the index after the header.
fn parse_row(line: &str, base: &Url) -> Result<Row> {
    let mut cols = line.split('\t');
    let name = cols.next().unwrap_or("");
    check_name(name)?;
    let size = cols.next().unwrap_or("");
    let size = size
        .trim()
        .parse()
        .with_context(|| format!("the size {size:?} is not a number"))?;
    let url = match cols.next().map(str::trim).unwrap_or("") {
        "" => file_url(base, name)?,
        rel => base
            .join(rel)
            .with_context(|| format!("resolving the URL {rel:?}"))?
            .to_string(),
    };
    let crc32 = match cols.next().map(str::trim).unwrap_or("") {
        "" => None,
        hex => {
            ensure!(
                hex.len() == 8,
                "the CRC-32 {hex:?} does not have eight hex digits"
            );
            Some(
                u32::from_str_radix(hex, 16)
                    .with_context(|| format!("the CRC-32 {hex:?} is not hex"))?,
            )
        }
    };
    let label = cols
        .next()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned);
    Ok(Row {
        name: name.to_owned(),
        size,
        url,
        crc32,
        label,
    })
}

/// Refuses a name that would install outside the folder.
fn check_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("the row has no name");
    }
    ensure!(
        !name.starts_with('/') && !name.ends_with('/'),
        "the name {name:?} must be a relative file path"
    );
    ensure!(
        !name
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".."),
        "the name {name:?} has an empty, . or .. part"
    );
    Ok(())
}

/// The index's folder followed by `name`, each part percent-encoded.
fn file_url(base: &Url, name: &str) -> Result<String> {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    url.path_segments_mut()
        .ok()
        .context("the index URL has no path")?
        .pop()
        .extend(name.split('/'));
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.org/roms/gb/index.tsv";

    #[test]
    fn reads_every_column_and_resolves_urls() {
        let text = "#kiln-index 1\r\n\
            Tetris (World).zip\t32768\r\n\
            Sub/Zelda #1 [!].zip\t10\t\tDEADBEEF\tHomebrew\n\
            \n\
            Other.zip\t5\t../mirror/Other.zip\t0000abcd\n\
            Far.zip\t7\thttps://cdn.example.net/x/Far.zip\t\t\n";
        let rows = parse(text, URL).expect("parses");
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0],
            Row {
                name: "Tetris (World).zip".into(),
                size: 32768,
                url: "https://example.org/roms/gb/Tetris%20(World).zip".into(),
                crc32: None,
                label: None,
            }
        );
        assert_eq!(
            rows[1].url,
            "https://example.org/roms/gb/Sub/Zelda%20%231%20[!].zip"
        );
        assert_eq!(rows[1].crc32, Some(0xDEAD_BEEF));
        assert_eq!(rows[1].label.as_deref(), Some("Homebrew"));
        assert_eq!(rows[2].url, "https://example.org/roms/mirror/Other.zip");
        assert_eq!(rows[2].crc32, Some(0xABCD));
        assert_eq!(rows[3].url, "https://cdn.example.net/x/Far.zip");
        assert_eq!(rows[3].label, None);
    }

    #[test]
    fn resolves_against_other_schemes() {
        let rows = parse(
            "#kiln-index 1\na b.zip\t1\n",
            "webdavs://nas.local/share/index.tsv",
        )
        .unwrap();
        assert_eq!(rows[0].url, "webdavs://nas.local/share/a%20b.zip");
    }

    #[test]
    fn keeps_the_wanted_rows_up_to_the_limit() {
        let mut text = String::from("#kiln-index 1\n");
        for i in 0..100 {
            text.push_str(&format!(
                "{i}.{}\t1\n",
                if i % 2 == 0 { "zip" } else { "txt" }
            ));
        }
        let rows = read(text.as_bytes(), URL, 3, |r| r.name.ends_with(".zip")).unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["0.zip", "2.zip", "4.zip"]);
    }

    #[test]
    fn refuses_bad_files() {
        for (text, why) in [
            ("", "empty"),
            ("#kiln-index 2\na\t1\n", "header"),
            ("a\t1\n", "header"),
            ("#kiln-index 1\na\n", "size"),
            ("#kiln-index 1\na\tbig\n", "size"),
            ("#kiln-index 1\n\t1\n", "name"),
            ("#kiln-index 1\n../a.zip\t1\n", "name"),
            ("#kiln-index 1\n/a.zip\t1\n", "name"),
            ("#kiln-index 1\na.zip\t1\t\tABC\n", "crc"),
            ("#kiln-index 1\na.zip\t1\t\tXXXXXXXX\n", "crc"),
        ] {
            assert!(parse(text, URL).is_err(), "{why}: {text:?}");
        }
        assert!(parse("#kiln-index 1\n", URL).unwrap().is_empty());
        assert!(parse("\u{feff}#kiln-index 1\na\t1\n", URL).is_ok());
    }
}
