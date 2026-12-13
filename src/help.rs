//! The `?` overlay: every key binding, grouped and described.
//!
//! The list is data, not a paragraph, so the overlay can lay it out for
//! whatever width the terminal offers and wrap the longer descriptions.

use unicode_width::UnicodeWidthChar;

/// Width of the key column, including the gap after it.
pub const KEY_WIDTH: usize = 19;

/// One binding: the keys and what they do.
pub struct Binding {
    /// Keys as shown in the first column, e.g. `j / k`.
    pub keys: &'static str,
    /// One sentence, wrapped to the popup width.
    pub text: &'static str,
}

/// A titled group of bindings.
pub struct Section {
    /// Heading shown above the group.
    pub title: &'static str,
    /// The bindings in it.
    pub bindings: &'static [Binding],
}

/// Everything the overlay shows, in display order.
pub const SECTIONS: &[Section] = &[
    Section {
        title: "MOVE",
        bindings: &[
            Binding {
                keys: "j / k",
                text: "cursor down / up",
            },
            Binding {
                keys: "h",
                text: "go to the parent directory, cursor where you came from",
            },
            Binding {
                keys: "l",
                text: "enter the highlighted directory",
            },
            Binding {
                keys: "g / G",
                text: "jump to the first / last entry",
            },
            Binding {
                keys: "PageDown / PageUp",
                text: "move by a full page",
            },
            Binding {
                keys: "Ctrl-d / Ctrl-u",
                text: "move by half a page",
            },
        ],
    },
    Section {
        title: "BROWSE",
        bindings: &[
            Binding {
                keys: "Enter",
                text: "directory or other file: print the path and quit; text file or [openers] match: hand over to that program",
            },
            Binding {
                keys: ".",
                text: "toggle hidden files for this run",
            },
            Binding {
                keys: ":",
                text: "type a path to jump to (Tab completes, Enter jumps)",
            },
            Binding {
                keys: "O",
                text: "bookmark the current directory (saved to the config)",
            },
            Binding {
                keys: "o",
                text: "pick a bookmark and jump there; o again: quit in that directory",
            },
        ],
    },
    Section {
        title: "SEARCH",
        bindings: &[
            Binding {
                keys: "/",
                text: "search this directory by substring: Enter keeps the match, Esc goes back",
            },
            Binding {
                keys: "f",
                text: "fuzzy search this directory and everything below it with fzf (needs fuzzy_search = true)",
            },
        ],
    },
    Section {
        title: "SELECT",
        bindings: &[
            Binding {
                keys: "v",
                text: "select entries: j/k extend the range, v again for single-row mode, V back to range mode",
            },
            Binding {
                keys: "d",
                text: "delete the selected entries (press d again to confirm)",
            },
            Binding {
                keys: "c",
                text: "copy the selected entries (press c again to confirm)",
            },
            Binding {
                keys: "p",
                text: "paste: pd puts deleted entries back, pc copies what was copied; taken names get .1, .2",
            },
        ],
    },
    Section {
        title: "OTHER",
        bindings: &[
            Binding {
                keys: "?",
                text: "show this key list",
            },
            Binding {
                keys: "q / Esc / Ctrl-C",
                text: "quit - press the same key twice within 3 seconds",
            },
        ],
    },
];

/// One laid-out line of the overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A section heading.
    Heading(&'static str),
    /// The first line of a binding: its keys and the start of its text.
    Binding {
        /// The keys, shown in the first column.
        keys: &'static str,
        /// Beginning of the description.
        text: String,
    },
    /// A wrapped rest of the binding above.
    More(String),
    /// The empty line between two sections.
    Blank,
}

/// Lays the overlay out for a popup content width, wrapping long descriptions.
pub fn lines(width: usize) -> Vec<Line> {
    let text_width = width.saturating_sub(KEY_WIDTH).max(8);
    let mut out = Vec::new();
    for (index, section) in SECTIONS.iter().enumerate() {
        if index > 0 {
            out.push(Line::Blank);
        }
        out.push(Line::Heading(section.title));
        for binding in section.bindings {
            let mut wrapped = wrap(binding.text, text_width).into_iter();
            let first = wrapped.next().unwrap_or_default();
            out.push(Line::Binding {
                keys: binding.keys,
                text: first,
            });
            for rest in wrapped {
                out.push(Line::More(rest));
            }
        }
    }
    out
}

