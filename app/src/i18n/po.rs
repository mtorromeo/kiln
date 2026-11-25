//! Parser for gettext `.po` files and for their `Plural-Forms` rule.
//!
//! build.rs includes this file to turn `po/*.po` into the tables of
//! `src/i18n/mod.rs`. The app itself uses it only in tests.

use std::collections::BTreeSet;

/// One translated message.
#[derive(Debug, PartialEq)]
pub struct Message {
    /// The msgid, after msgctxt and [`CONTEXT_SEPARATOR`] when it has one.
    pub id: String,
    pub id_plural: Option<String>,
    /// `msgstr`, or `msgstr[0]`, `msgstr[1]`... for a plural message.
    pub forms: Vec<String>,
}

/// The messages of one `.po` file and its plural rule.
#[derive(Debug)]
pub struct Catalog {
    /// Only messages with every form translated and no `fuzzy` flag.
    pub messages: Vec<Message>,
    pub nplurals: usize,
    pub plural: Expr,
}

#[derive(Default)]
struct Pending {
    context: Option<String>,
    id: Option<String>,
    id_plural: Option<String>,
    forms: Vec<(usize, String)>,
    fuzzy: bool,
}

#[derive(Clone, Copy)]
enum Field {
    Id,
    IdPlural,
    Str(usize),
    Context,
}

/// Separates msgctxt from msgid in [`Message::id`], as in gettext's .mo files.
pub const CONTEXT_SEPARATOR: char = '\u{4}';

/// Parses a `.po` file. Errors name the line.
pub fn parse(text: &str) -> Result<Catalog, String> {
    let mut entries: Vec<Pending> = Vec::new();
    let mut cur = Pending::default();
    let mut field: Option<Field> = None;
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        let err = |m: &str| format!("line {}: {m}", i + 1);
        if line.is_empty() {
            field = None;
            continue;
        }
        if let Some(flags) = line.strip_prefix("#,") {
            if cur.id.is_some() {
                entries.push(std::mem::take(&mut cur));
            }
            cur.fuzzy |= flags.split(',').any(|f| f.trim() == "fuzzy");
            field = None;
            continue;
        }
        if line.starts_with('#') {
            field = None;
            continue;
        }
        if line.starts_with('"') {
            let s = unquote(line).map_err(|e| err(&e))?;
            match field {
                Some(Field::Id) => cur.id.get_or_insert_default().push_str(&s),
                Some(Field::IdPlural) => cur.id_plural.get_or_insert_default().push_str(&s),
                Some(Field::Str(_)) => cur.forms.last_mut().unwrap().1.push_str(&s),
                Some(Field::Context) => cur.context.get_or_insert_default().push_str(&s),
                None => return Err(err("string without a keyword")),
            }
            continue;
        }
        let (keyword, rest) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| err("no value"))?;
        let s = unquote(rest.trim()).map_err(|e| err(&e))?;
        let f = match keyword {
            "msgctxt" => {
                if cur.id.is_some() {
                    entries.push(std::mem::take(&mut cur));
                }
                cur.context = Some(s);
                Field::Context
            }
            "msgid" => {
                if cur.id.is_some() {
                    entries.push(std::mem::take(&mut cur));
                }
                cur.id = Some(s);
                Field::Id
            }
            "msgid_plural" => {
                cur.id_plural = Some(s);
                Field::IdPlural
            }
            "msgstr" => {
                cur.forms.push((0, s));
                Field::Str(0)
            }
            k => {
                let n = k
                    .strip_prefix("msgstr[")
                    .and_then(|k| k.strip_suffix(']'))
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| err(&format!("unknown keyword {k}")))?;
                cur.forms.push((n, s));
                Field::Str(n)
            }
        };
        if matches!(f, Field::Id | Field::IdPlural) && cur.id.is_none() {
            return Err(err("msgid_plural before msgid"));
        }
        field = Some(f);
    }
    if cur.id.is_some() {
        entries.push(cur);
    }

    let mut nplurals = 2;
    let mut plural = parse_plural("n != 1")?;
    let mut messages = Vec::new();
    let mut seen = BTreeSet::new();
    for e in entries {
        let mut id = e.id.unwrap_or_default();
        let mut forms = e.forms;
        forms.sort_by_key(|f| f.0);
        if forms.iter().enumerate().any(|(i, f)| f.0 != i) {
            return Err(format!("{id:?}: msgstr indexes are not 0, 1, 2..."));
        }
        let forms: Vec<String> = forms.into_iter().map(|f| f.1).collect();
        if id.is_empty() {
            if let Some(rule) = forms.first().and_then(|h| header(h, "Plural-Forms")) {
                (nplurals, plural) = parse_plural_forms(&rule)?;
            }
            continue;
        }
        if let Some(ctx) = e.context {
            id = format!("{ctx}{CONTEXT_SEPARATOR}{id}");
        }
        if !seen.insert(id.clone()) {
            return Err(format!("{id:?} appears twice"));
        }
        if e.fuzzy || forms.is_empty() || forms.iter().any(String::is_empty) {
            continue;
        }
        messages.push(Message {
            id,
            id_plural: e.id_plural,
            forms,
        });
    }
    for m in &messages {
        let want = if m.id_plural.is_some() { nplurals } else { 1 };
        if m.forms.len() != want {
            return Err(format!(
                "{:?}: {} forms, expected {want}",
                m.id,
                m.forms.len()
            ));
        }
    }
    messages.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Catalog {
        messages,
        nplurals,
        plural,
    })
}

