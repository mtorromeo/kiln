//! The glob patterns of a source's `include` and `exclude`.
//!
//! A pattern has `*` (any run of characters), `?` (one character) and
//! `[...]` (one character of a set, with ranges such as `a-z`, negated by a
//! leading `!` or `^`). Matching ignores case. `*` and `?` never match `/`.
//! A pattern without `/` is matched against the file's name, so `*.zip`
//! also finds the zips in subfolders. A pattern with `/` is matched against
//! the whole path relative to the source's `path`.
//!
//! This is a small matcher of its own: `globset` would bring a regex engine
//! into the binary for these few patterns.

use anyhow::{bail, ensure};

/// One compiled pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glob {
    tokens: Vec<Token>,
    /// The pattern has a `/`: it is matched against the whole path.
    path: bool,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A lowercase character.
    Char(char),
    Any,
    Star,
    Set {
        negated: bool,
        /// Lowercase ranges, inclusive.
        ranges: Vec<(char, char)>,
    },
}

impl Glob {
    /// Compiles `pattern`. An empty pattern and an unclosed `[` are errors.
    pub fn new(pattern: &str) -> anyhow::Result<Glob> {
        ensure!(!pattern.is_empty(), "empty glob pattern");
        let mut tokens = Vec::new();
        let mut chars = pattern.chars().peekable();
        while let Some(c) = chars.next() {
            tokens.push(match c {
                '*' => {
                    // Several stars match what one does.
                    while chars.peek() == Some(&'*') {
                        chars.next();
                    }
                    Token::Star
                }
                '?' => Token::Any,
                '[' => {
                    let negated = matches!(chars.peek(), Some('!' | '^'));
                    if negated {
                        chars.next();
                    }
                    let mut ranges = Vec::new();
                    let mut first = true;
                    loop {
                        let Some(c) = chars.next() else {
                            bail!("{pattern:?} has a '[' without its ']'");
                        };
                        // A ']' right after the '[' is part of the set.
                        if c == ']' && !first {
                            break;
                        }
                        first = false;
                        let lo = lower(c);
                        let mut ahead = chars.clone();
                        if ahead.next() == Some('-')
                            && let Some(hi) = ahead.next().filter(|&h| h != ']')
                        {
                            chars.next();
                            chars.next();
                            ranges.push((lo, lower(hi)));
                        } else {
                            ranges.push((lo, lo));
                        }
                    }
                    Token::Set { negated, ranges }
                }
                c => Token::Char(lower(c)),
            });
        }
        Ok(Glob {
            tokens,
            path: pattern.contains('/'),
            text: pattern.to_owned(),
        })
    }

    /// The pattern as written.
    #[cfg(test)]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether `path`, relative to the source's `path`, matches.
    pub fn matches(&self, path: &str) -> bool {
        let subject = if self.path {
            path
        } else {
            path.rsplit('/').next().unwrap_or(path)
        };
        let chars: Vec<char> = subject.chars().map(lower).collect();
        matches_at(&self.tokens, &chars)
    }
}

/// Whether any of `globs` matches `path`.
pub fn any(globs: &[Glob], path: &str) -> bool {
    globs.iter().any(|g| g.matches(path))
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Matches with backtracking to the last star only, which is linear for
/// these patterns.
fn matches_at(tokens: &[Token], s: &[char]) -> bool {
    let (mut t, mut i) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        match tokens.get(t) {
            Some(Token::Star) => {
                star = Some((t, i));
                t += 1;
                continue;
            }
            Some(tok) if one(tok, s[i]) => {
                t += 1;
                i += 1;
                continue;
            }
            _ => {}
        }
        match star {
            // The star takes one more character, unless that is a '/'.
            Some((st, si)) if s[si] != '/' => {
                star = Some((st, si + 1));
                t = st + 1;
                i = si + 1;
            }
            _ => return false,
        }
    }
    tokens[t..].iter().all(|tok| *tok == Token::Star)
}

/// Whether a token other than a star matches the character `c`.
fn one(tok: &Token, c: char) -> bool {
    match tok {
        Token::Char(want) => *want == c,
        Token::Any => c != '/',
        Token::Set { negated, ranges } => {
            c != '/' && ranges.iter().any(|&(lo, hi)| lo <= c && c <= hi) != *negated
        }
        Token::Star => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pattern: &str, path: &str) -> bool {
        Glob::new(pattern).expect("compiles").matches(path)
    }

    #[test]
    fn stars_and_question_marks() {
        assert!(m("*.zip", "Tetris (World).zip"));
        assert!(!m("*.zip", "Tetris (World).7z"));
        assert!(m("*(Beta)*", "Game (USA) (Beta).zip"));
        assert!(!m("*(Beta)*", "Game (USA).zip"));
        assert!(m("Game ?.zip", "Game 2.zip"));
        assert!(!m("Game ?.zip", "Game 12.zip"));
        assert!(m("*", "anything"));
        assert!(m("a**b", "axxb"));
    }

    #[test]
    fn ignores_case() {
        assert!(m("*.ZIP", "game.zip"));
        assert!(m("*(beta)*", "Game (BETA).zip"));
        assert!(m("[a-c]*", "Batman.zip"));
    }

    #[test]
    fn sets_and_ranges() {
        assert!(m("[0-9]*", "1942.zip"));
        assert!(!m("[0-9]*", "Asteroids.zip"));
        assert!(m("[!0-9]*", "Asteroids.zip"));
        assert!(m("[^0-9]*", "Asteroids.zip"));
        assert!(m("[]]x", "]x"));
        assert!(m("[a-]x", "-x"));
        assert!(Glob::new("[abc").is_err());
        assert!(Glob::new("").is_err());
    }

    #[test]
    fn names_and_paths() {
        // Without a '/', the pattern sees the name only.
        assert!(m("*.chd", "mvsc2/gdt-0010.chd"));
        assert!(m("gdt-*", "mvsc2/gdt-0010.chd"));
        // With one, the whole path, and '*' stops at '/'.
        assert!(m("mvsc2/*.chd", "mvsc2/gdt-0010.chd"));
        assert!(!m("*/*.chd", "a/b/c.chd"));
        assert!(m("*/*/*.chd", "a/b/c.chd"));
        assert!(!m("m?sc2?gdt*", "mvsc2/gdt-0010.chd"));
    }

    #[test]
    fn any_of_several() {
        let globs = [Glob::new("*.zip").unwrap(), Glob::new("*.7z").unwrap()];
        assert!(any(&globs, "a.7z"));
        assert!(!any(&globs, "a.rar"));
        assert!(!any(&[], "a.zip"));
    }
}
