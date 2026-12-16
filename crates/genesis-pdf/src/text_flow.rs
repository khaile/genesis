//! Text flow: one reading-order stream shared by find and copy.
//!
//! A page's glyphs carry positions but no explicit spaces or line breaks. Both
//! searching and copying need the same rules to infer them, so this module
//! builds the stream once and lets each consumer read it differently: find
//! matches case-insensitively across breaks, copy renders line breaks as
//! newlines and word gaps as spaces.

use crate::text_layer::TextGlyph;

/// What a character is in the normalized stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A visible character.
    Text,
    /// A gap between words, or explicit whitespace.
    Space,
    /// A change of line, or explicit newline.
    Line,
}

/// A page's glyphs normalized into one character stream.
///
/// Every character remembers the glyph it came from, so a match over the
/// stream maps back to inclusive glyph ranges that the reader can highlight.
pub struct TextFlow {
    chars: Vec<char>,
    kinds: Vec<Kind>,
    glyphs: Vec<usize>,
}

impl TextFlow {
    pub fn new(glyphs: &[TextGlyph]) -> Self {
        let mut flow = Self {
            chars: Vec::new(),
            kinds: Vec::new(),
            glyphs: Vec::new(),
        };
        for (index, glyph) in glyphs.iter().enumerate() {
            if index > 0 {
                let previous = &glyphs[index - 1];
                if let Some(kind) = break_between(previous, glyph) {
                    flow.push_break(kind, index);
                }
            }
            for ch in glyph.text.chars() {
                if ch.is_whitespace() {
                    let kind = if ch == '\n' || ch == '\r' {
                        Kind::Line
                    } else {
                        Kind::Space
                    };
                    flow.push_break(kind, index);
                } else {
                    flow.chars.push(ch);
                    flow.kinds.push(Kind::Text);
                    flow.glyphs.push(index);
                }
            }
        }
        flow
    }

    /// Add a break character, collapsing runs of whitespace. A line break
    /// upgrades a preceding space so a line never starts with " \n".
    fn push_break(&mut self, kind: Kind, glyph: usize) {
        match self.kinds.last() {
            Some(Kind::Line) => return,
            Some(Kind::Space) if kind == Kind::Space => return,
            Some(Kind::Space) => {
                let last = self.kinds.len() - 1;
                self.chars[last] = '\n';
                self.kinds[last] = Kind::Line;
                self.glyphs[last] = glyph;
                return;
            }
            _ => {}
        }
        self.chars.push(if kind == Kind::Line { '\n' } else { ' ' });
        self.kinds.push(kind);
        self.glyphs.push(glyph);
    }

    /// Case-insensitive matches of `query`, as inclusive glyph ranges.
    ///
    /// Whitespace in the query is collapsed, so "hello   world" matches across
    /// an implied space or line break.
    pub fn find(&self, query: &str) -> Vec<(usize, usize)> {
        let query: Vec<char> = query
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .collect();
        if query.is_empty() {
            return Vec::new();
        }

        // Lowercasing one character can produce several, so match over an
        // expanded copy that remembers which stream character each came from.
        let mut haystack = Vec::new();
        let mut flow_of_char = Vec::new();
        for (index, ch) in self.chars.iter().enumerate() {
            if self.kinds[index] == Kind::Text {
                for lower in ch.to_lowercase() {
                    haystack.push(lower);
                    flow_of_char.push(index);
                }
            } else {
                haystack.push(' ');
                flow_of_char.push(index);
            }
        }

        let mut matches = Vec::new();
        let mut index = 0;
        while index + query.len() <= haystack.len() {
            if haystack[index..index + query.len()] == query[..] {
                let start = self.glyphs[flow_of_char[index]];
                let end = self.glyphs[flow_of_char[index + query.len() - 1]];
                matches.push((start, end));
                index += query.len();
            } else {
                index += 1;
            }
        }
        matches
    }