fn unquote(s: &str) -> Result<String, String> {
    let inner = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or("expected a quoted string")?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            other => return Err(format!("unknown escape \\{}", other.unwrap_or(' '))),
        }
    }
    Ok(out)
}

/// The value of `name` in the header entry.
fn header(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

/// Parses `nplurals=3; plural=(n==1 ? 0 : 1);`.
fn parse_plural_forms(rule: &str) -> Result<(usize, Expr), String> {
    let mut nplurals = None;
    let mut plural = None;
    for part in rule.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k.trim() {
            "nplurals" => {
                nplurals = Some(
                    v.trim()
                        .parse()
                        .map_err(|_| format!("bad nplurals in {rule:?}"))?,
                );
            }
            "plural" => plural = Some(parse_plural(v)?),
            _ => {}
        }
    }
    match (nplurals, plural) {
        (Some(n), Some(p)) if n > 0 => Ok((n, p)),
        _ => Err(format!("bad Plural-Forms {rule:?}")),
    }
}

/// A `Plural-Forms` expression: C syntax over `n` and integers.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    N,
    Num(u64),
    Not(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl Op {
    const LEVELS: [&[(&str, Op)]; 6] = [
        &[("||", Op::Or)],
        &[("&&", Op::And)],
        &[("==", Op::Eq), ("!=", Op::Ne)],
        &[("<=", Op::Le), (">=", Op::Ge), ("<", Op::Lt), (">", Op::Gt)],
        &[("+", Op::Add), ("-", Op::Sub)],
        &[("*", Op::Mul), ("/", Op::Div), ("%", Op::Rem)],
    ];

    fn apply(self, a: u64, b: u64) -> u64 {
        match self {
            Op::Or => u64::from(a != 0 || b != 0),
            Op::And => u64::from(a != 0 && b != 0),
            Op::Eq => u64::from(a == b),
            Op::Ne => u64::from(a != b),
            Op::Lt => u64::from(a < b),
            Op::Le => u64::from(a <= b),
            Op::Gt => u64::from(a > b),
            Op::Ge => u64::from(a >= b),
            Op::Add => a.wrapping_add(b),
            Op::Sub => a.wrapping_sub(b),
            Op::Mul => a.wrapping_mul(b),
            Op::Div => a.checked_div(b).unwrap_or(0),
            Op::Rem => a.checked_rem(b).unwrap_or(0),
        }
    }
}

impl Expr {
    pub fn eval(&self, n: u64) -> u64 {
        match self {
            Expr::N => n,
            Expr::Num(v) => *v,
            Expr::Not(e) => u64::from(e.eval(n) == 0),
            Expr::Bin(op, a, b) => op.apply(a.eval(n), b.eval(n)),
            Expr::Cond(c, a, b) => {
                if c.eval(n) != 0 {
                    a.eval(n)
                } else {
                    b.eval(n)
                }
            }
        }
    }

    /// The same expression as Rust code over `n: u64`, for build.rs.
    pub fn rust(&self) -> String {
        match self {
            Expr::N => "n".into(),
            Expr::Num(v) => format!("{v}u64"),
            Expr::Not(e) => format!("u64::from({} == 0)", e.rust()),
            Expr::Bin(op, a, b) => {
                let (a, b) = (a.rust(), b.rust());
                match op {
                    Op::Or => format!("u64::from({a} != 0 || {b} != 0)"),
                    Op::And => format!("u64::from({a} != 0 && {b} != 0)"),
                    Op::Eq => format!("u64::from({a} == {b})"),
                    Op::Ne => format!("u64::from({a} != {b})"),
                    Op::Lt => format!("u64::from({a} < {b})"),
                    Op::Le => format!("u64::from({a} <= {b})"),
                    Op::Gt => format!("u64::from({a} > {b})"),
                    Op::Ge => format!("u64::from({a} >= {b})"),
                    Op::Add => format!("{a}.wrapping_add({b})"),
                    Op::Sub => format!("{a}.wrapping_sub({b})"),
                    Op::Mul => format!("{a}.wrapping_mul({b})"),
                    Op::Div => format!("{a}.checked_div({b}).unwrap_or(0)"),
                    Op::Rem => format!("{a}.checked_rem({b}).unwrap_or(0)"),
                }
            }
            Expr::Cond(c, a, b) => {
                format!(
                    "(if {} != 0 {{ {} }} else {{ {} }})",
                    c.rust(),
                    a.rust(),
                    b.rust()
                )
            }
        }
    }
}

/// Parses the expression after `plural=`.
pub fn parse_plural(src: &str) -> Result<Expr, String> {
    let mut p = Parser {
        s: src.as_bytes(),
        i: 0,
    };
    let e = p.cond()?;
    p.skip_ws();
    if p.i != p.s.len() {
        return Err(format!("unexpected text at {} in plural rule {src:?}", p.i));
    }
    Ok(e)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, tok: &str) -> bool {
        self.skip_ws();
        if !self.s[self.i..].starts_with(tok.as_bytes()) {
            return false;
        }
        // "<" must not take the first half of "<=", nor "!" of "!=".
        let next = self.s.get(self.i + tok.len());
        if matches!(tok, "<" | ">" | "!" | "=") && next == Some(&b'=') {
            return false;
        }
        self.i += tok.len();
        true
    }

    fn cond(&mut self) -> Result<Expr, String> {
        let c = self.binary(0)?;
        if !self.eat("?") {
            return Ok(c);
        }
        let a = self.cond()?;
        if !self.eat(":") {
            return Err("expected ':' in plural rule".into());
        }
        let b = self.cond()?;
        Ok(Expr::Cond(Box::new(c), Box::new(a), Box::new(b)))
    }

    fn binary(&mut self, level: usize) -> Result<Expr, String> {
        if level == Op::LEVELS.len() {
            return self.unary();
        }
        let mut left = self.binary(level + 1)?;
        'outer: loop {
            for &(tok, op) in Op::LEVELS[level] {
                if self.eat(tok) {
                    let right = self.binary(level + 1)?;
                    left = Expr::Bin(op, Box::new(left), Box::new(right));
                    continue 'outer;
                }
            }
            return Ok(left);
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat("!") {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.eat("(") {
            let e = self.cond()?;
            if !self.eat(")") {
                return Err("expected ')' in plural rule".into());
            }
            return Ok(e);
        }
        if self.eat("n") {
            return Ok(Expr::N);
        }
        self.skip_ws();
        let start = self.i;
        while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()
            .and_then(|d| d.parse().ok())
            .map(Expr::Num)
            .ok_or_else(|| format!("unexpected text at {start} in plural rule"))
    }
}

/// The `{name}` placeholders of a message. `{{` and `}}` are literal braces.
pub fn placeholders(s: &str) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    let mut rest = s;
    while let Some(i) = rest.find(['{', '}']) {
        let after = &rest[i + 1..];
        if after.starts_with(&rest[i..=i]) {
            rest = &after[1..];
            continue;
        }
        if rest.as_bytes()[i] == b'{'
            && let Some(end) = after.find('}')
        {
            out.insert(&after[..end]);
            rest = &after[end + 1..];
        } else {
            rest = after;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PO: &str = r#"
# Italian translation of Kiln.
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"
"Plural-Forms: nplurals=2; plural=(n != 1);\n"

#: src/app.rs:10
msgid "Games"
msgstr "Giochi"

msgid ""
"Volume and display go back "
"to their defaults."
msgstr "Volume e schermo tornano\n"
"ai valori \"predefiniti\"."

#, fuzzy
msgid "Recent"
msgstr "Recenti"

msgid "Search"
msgstr ""

msgctxt "network security"
msgid "Open"
msgstr "Aperta"

msgid "Open"
msgstr "Apri"

msgid "{n} file"
msgid_plural "{n} files"
msgstr[0] "{n} file"
msgstr[1] "{n} file"
"#;

    #[test]
    fn parses_messages() {
        let c = parse(PO).unwrap();
        assert_eq!(c.nplurals, 2);
        let ids: Vec<_> = c.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Games",
                "Open",
                "Volume and display go back to their defaults.",
                "network security\u{4}Open",
                "{n} file"
            ]
        );
        assert_eq!(
            c.messages[2].forms,
            ["Volume e schermo tornano\nai valori \"predefiniti\"."]
        );
        assert_eq!(c.messages[3].forms, ["Aperta"]);
        assert_eq!(c.messages[4].id_plural.as_deref(), Some("{n} files"));
        assert_eq!(c.messages[4].forms.len(), 2);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(parse("msgid \"a\"\nmsgstr \"b\"\nmsgid \"a\"\nmsgstr \"c\"").is_err());
        assert!(parse("msgid \"a\"\nmsgid_plural \"b\"\nmsgstr[0] \"c\"").is_err());
        assert!(parse("msgid \"a\\q\"\nmsgstr \"b\"").is_err());
    }

    fn forms(rule: &str, ns: &[u64]) -> Vec<u64> {
        let (_, e) = parse_plural_forms(rule).unwrap();
        ns.iter().map(|&n| e.eval(n)).collect()
    }

    #[test]
    fn evaluates_plural_rules() {
        let ns = [0, 1, 2, 5, 11, 21, 22, 25, 101, 112];
        assert_eq!(
            forms("nplurals=2; plural=(n != 1);", &ns),
            [1, 0, 1, 1, 1, 1, 1, 1, 1, 1]
        );
        assert_eq!(
            forms("nplurals=2; plural=(n > 1);", &ns),
            [0, 0, 1, 1, 1, 1, 1, 1, 1, 1]
        );
        assert_eq!(forms("nplurals=1; plural=0;", &ns[..2]), [0, 0]);
        let pl = "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);";
        assert_eq!(forms(pl, &ns), [2, 0, 1, 2, 2, 2, 1, 2, 2, 2]);
        assert_eq!(forms("nplurals=2; plural=!(n == 1);", &[1, 3]), [0, 1]);
    }

    #[test]
    fn rejects_bad_plural_rules() {
        assert!(parse_plural("n ==").is_err());
        assert!(parse_plural("(n != 1").is_err());
        assert!(parse_plural("n ? 1").is_err());
        assert!(parse_plural("m != 1").is_err());
    }

    #[test]
    fn finds_placeholders() {
        let p: Vec<_> = placeholders("Delete {label}? {{x}} {n} of {n}")
            .into_iter()
            .collect();
        assert_eq!(p, ["label", "n"]);
    }
}