/// Display width of `text`, as the terminal counts it.
fn display_width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

/// Splits `text` into lines of at most `width` display columns.
///
/// ASCII words are kept whole, so `fuzzy_search = true` never breaks in the
/// middle; CJK text, which has no spaces, breaks between characters.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for token in tokens(text) {
        let token_width = display_width(token);
        if used > 0 && used + token_width > width {
            lines.push(std::mem::take(&mut line).trim_end().to_string());
            used = 0;
        }
        if token_width > width && used == 0 {
            // One word alone is wider than the line: it has to be cut.
            for ch in token.chars() {
                let ch_width = ch.width().unwrap_or(0);
                if used > 0 && used + ch_width > width {
                    lines.push(std::mem::take(&mut line).trim_end().to_string());
                    used = 0;
                }
                line.push(ch);
                used += ch_width;
            }
            continue;
        }
        if used == 0 && token.trim().is_empty() {
            continue;
        }
        line.push_str(token);
        used += token_width;
    }
    if !line.trim_end().is_empty() {
        lines.push(line.trim_end().to_string());
    }
    lines
}

/// Splits `text` into word runs, single spaces and single other characters.
fn tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut kind = Kind::Space;
    for (at, ch) in text.char_indices() {
        let next = if ch.is_whitespace() {
            Kind::Space
        } else if is_word_char(ch) {
            Kind::Word
        } else {
            Kind::Char
        };
        if at > 0 && next != kind {
            out.push(&text[start..at]);
            start = at;
        }
        kind = next;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// What a character counts as when a description is wrapped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Whitespace.
    Space,
    /// Letters, digits and the ASCII punctuation that words are made of.
    Word,
    /// Anything else: CJK text and punctuation that may break anywhere.
    Char,
}

/// Whether `ch` belongs to an ASCII word that should not be broken up.
fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || "_-/.:;=+<>|&*,#!?()[]{}'\"".contains(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_is_laid_out_with_all_its_bindings() {
        let laid_out = lines(74);
        let headings: Vec<&str> = laid_out
            .iter()
            .filter_map(|line| match line {
                Line::Heading(title) => Some(*title),
                _ => None,
            })
            .collect();
        let titles: Vec<&str> = SECTIONS.iter().map(|section| section.title).collect();
        assert_eq!(headings, titles);

        let bindings = laid_out
            .iter()
            .filter(|line| matches!(line, Line::Binding { .. }))
            .count();
        let expected: usize = SECTIONS.iter().map(|section| section.bindings.len()).sum();
        assert_eq!(bindings, expected, "each binding starts exactly one line");
    }

    #[test]
    fn no_line_is_wider_than_the_popup() {
        for width in [24, 30, 40, 55, 74, 100] {
            for line in lines(width) {
                let columns = match &line {
                    Line::Heading(title) => display_width(title) + 2,
                    Line::Binding { keys, text } => {
                        display_width(keys).max(KEY_WIDTH) + display_width(text)
                    }
                    Line::More(text) => KEY_WIDTH + display_width(text),
                    Line::Blank => 0,
                };
                assert!(
                    columns <= width.max(KEY_WIDTH + 8),
                    "width {width}: {line:?} is {columns} columns"
                );
            }
        }
    }

    #[test]
    fn short_descriptions_stay_on_one_line() {
        assert_eq!(wrap("cursor down / up", 40), vec!["cursor down / up"]);
    }

    #[test]
    fn long_words_are_cut_instead_of_overflowing() {
        let wrapped = wrap("fuzzy_search = true", 8);
        assert!(
            wrapped.iter().all(|line| display_width(line) <= 8),
            "{wrapped:?}"
        );
        assert_eq!(wrapped.concat().replace(' ', ""), "fuzzy_search=true");
    }
}
