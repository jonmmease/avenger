//! Single-line text buffer with grapheme-safe caret, selection, and word navigation.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// A line of text with a selection from an anchor to a caret on grapheme boundaries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Edit {
    pub(crate) text: String,
    pub(crate) anchor: usize,
    pub(crate) caret: usize,
}

/// How far a movement or deletion reaches from the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    Grapheme,
    Word,
    Line,
}

impl Edit {
    pub(crate) fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    pub(crate) fn sync(&mut self, text: &str) {
        if self.text != text {
            self.text = text.to_string();
            self.anchor = boundary(text, self.anchor);
            self.caret = boundary(text, self.caret);
        }
    }

    pub(crate) fn place(&mut self, offset: usize, extend: bool) {
        self.caret = boundary(&self.text, offset);
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub(crate) fn select(&mut self, range: Range<usize>) {
        self.anchor = boundary(&self.text, range.start);
        self.caret = boundary(&self.text, range.end);
    }

    pub(crate) fn span(&mut self, from: Range<usize>, to: Range<usize>) {
        let (anchor, caret) = if to.start < from.start {
            (from.end, to.start)
        } else {
            (from.start, to.end.max(from.end))
        };
        self.anchor = boundary(&self.text, anchor);
        self.caret = boundary(&self.text, caret);
    }

    pub(crate) fn select_all(&mut self) {
        self.select(0..self.text.len());
    }

    pub(crate) fn move_caret(&mut self, reach: Reach, forward: bool, extend: bool) {
        let selection = self.selection();
        let from = match (extend, forward) {
            (true, _) => self.caret,
            (false, true) => selection.end,
            (false, false) => selection.start,
        };
        let to = match reach {
            Reach::Grapheme if !extend && !selection.is_empty() => from,
            reach => self.reach(from, reach, forward),
        };
        self.place(to, extend);
    }

    pub(crate) fn insert(&mut self, text: &str) {
        let selection = self.selection();
        self.text.replace_range(selection.clone(), text);
        self.caret = next_boundary(&self.text, selection.start + text.len());
        self.anchor = self.caret;
    }

    pub(crate) fn delete(&mut self, reach: Reach, forward: bool) {
        if self.anchor == self.caret {
            self.caret = self.reach(self.caret, reach, forward);
        }
        self.insert("");
    }

    fn reach(&self, from: usize, reach: Reach, forward: bool) -> usize {
        let text = self.text.as_str();
        match (reach, forward) {
            (Reach::Grapheme, true) => text[from..]
                .graphemes(true)
                .next()
                .map_or(from, |g| from + g.len()),
            (Reach::Grapheme, false) => text[..from]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(start, _)| start),
            (Reach::Word, true) => text
                .unicode_word_indices()
                .map(|(start, word)| start + word.len())
                .find(|&end| end > from)
                .unwrap_or(text.len()),
            (Reach::Word, false) => text
                .unicode_word_indices()
                .map(|(start, _)| start)
                .rfind(|&start| start < from)
                .unwrap_or(0),
            (Reach::Line, true) => text.len(),
            (Reach::Line, false) => 0,
        }
    }
}

/// The last grapheme boundary of `text` at or before `offset`.
pub(crate) fn boundary(text: &str, offset: usize) -> usize {
    if offset >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .map(|(start, _)| start)
        .take_while(|&start| start <= offset)
        .last()
        .unwrap_or(0)
}

/// The first grapheme boundary of `text` at or after `offset`.
fn next_boundary(text: &str, offset: usize) -> usize {
    if offset >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .map(|(start, _)| start)
        .find(|&start| start >= offset)
        .unwrap_or(text.len())
}

/// Replace line breaks and tabs with spaces and strip other control characters.
pub(crate) fn single_line(text: &str) -> String {
    text.replace("\r\n", " ")
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}
