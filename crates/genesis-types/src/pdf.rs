//! PDF-facing data: outlines, placed glyphs, and search hits.

/// One entry of the PDF's outline, flattened in document order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub page: Option<u32>,
    /// Nesting level, starting at zero.
    pub depth: u16,
}

/// One glyph placed on a page, in normalized page coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct TextGlyph {
    /// Unicode text for the glyph (may be empty or multiple characters).
    pub text: String,
    /// `[x0, y0, x1, y1]`, with `(0, 0)` at the top-left of the page and
    /// `(1, 1)` at the bottom-right.
    pub rect: [f32; 4],
}

impl TextGlyph {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect[0] && x <= self.rect[2] && y >= self.rect[1] && y <= self.rect[3]
    }

    pub fn center(&self) -> (f32, f32) {
        (
            (self.rect[0] + self.rect[2]) / 2.0,
            (self.rect[1] + self.rect[3]) / 2.0,
        )
    }
}

/// One occurrence of a search query in a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub page: u32,
    /// Inclusive glyph range inside the page's text layer.
    pub start: usize,
    pub end: usize,
}
