//! PICO-8 carts from the Lexaloffle BBS.
//!
//! The catalogue is the BBS list of featured releases, the same list Splore
//! shows. `lister.php` returns an HTML page with the carts as a JavaScript
//! array (`pdat`), 30 per page. The featured list ends after about 18 pages;
//! the pages after it are empty.
//!
//! A cart is a `.p8.png` file, whose picture is the cart's label. It is saved
//! as `Roms/PICO/<title>.png`. Onion's PICO-8 emulator has the ROM folder as
//! its `imgpath` and lists `png` files as games, so the cart is both the game
//! and its image. fake-08 tells a PNG cart by its content, not by the name.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, bail};
use tracing::info;

const SITE: &str = "https://www.lexaloffle.com";
/// Featured PICO-8 releases (`cat=7`, `sub=2`), one page per request.
const LISTER: &str =
    "https://www.lexaloffle.com/bbs/lister.php?use_hurl=1&cat=7&sub=2&mode=carts&orderby=featured";
/// The lister stops here even if the pages are not empty yet.
const MAX_PAGES: u32 = 40;
/// Timeout of each request. A cart is under 100 KB.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Bit of `pdat[19]` that marks a post with a cart.
const SHOW_AS_CART: u64 = 2;

/// A cart listed on the BBS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cart {
    /// Cart id: `molemole-1`, or a number for old carts.
    pub lid: String,
    /// File name on the SD card: `Mole Mole.png`.
    pub name: String,
    pub author: String,
}

/// Where the BBS keeps cart `lid`, as in the BBS page's script: numeric ids
/// are in a folder per 10000, named ids in a folder named after their first
/// two characters.
pub fn cart_url(lid: &str) -> String {
    match lid.parse::<u64>() {
        Ok(n) if n > 0 && n.to_string() == lid => {
            format!("{SITE}/bbs/cposts/{}/{lid}.p8.png", n / 10000)
        }
        _ => {
            let dir: String = lid.chars().take(2).collect();
            format!("{SITE}/bbs/cposts/{dir}/{lid}.p8.png")
        }
    }
}

/// Fetches every page of the featured list, in the BBS order. Carts whose
/// file name repeats one before them get the author's name, and are left out
/// if the name still repeats.
pub async fn fetch_list(http: &reqwest::Client) -> anyhow::Result<Vec<Cart>> {
    let mut carts = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=MAX_PAGES {
        let url = format!("{LISTER}&page={page}");
        info!("fetching {url}");
        let text = http
            .get(&url)
            .timeout(TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .context("downloading the BBS list")?
            .text()
            .await
            .context("reading the BBS list")?;
        let page = parse_page(&text);
        if page.is_empty() {
            break;
        }
        for cart in page {
            add_unique(&mut carts, &mut seen, cart);
        }
    }
    if carts.is_empty() {
        bail!("the BBS list has no carts");
    }
    Ok(carts)
}

fn add_unique(carts: &mut Vec<Cart>, seen: &mut HashSet<String>, mut cart: Cart) {
    if seen.contains(&cart.lid) {
        return;
    }
    seen.insert(cart.lid.clone());
    if seen.contains(&cart.name.to_lowercase()) {
        let stem = cart.name.strip_suffix(".png").unwrap_or(&cart.name);
        let author = file_safe(&cart.author);
        cart.name = format!("{stem} ({author}).png");
    }
    if seen.insert(cart.name.to_lowercase()) {
        carts.push(cart);
    }
}

/// Downloads cart `lid` and checks that it is a PNG file.
pub async fn fetch_cart(http: &reqwest::Client, lid: &str) -> anyhow::Result<Vec<u8>> {
    let url = cart_url(lid);
    info!("fetching {url}");
    let data = http
        .get(&url)
        .timeout(TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .context("downloading the cart")?
        .bytes()
        .await
        .context("reading the cart")?;
    if !data.starts_with(b"\x89PNG") {
        bail!("the BBS sent something other than a cart");
    }
    Ok(data.to_vec())
}

/// The carts of one lister page.
pub fn parse_page(html: &str) -> Vec<Cart> {
    let Some(start) = html.find("pdat=[") else {
        return Vec::new();
    };
    let mut p = Js {
        s: &html[start + "pdat=".len()..],
        pos: 0,
    };
    let Some(Value::List(rows)) = p.value() else {
        return Vec::new();
    };
    rows.into_iter().filter_map(cart_of_row).collect()
}

/// A `pdat` row: post id, thread id, post title, thumbnail, two sizes, date,
/// user id, author, ..., flags at 19, ..., cart title at 22.
fn cart_of_row(row: Value) -> Option<Cart> {
    let Value::List(f) = row else {
        return None;
    };
    let text = |i: usize| match f.get(i) {
        Some(Value::Str(s)) => Some(s.as_str()),
        _ => None,
    };
    let flags = match f.get(19) {
        Some(Value::Num(n)) => n.parse::<u64>().ok()?,
        _ => return None,
    };
    if flags & SHOW_AS_CART == 0 {
        return None;
    }
    let lid = lid_of_thumb(text(3)?)?;
    let title = [text(2), text(22)]
        .into_iter()
        .flatten()
        .map(file_safe)
        .find(|t| !t.is_empty() && t.is_ascii())
        .unwrap_or_else(|| file_safe(&lid));
    Some(Cart {
        name: format!("{title}.png"),
        author: text(8).unwrap_or("").to_owned(),
        lid,
    })
}

/// `/bbs/thumbs/pico8_molemole-1.png` and `/bbs/thumbs/pico32957.png` give
/// `molemole-1` and `32957`. The post id is not the cart id.
fn lid_of_thumb(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?.strip_suffix(".png")?;
    let lid = match name.strip_prefix("pico8_") {
        Some(lid) => lid,
        None => name
            .strip_prefix("pico")
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))?,
    };
    let valid = !lid.is_empty()
        && lid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| lid.to_owned())
}

