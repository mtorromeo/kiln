//! On-screen keyboard driven by the d-pad. It is a 10-unit grid with lower
//! case, upper case and symbol layers. It covers all printable ASCII, which is
//! what a WPA passphrase may contain.

use kiln_slintui::keys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Lower,
    Upper,
    Symbols,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Char(char),
    Space,
    Delete,
    Shift,
    Symbols,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub action: Action,
}

const ROWS_LOWER: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl'", "zxcvbnm-_."];
const ROWS_UPPER: [&str; 4] = ["1234567890", "QWERTYUIOP", "ASDFGHJKL\"", "ZXCVBNM-_."];
const ROWS_SYMBOLS: [&str; 4] = ["1234567890", "!@#$%^&*()", "`~=+[]{}\\|", ";:,<>/?-_."];

pub const COLUMNS: i32 = 10;

pub fn layout(layer: Layer) -> Vec<Key> {
    let rows = match layer {
        Layer::Lower => ROWS_LOWER,
        Layer::Upper => ROWS_UPPER,
        Layer::Symbols => ROWS_SYMBOLS,
    };
    let mut keys = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            keys.push(Key {
                label: c.to_string(),
                x: x as i32,
                y: y as i32,
                w: 1,
                action: Action::Char(c),
            });
        }
    }
    let bottom = [
        (
            if layer == Layer::Upper {
                "abc"
            } else {
                tr!("Shift")
            },
            2,
            Action::Shift,
        ),
        (
            if layer == Layer::Symbols {
                "abc"
            } else {
                "#+="
            },
            2,
            Action::Symbols,
        ),
        (tr!("Space"), 3, Action::Space),
        (tr!("Del"), 1, Action::Delete),
        (tr!("Done"), 2, Action::Done),
    ];
    let mut x = 0;
    for (label, w, action) in bottom {
        keys.push(Key {
            label: label.into(),
            x,
            y: 4,
            w,
            action,
        });
        x += w;
    }
    keys
}

/// What the user typed so far and where the cursor is on the keyboard.
#[derive(Debug, Clone)]
pub struct Osk {
    pub prompt: String,
    pub text: String,
    pub layer: Layer,
    pub keys: Vec<Key>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Editing,
    Done(String),
    Cancelled,
}

impl Osk {
    pub fn new(prompt: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            text: text.into(),
            layer: Layer::Lower,
            keys: layout(Layer::Lower),
            // Start on "q", because typing usually starts with a letter.
            selected: COLUMNS as usize,
        }
    }

    pub fn on_key(&mut self, code: u16) -> Outcome {
        match code {
            keys::LEFT | keys::RIGHT => {
                let y = self.keys[self.selected].y;
                let row: Vec<usize> = (0..self.keys.len())
                    .filter(|&i| self.keys[i].y == y)
                    .collect();
                let pos = row.iter().position(|&i| i == self.selected).unwrap_or(0);
                let n = row.len();
                let next = if code == keys::LEFT {
                    (pos + n - 1) % n
                } else {
                    (pos + 1) % n
                };
                self.selected = row[next];
            }
            keys::UP | keys::DOWN => {
                let cur = &self.keys[self.selected];
                let rows = self.keys.iter().map(|k| k.y).max().unwrap_or(0) + 1;
                let y = if code == keys::UP {
                    (cur.y + rows - 1) % rows
                } else {
                    (cur.y + 1) % rows
                };
                // Twice the centre, to stay in integers.
                let centre = 2 * cur.x + cur.w;
                if let Some(i) = (0..self.keys.len())
                    .filter(|&i| self.keys[i].y == y)
                    .min_by_key(|&i| (2 * self.keys[i].x + self.keys[i].w - centre).abs())
                {
                    self.selected = i;
                }
            }
            keys::A => return self.apply(self.keys[self.selected].action),
            keys::B => self.apply(Action::Delete).ignore(),
            keys::X => self.apply(Action::Space).ignore(),
            keys::Y => self.apply(Action::Shift).ignore(),
            keys::L1 => self.apply(Action::Symbols).ignore(),
            keys::START => return Outcome::Done(self.text.clone()),
            keys::MENU => return Outcome::Cancelled,
            _ => {}
        }
        Outcome::Editing
    }

    fn apply(&mut self, action: Action) -> Outcome {
        match action {
            Action::Char(c) => self.text.push(c),
            Action::Space => self.text.push(' '),
            Action::Delete => {
                self.text.pop();
            }
            Action::Shift => self.set_layer(if self.layer == Layer::Upper {
                Layer::Lower
            } else {
                Layer::Upper
            }),
            Action::Symbols => self.set_layer(if self.layer == Layer::Symbols {
                Layer::Lower
            } else {
                Layer::Symbols
            }),
            Action::Done => return Outcome::Done(self.text.clone()),
        }
        Outcome::Editing
    }

    /// Same grid in every layer, so the cursor keeps its place.
    fn set_layer(&mut self, layer: Layer) {
        self.layer = layer;
        self.keys = layout(layer);
    }
}

impl Outcome {
    fn ignore(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_cover_printable_ascii() {
        let mut chars: Vec<char> = [Layer::Lower, Layer::Upper, Layer::Symbols]
            .into_iter()
            .flat_map(layout)
            .filter_map(|k| match k.action {
                Action::Char(c) => Some(c),
                _ => None,
            })
            .collect();
        chars.push(' ');
        for c in (0x20u8..=0x7e).map(char::from) {
            assert!(chars.contains(&c), "missing {c:?}");
        }
    }

    #[test]
    fn same_grid_in_every_layer() {
        let pos = |l| {
            layout(l)
                .iter()
                .map(|k| (k.x, k.y, k.w))
                .collect::<Vec<_>>()
        };
        assert_eq!(pos(Layer::Lower), pos(Layer::Upper));
        assert_eq!(pos(Layer::Lower), pos(Layer::Symbols));
    }

    #[test]
    fn typing() {
        let mut o = Osk::new("Password", "");
        assert_eq!(o.keys[o.selected].label, "q");
        o.on_key(keys::A);
        o.on_key(keys::Y);
        o.on_key(keys::RIGHT);
        o.on_key(keys::A);
        o.on_key(keys::X);
        assert_eq!(o.text, "qW ");
        o.on_key(keys::B);
        assert_eq!(o.on_key(keys::START), Outcome::Done("qW".into()));
    }

    #[test]
    fn vertical_moves_follow_columns() {
        let mut o = Osk::new("", "");
        // "q" (x 0) down to "a", "z", then the 2-wide Shift key.
        for _ in 0..3 {
            o.on_key(keys::DOWN);
        }
        assert_eq!(o.keys[o.selected].action, Action::Shift);
        // Wraps to the digit row.
        o.on_key(keys::DOWN);
        assert_eq!(o.keys[o.selected].label, "1");
        // Up from "9" (x 8) wraps to the bottom row and lands on Done (x 8..10).
        let mut o = Osk::new("", "");
        o.selected = 8;
        o.on_key(keys::UP);
        assert_eq!(o.keys[o.selected].action, Action::Done);
    }
}