    /// The text between two glyph indices, with line and word breaks.
    pub fn text(&self, start: usize, end: usize) -> String {
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let mut out = String::new();
        for (index, ch) in self.chars.iter().enumerate() {
            let glyph = self.glyphs[index];
            if glyph < start || glyph > end {
                continue;
            }
            match self.kinds[index] {
                Kind::Text => out.push(*ch),
                Kind::Space => {
                    if !out.ends_with([' ', '\n']) {
                        out.push(' ');
                    }
                }
                Kind::Line => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
        }
        out.trim().to_string()
    }
}

/// How two adjacent glyphs are separated: a line change wins over a word gap.
fn break_between(previous: &TextGlyph, glyph: &TextGlyph) -> Option<Kind> {
    let height = (previous.rect[3] - previous.rect[1]).max(0.001);
    if (glyph.rect[1] - previous.rect[1]).abs() > height * 0.6 {
        Some(Kind::Line)
    } else if glyph.rect[0] - previous.rect[2] > height * 0.25 {
        Some(Kind::Space)
    } else {
        None
    }
}

/// The break character implied between two adjacent glyphs, if any: a
/// newline when the glyph moves to another line, a space across a word gap.
pub fn inferred_break(previous: &TextGlyph, glyph: &TextGlyph) -> Option<char> {
    break_between(previous, glyph).map(|kind| match kind {
        Kind::Line => '\n',
        Kind::Space | Kind::Text => ' ',
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(text: &str, rect: [f32; 4]) -> TextGlyph {
        TextGlyph {
            text: text.to_string(),
            rect,
        }
    }

    /// Two words on one line, separated by a gap.
    fn one_line() -> Vec<TextGlyph> {
        vec![
            glyph("Hello", [0.1, 0.1, 0.2, 0.12]),
            glyph("world", [0.4, 0.1, 0.5, 0.12]),
        ]
    }

    /// One word per line.
    fn two_lines() -> Vec<TextGlyph> {
        vec![
            glyph("first", [0.1, 0.1, 0.2, 0.12]),
            glyph("second", [0.1, 0.3, 0.2, 0.32]),
        ]
    }

    #[test]
    fn find_crosses_implied_spaces_case_insensitively() {
        let flow = TextFlow::new(&one_line());
        assert_eq!(flow.find("hello world"), vec![(0, 1)]);
        assert_eq!(flow.find("WORLD"), vec![(1, 1)]);
        assert!(flow.find("goodbye").is_empty());
        assert!(flow.find("   ").is_empty());
    }

    #[test]
    fn find_crosses_line_breaks() {
        let flow = TextFlow::new(&two_lines());
        assert_eq!(flow.find("first second"), vec![(0, 1)]);
    }

    #[test]
    fn copy_uses_newlines_between_lines_and_spaces_between_words() {
        let flow = TextFlow::new(&one_line());
        assert_eq!(flow.text(0, 1), "Hello world");
        assert_eq!(flow.text(1, 0), "Hello world");

        let flow = TextFlow::new(&two_lines());
        assert_eq!(flow.text(0, 1), "first\nsecond");
    }

    #[test]
    fn copy_ignores_breaks_at_the_edges_of_a_selection() {
        let flow = TextFlow::new(&two_lines());
        assert_eq!(flow.text(0, 0), "first");
        assert_eq!(flow.text(1, 1), "second");
    }

    #[test]
    fn explicit_whitespace_collapses() {
        let glyphs = vec![
            glyph("one ", [0.1, 0.1, 0.2, 0.12]),
            glyph(" two", [0.2, 0.1, 0.3, 0.12]),
        ];
        let flow = TextFlow::new(&glyphs);
        assert_eq!(flow.text(0, 1), "one two");
        assert_eq!(flow.find("one two"), vec![(0, 1)]);
    }

    #[test]
    fn a_line_break_replaces_a_preceding_space() {
        let glyphs = vec![
            glyph("end ", [0.1, 0.1, 0.2, 0.12]),
            glyph("next", [0.1, 0.3, 0.2, 0.32]),
        ];
        let flow = TextFlow::new(&glyphs);
        assert_eq!(flow.text(0, 1), "end\nnext");
    }
}
