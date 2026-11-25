//! ScreenScraper's game facts (`api2/jeuInfos.php`): description, genre,
//! release date, developer, publisher, players and rating.
//!
//! The API needs a developer account for the app. Its id and password come
//! from the build environment (`KILN_SS_DEVID`, `KILN_SS_DEVPASSWORD`) and
//! are never in the repository; a build without them makes no request. The
//! user's own account (Settings, else Onion's Scraper) raises the daily quota.
//! ScreenScraper's terms let free apps use the API.

use std::fs;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;
use serde_json::Value;

use crate::meta::Info;
use crate::meta::crc::RomHash;

const URL: &str = "https://api.screenscraper.fr/api2/jeuInfos.php";
const SOFTNAME: &str = concat!("kiln-", env!("CARGO_PKG_VERSION"));

/// Kiln's developer account, set at build time.
pub fn dev_credentials() -> Option<(&'static str, &'static str)> {
    Some((
        option_env!("KILN_SS_DEVID")?,
        option_env!("KILN_SS_DEVPASSWORD")?,
    ))
    .filter(|(id, pw)| !id.is_empty() && !pw.is_empty())
}

/// The user's ScreenScraper account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub user: String,
    pub password: String,
}

/// The account in Onion's Scraper app, the fallback for an empty account in
/// the settings.
#[derive(Deserialize)]
struct OnionScraper {
    #[serde(default)]
    screenscraper_username: String,
    #[serde(default)]
    screenscraper_password: String,
}

/// The ScreenScraper account for game facts: `user` and `password` from the
/// settings, else the one in Onion's Scraper app (`onion_scraper`).
pub fn account(user: &str, password: &str, onion_scraper: &Path) -> Account {
    if !user.is_empty() {
        return Account {
            user: user.to_owned(),
            password: password.to_owned(),
        };
    }
    fs::read(onion_scraper)
        .ok()
        .and_then(|d| serde_json::from_slice::<OnionScraper>(&d).ok())
        .map(|o| Account {
            user: o.screenscraper_username,
            password: o.screenscraper_password,
        })
        .unwrap_or_default()
}

/// Why a lookup failed.
#[derive(Debug)]
pub enum Error {
    /// A quota of the account is used up (HTTP 429, 430, 431): further
    /// lookups would fail too.
    Quota(String),
    Other(anyhow::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Quota(s) => write!(f, "{s}"),
            Error::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Other(e)
    }
}

/// What to look up.
#[derive(Debug, Clone)]
pub struct Query<'a> {
    pub system: u32,
    /// The game's file name, extension included.
    pub file: &'a str,
    pub rom: Option<RomHash>,
    /// ScreenScraper's language code for the description.
    pub lang: &'a str,
}

/// Looks the game up: its facts and the language of their description.
/// `Ok(None)` when ScreenScraper does not know the game.
pub async fn lookup(
    http: &reqwest::Client,
    account: &Account,
    q: &Query<'_>,
) -> Result<Option<(Info, &'static str)>, Error> {
    let Some((devid, devpassword)) = dev_credentials() else {
        return Err(Error::Other(anyhow::anyhow!(
            "this build has no ScreenScraper account"
        )));
    };
    let mut params: Vec<(&str, String)> = vec![
        ("devid", devid.into()),
        ("devpassword", devpassword.into()),
        ("softname", SOFTNAME.into()),
        ("output", "json".into()),
        ("systemeid", q.system.to_string()),
        ("romtype", "rom".into()),
        ("romnom", q.file.into()),
    ];
    if !account.user.is_empty() {
        params.push(("ssid", account.user.clone()));
        params.push(("sspassword", account.password.clone()));
    }
    if let Some(rom) = q.rom {
        params.push(("crc", format!("{:08X}", rom.crc)));
        params.push(("romtaille", rom.size.to_string()));
    }
    let url = reqwest::Url::parse_with_params(URL, &params).context("ScreenScraper URL")?;
    let resp = http
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .context("connecting to ScreenScraper")?;
    let status = resp.status().as_u16();
    let body = resp
        .text()
        .await
        .context("reading ScreenScraper's answer")?;
    match status {
        200 => {}
        404 => return Ok(None),
        429..=431 => return Err(Error::Quota(first_line(&body))),
        _ => {
            return Err(
                anyhow::anyhow!("ScreenScraper: HTTP {status}: {}", first_line(&body)).into(),
            );
        }
    }
    let v: Value = serde_json::from_str(&body)
        .with_context(|| format!("ScreenScraper: {}", first_line(&body)))?;
    Ok(parse(&v, q.lang).map(|info| (info, description_lang(&v, q.lang))))
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(120).collect()
}

