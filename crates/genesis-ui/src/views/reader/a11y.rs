//! Selected reader text exposed to assistive technology.
//!
//! The page itself is painted from raster tiles, so there is no native text
//! control for assistive technology to read. When a passage is selected we add
//! one `Label` node whose `TextRun` children hold the selected text and whose
//! selection covers all of it. On macOS this answers `AXSelectedText`, which is
//! what the system's Speak Selection shortcut (Option+Esc) reads; screen
//! readers get the same text on the other platforms.
//!
//! Only the selected passage is exposed, and only while a selection exists,
//! so a large page does not put its whole text in the accessibility tree on
//! every frame.

use gpui_kit::{A11ySubtreeBuilder, accesskit};

/// AccessKit stores each run's character lengths in `u8`, so one run holds at
/// most this many characters.
const RUN_CHARACTERS: usize = u8::MAX as usize;

/// One run's share of the selected text.
struct Run {
    text: String,
    character_lengths: Vec<u8>,
    word_starts: Vec<u8>,
    /// Index of this run's first character in the selected text.
    start: usize,
    /// Whether the next run continues this run's line.
    continues: bool,
}

struct Grapheme {
    ch: char,
    is_word_start: bool,
}

/// Selected text as AccessKit text runs, with the selection covering all of it.
pub(super) struct SelectionA11y {
    runs: Vec<Run>,
    characters: usize,
}

impl SelectionA11y {
    /// Build the text runs for `text`, or `None` when there is nothing to
    /// expose.
    pub(super) fn new(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let mut runs = Vec::new();
        let mut start = 0;
        let mut line: Vec<Grapheme> = Vec::new();
        let mut was_space = true;
        let mut index = 0;
        let flush = |line: &mut Vec<Grapheme>, runs: &mut Vec<Run>, start: &mut usize| {
            if line.is_empty() {
                return;
            }
            let count = line.len().div_ceil(RUN_CHARACTERS);
            for (chunk_index, chunk) in line.chunks(RUN_CHARACTERS).enumerate() {
                let mut run = Run::new(chunk);
                run.start = *start;
                run.continues = chunk_index + 1 < count;
                *start += chunk.len();
                runs.push(run);
            }
            line.clear();
        };
        for ch in text.chars() {
            let is_space = ch.is_whitespace();
            let is_word_start = was_space && !is_space && index != 0;
            was_space = is_space || ch == '\n';
            line.push(Grapheme { ch, is_word_start });
            index += 1;
            if ch == '\n' {
                flush(&mut line, &mut runs, &mut start);
            }
        }
        flush(&mut line, &mut runs, &mut start);
        if runs.last().is_some_and(|run| run.text.ends_with('\n')) {
            // A selection ending in a line break still has an end position
            // after the break, in an empty run.
            runs.push(Run::new(&[]));
            if let Some(run) = runs.last_mut() {
                run.start = start;
            }
        }
        Some(Self {
            runs,
            characters: index,
        })
    }

    /// Add the text runs and the full selection to the parent node.
    pub(super) fn push(&self, builder: &mut A11ySubtreeBuilder) {
        let ids: Vec<_> = (0..self.runs.len())
            .map(|run| builder.synthetic_node_id(("selection-text-run", run)))
            .collect();
        let mut previous_continues = false;
        for (index, run) in self.runs.iter().enumerate() {
            let mut node = accesskit::Node::new(accesskit::Role::TextRun);
            node.set_text_direction(accesskit::TextDirection::LeftToRight);
            if run.continues {
                node.set_next_on_line(ids[index + 1]);
            }
            if previous_continues {
                node.set_previous_on_line(ids[index - 1]);
            }
            previous_continues = run.continues;
            node.set_value(run.text.as_str());
            node.set_character_lengths(run.character_lengths.as_slice());
            node.set_word_starts(run.word_starts.as_slice());
            builder.push_child(ids[index], node);
        }
        builder
            .parent_node()
            .set_text_selection(accesskit::TextSelection {
                anchor: position(&self.runs, &ids, 0),
                focus: position(&self.runs, &ids, self.characters),
            });
    }
}

impl Run {
    fn new(chunk: &[Grapheme]) -> Self {
        Self {
            text: chunk.iter().map(|grapheme| grapheme.ch).collect(),
            character_lengths: chunk
                .iter()
                .map(|grapheme| grapheme.ch.len_utf8() as u8)
                .collect(),
            word_starts: chunk
                .iter()
                .enumerate()
                .filter(|(_, grapheme)| grapheme.is_word_start)
                .map(|(index, _)| index as u8)
                .collect(),
            start: 0,
            continues: false,
        }
    }

    fn len(&self) -> usize {
        self.character_lengths.len()
    }

    fn ends_line(&self) -> bool {
        self.text.ends_with('\n')
    }
}

/// The position of character `index` in the run that holds it. An index at the
/// end of a run that does not end in a line break stays at that run's end;
/// after a line break it starts the next run.
fn position(runs: &[Run], ids: &[accesskit::NodeId], index: usize) -> accesskit::TextPosition {
    let last = runs.len() - 1;
    let run = runs
        .iter()
        .position(|run| {
            let end = run.start + run.len();
            index < end || (index == end && !run.ends_line())
        })
        .unwrap_or(last);
    accesskit::TextPosition {
        node: ids[run],
        character_index: index.saturating_sub(runs[run].start).min(runs[run].len()),
    }
}

#[cfg(test)]
mod tests {
    use super::{RUN_CHARACTERS, SelectionA11y};

    #[test]
    fn a_long_selection_is_split_into_runs_of_at_most_255_characters() {
        let text = "a".repeat(RUN_CHARACTERS + 45);
        let a11y = SelectionA11y::new(&text).unwrap();
        assert_eq!(a11y.runs.len(), 2);
        assert_eq!(a11y.runs[0].len(), RUN_CHARACTERS);
        assert_eq!(a11y.runs[1].len(), 45);
        assert_eq!(a11y.runs[0].start, 0);
        assert_eq!(a11y.runs[1].start, RUN_CHARACTERS);
        assert!(a11y.runs[0].continues);
        assert!(!a11y.runs[1].continues);
        assert_eq!(a11y.characters, RUN_CHARACTERS + 45);
    }

    #[test]
    fn a_line_break_starts_a_new_run_and_counts_as_a_character() {
        let a11y = SelectionA11y::new("ab\ncd").unwrap();
        assert_eq!(a11y.runs.len(), 2);
        assert_eq!(a11y.runs[0].text, "ab\n");
        assert_eq!(a11y.runs[1].text, "cd");
        assert_eq!(a11y.runs[0].len(), 3);
        assert_eq!(a11y.runs[1].start, 3);
        assert_eq!(a11y.characters, 5);
    }

    #[test]
    fn character_lengths_are_utf8_byte_lengths() {
        let a11y = SelectionA11y::new("é漢a").unwrap();
        assert_eq!(a11y.runs[0].character_lengths, vec![2, 3, 1]);
        assert_eq!(a11y.characters, 3);
    }

    #[test]
    fn empty_text_is_not_exposed() {
        assert!(SelectionA11y::new("").is_none());
    }
}