/// `s` as a FAT file name: without the characters FAT refuses, with runs of
/// spaces as one space and without dots or spaces at the end.
fn file_safe(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let c = if c.is_control() || "<>:\"/\\|?*".contains(c) {
            ' '
        } else {
            c
        };
        if c == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        out.push(c);
    }
    out.trim_end_matches(['.', ' ']).to_owned()
}

// ---- A reader for the JavaScript array literal of `pdat`. ----

enum Value {
    Str(String),
    /// A number or a bare word, as written.
    Num(String),
    List(Vec<Value>),
}

struct Js<'a> {
    s: &'a str,
    pos: usize,
}

impl Js<'_> {
    fn skip_space(&mut self) {
        let rest = &self.s[self.pos..];
        self.pos += rest.len() - rest.trim_start().len();
    }

    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    fn value(&mut self) -> Option<Value> {
        self.skip_space();
        match self.peek()? {
            '[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    match self.peek()? {
                        ']' => {
                            self.pos += 1;
                            return Some(Value::List(items));
                        }
                        ',' => self.pos += 1,
                        _ => items.push(self.value()?),
                    }
                }
            }
            q @ ('\'' | '"' | '`') => {
                self.pos += 1;
                let mut out = String::new();
                let mut chars = self.s[self.pos..].char_indices();
                while let Some((i, c)) = chars.next() {
                    match c {
                        '\\' => {
                            if let Some((_, e)) = chars.next() {
                                out.push(match e {
                                    'n' => '\n',
                                    't' => '\t',
                                    e => e,
                                });
                            }
                        }
                        c if c == q => {
                            self.pos += i + 1;
                            return Some(Value::Str(out));
                        }
                        c => out.push(c),
                    }
                }
                None
            }
            _ => {
                let rest = &self.s[self.pos..];
                let end = rest.find([',', ']']).unwrap_or(rest.len());
                self.pos += end;
                Some(Value::Num(rest[..end].trim().to_owned()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<div>...</div><script id=cart_data_script>
		p_sub = 2;
		pdat=[
	['165759', 148484, `Mole Mole`,"/bbs/thumbs/pico8_molemole-1.png",256,170.66666666667,"2025-04-18 00:41:13",13953,"Adam Atomic","2026-11-01 04:30:19",0,"",96,25,0,7,2,'0',[],2,276,7,`Mole Mole`,``],
		['73671', 36992, `東方運命の星 (Touhou Unmei no Hoshi)`,"/bbs/thumbs/pico8_unh-3.png",256,170.66666666667,"2020-03-04 20:23:05",33061,"Chronocide","2026-03-30 03:36:39",0,"",127,20,0,7,2,'0',["touhou","danmaku",],2,272,7,`Touhou ~ Unmei no Hoshi ~ 1.3`,``],
		['32959', 28139, `Cake Factory: \`Deluxe\`?`,"/bbs/thumbs/pico32957.png",256,170.66666666667,"2016-12-03 07:03:32",9547,"oinariman","2026-03-28 13:27:10",0,"",68,14,0,7,2,'0',[],2,273,7,`Cake Factory 1.0`,``],
		['1', 2, `Not a cart`,"/bbs/thumbs/pico8_nocart-0.png",256,170.6,"",1,"x","",0,"",1,1,0,7,2,'0',[],0,1,7,``,``],
		];
		var updat=[
	];"#;

    #[test]
    fn parses_a_lister_page() {
        let carts = parse_page(PAGE);
        assert_eq!(
            carts,
            vec![
                Cart {
                    lid: "molemole-1".into(),
                    name: "Mole Mole.png".into(),
                    author: "Adam Atomic".into(),
                },
                Cart {
                    lid: "unh-3".into(),
                    name: "Touhou ~ Unmei no Hoshi ~ 1.3.png".into(),
                    author: "Chronocide".into(),
                },
                Cart {
                    lid: "32957".into(),
                    name: "Cake Factory `Deluxe`.png".into(),
                    author: "oinariman".into(),
                },
            ]
        );
    }

    #[test]
    fn empty_pages_have_no_carts() {
        assert!(parse_page("pdat=[\n];").is_empty());
        assert!(parse_page("<html></html>").is_empty());
    }

    #[test]
    fn cart_urls_follow_the_bbs_script() {
        assert_eq!(
            cart_url("molemole-1"),
            "https://www.lexaloffle.com/bbs/cposts/mo/molemole-1.p8.png"
        );
        assert_eq!(
            cart_url("32957"),
            "https://www.lexaloffle.com/bbs/cposts/3/32957.p8.png"
        );
        assert_eq!(
            cart_url("123456"),
            "https://www.lexaloffle.com/bbs/cposts/12/123456.p8.png"
        );
        assert_eq!(
            cart_url("0123"),
            "https://www.lexaloffle.com/bbs/cposts/01/0123.p8.png"
        );
    }

    #[test]
    fn repeated_names_get_the_author() {
        let cart = |lid: &str, name: &str, author: &str| Cart {
            lid: lid.into(),
            name: name.into(),
            author: author.into(),
        };
        let (mut carts, mut seen) = (Vec::new(), HashSet::new());
        add_unique(&mut carts, &mut seen, cart("a-0", "Snake.png", "ann"));
        add_unique(&mut carts, &mut seen, cart("a-0", "Snake.png", "ann"));
        add_unique(&mut carts, &mut seen, cart("b-0", "snake.png", "bob"));
        add_unique(&mut carts, &mut seen, cart("c-0", "Snake.png", "bob"));
        let names: Vec<&str> = carts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Snake.png", "snake (bob).png"]);
    }

    /// Reads the real featured list and one cart. Needs the network:
    /// `cargo test --target x86_64-unknown-linux-gnu reads_the_bbs -- --ignored`.
    #[test]
    #[ignore = "network"]
    fn reads_the_bbs() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let http = reqwest::Client::builder()
            .user_agent("kiln-test")
            .build()
            .expect("client");
        let carts = rt.block_on(fetch_list(&http)).expect("list");
        assert!(carts.len() > 400, "{} carts", carts.len());
        assert!(carts.iter().all(|c| c.name.is_ascii()));
        let numeric = carts
            .iter()
            .find(|c| c.lid.bytes().all(|b| b.is_ascii_digit()))
            .expect("an old cart");
        for cart in [&carts[0], numeric] {
            let data = rt.block_on(fetch_cart(&http, &cart.lid)).expect("cart");
            assert!(data.len() > 1000, "{}", cart.lid);
        }
    }

    #[test]
    fn file_names_are_fat_safe() {
        assert_eq!(file_safe("A: B/C?  ..."), "A B C");
        assert_eq!(file_safe("  x\ty "), "x y");
    }
}