/// The language codes ScreenScraper uses for a MainUI language.
pub fn lang_for(code: &str) -> &'static str {
    match code {
        "fr" | "oc" => "fr",
        "de" => "de",
        "es" | "ca" | "gl" => "es",
        "it" => "it",
        "pt" | "pt-BR" => "pt",
        "ja" | "ja-ryu" => "ja",
        "ch" | "cht" => "zh",
        "ko" => "ko",
        "ru" | "uk" | "by" => "ru",
        "nl" => "nl",
        "pl" => "pl",
        "sv" => "sv",
        "fi" => "fi",
        "cs" => "cz",
        "hu" => "hu",
        "tr" => "tr",
        _ => "en",
    }
}

fn text(v: &Value) -> Option<&str> {
    v.get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The `text` of the entry of `list` whose `key` is the first of `wanted`
/// found, else of the first entry.
fn pick<'a>(list: &'a Value, key: &str, wanted: &[&str]) -> Option<&'a str> {
    let items = list.as_array()?;
    wanted
        .iter()
        .find_map(|w| {
            items
                .iter()
                .find(|i| i.get(key).and_then(Value::as_str) == Some(w))
                .and_then(text)
        })
        .or_else(|| items.iter().find_map(text))
}

/// The game in a `jeuInfos.php` answer.
pub fn parse(v: &Value, lang: &str) -> Option<Info> {
    let jeu = v.get("response")?.get("jeu")?;
    let langs = [lang, "en"];
    let genre = jeu.get("genres").and_then(Value::as_array).and_then(|g| {
        let main = g
            .iter()
            .find(|x| x.get("principale").and_then(Value::as_str) == Some("1"))
            .or_else(|| g.first())?;
        pick(main.get("noms")?, "langue", &langs)
    });
    let year = jeu
        .get("dates")
        .and_then(|d| pick(d, "region", &["wor", "us", "eu", "jp", "ss"]))
        .map(|d| d.chars().take(7).collect::<String>())
        .unwrap_or_default();
    let rating = jeu
        .get("note")
        .and_then(text)
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| *n <= 20);
    let field = |k: &str| decode_entities(jeu.get(k).and_then(text).unwrap_or(""));
    let description = decode_entities(
        jeu.get("synopsis")
            .and_then(|s| pick(s, "langue", &langs))
            .unwrap_or(""),
    )
    .replace("\r\n", "\n");
    Some(Info {
        year,
        genre: decode_entities(genre.unwrap_or("")),
        developer: field("developpeur"),
        publisher: field("editeur"),
        players: field("joueurs"),
        description,
        rating,
    })
}

/// Decodes the HTML entities that ScreenScraper leaves in its texts, such as
/// `&quot;` in many descriptions. An unknown or malformed entity is kept as
/// it is.
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // A name longer than 10 bytes is not read as an entity.
        let decoded = rest.as_bytes()[1..]
            .iter()
            .take(11)
            .position(|b| *b == b';')
            .and_then(|end| entity(&rest[1..1 + end]).map(|c| (c, end + 2)));
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The character of an entity name, the text between `&` and `;`.
fn entity(name: &str) -> Option<char> {
    let code = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
        u32::from_str_radix(hex, 16).ok()?
    } else if let Some(dec) = name.strip_prefix('#') {
        dec.parse().ok()?
    } else {
        return match name {
            "quot" => Some('"'),
            "amp" => Some('&'),
            "apos" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some('\u{a0}'),
            _ => None,
        };
    };
    char::from_u32(code).filter(|c| *c != '\0')
}

/// The language of the description [`parse`] picks.
pub fn description_lang(v: &Value, lang: &str) -> &'static str {
    let has = |l: &str| {
        v.pointer("/response/jeu/synopsis")
            .and_then(Value::as_array)
            .is_some_and(|s| {
                s.iter().any(|i| {
                    i.get("langue").and_then(Value::as_str) == Some(l) && text(i).is_some()
                })
            })
    };
    if has(lang) { lang_static(lang) } else { "en" }
}

fn lang_static(lang: &str) -> &'static str {
    [
        "fr", "de", "es", "it", "pt", "ja", "zh", "ko", "ru", "nl", "pl", "sv", "fi", "cz", "hu",
        "tr",
    ]
    .into_iter()
    .find(|l| *l == lang)
    .unwrap_or("en")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_falls_back_to_onion() {
        let d = std::env::temp_dir().join(format!("kiln-ss-account-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("temp dir");
        let onion = d.join("scraper.json");
        fs::write(
            &onion,
            r#"{"screenscraper_username": "ann", "screenscraper_password": "pw"}"#,
        )
        .expect("write");
        let a = account("", "", &onion);
        assert_eq!((a.user.as_str(), a.password.as_str()), ("ann", "pw"));
        assert_eq!(account("bob", "x", &onion).user, "bob");
        let _ = fs::remove_dir_all(&d);
    }

    const ANSWER: &str = r#"{"header":{"success":"true"},"response":{"jeu":{
        "id":"1234","noms":[{"region":"ss","text":"Super Metroid"}],
        "editeur":{"id":"3","text":"Nintendo"},
        "developpeur":{"id":"9","text":"Nintendo R&D1"},
        "joueurs":{"text":"1"},
        "note":{"text":"18"},
        "synopsis":[{"langue":"en","text":"Samus lands on Zebes.\r\nAgain."},
                    {"langue":"it","text":"Samus atterra su Zebes."}],
        "dates":[{"region":"jp","text":"1994-03-19"},{"region":"us","text":"1994-04-18"}],
        "genres":[{"id":"7","principale":"0","noms":[{"langue":"en","text":"Action"}]},
                  {"id":"13","principale":"1","noms":[{"langue":"en","text":"Platform"},
                                                      {"langue":"fr","text":"Plateforme"}]}]
    }}}"#;

    #[test]
    fn parses_a_game() {
        let v: Value = serde_json::from_str(ANSWER).unwrap();
        let it = parse(&v, "it").unwrap();
        assert_eq!(it.description, "Samus atterra su Zebes.");
        assert_eq!(it.genre, "Platform");
        assert_eq!(it.year, "1994-04");
        assert_eq!(it.developer, "Nintendo R&D1");
        assert_eq!(it.publisher, "Nintendo");
        assert_eq!(it.players, "1");
        assert_eq!(it.rating, Some(18));
        assert_eq!(description_lang(&v, "it"), "it");

        let fr = parse(&v, "fr").unwrap();
        assert_eq!(fr.description, "Samus lands on Zebes.\nAgain.");
        assert_eq!(fr.genre, "Plateforme");
        assert_eq!(description_lang(&v, "fr"), "en");
    }

    #[test]
    fn decodes_entities() {
        assert_eq!(
            decode_entities("the &quot;dream match&quot; &amp; R&amp;D"),
            "the \"dream match\" & R&D"
        );
        assert_eq!(decode_entities("it&#39;s &#x41;&#X42;"), "it's AB");
        assert_eq!(decode_entities("&lt;b&gt;&nbsp;"), "<b>\u{a0}");
        // Not entities: kept as they are.
        assert_eq!(
            decode_entities("R&D1 & co; &bogus; &#xZZ; &"),
            "R&D1 & co; &bogus; &#xZZ; &"
        );
        assert_eq!(decode_entities("&#0; &amp"), "&#0; &amp");
        // A multi-byte character after the & is not split.
        assert_eq!(decode_entities("&èèèèèèè;"), "&èèèèèèè;");
        assert_eq!(decode_entities("&quot;èèèèèè"), "\"èèèèèè");
    }

    #[test]
    fn decodes_entities_in_a_game() {
        let v: Value = serde_json::from_str(
            r#"{"response":{"jeu":{"editeur":{"text":"A &amp; B"},
            "synopsis":[{"langue":"en","text":"The &quot;dream match&quot;.\r\nAgain."}]}}}"#,
        )
        .unwrap();
        let info = parse(&v, "en").unwrap();
        assert_eq!(info.description, "The \"dream match\".\nAgain.");
        assert_eq!(info.publisher, "A & B");
    }

    #[test]
    fn maps_languages() {
        assert_eq!(lang_for("pt-BR"), "pt");
        assert_eq!(lang_for("cs"), "cz");
        assert_eq!(lang_for("ar"), "en");
    }
}
