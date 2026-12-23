//! PDF-facing data: outlines, placed glyphs, links, and search hits.

/// One entry of the PDF's outline, flattened in document order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    /// Heading text.
    pub title: String,
    /// Zero-based destination page, when the entry links to one.
    pub page: Option<u32>,
    /// Nesting level, starting at zero.
    pub depth: u16,
}

/// A rectangle on a page, in normalized page coordinates: `(0, 0)` at the
/// top-left and `(1, 1)` at the bottom-right.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageRect {
    pub top_left_x: f32,
    pub top_left_y: f32,
    pub bottom_right_x: f32,
    pub bottom_right_y: f32,
}

impl PageRect {
    /// A rectangle from its edges.
    #[must_use]
    pub fn new(top_left_x: f32, top_left_y: f32, bottom_right_x: f32, bottom_right_y: f32) -> Self {
        Self {
            top_left_x,
            top_left_y,
            bottom_right_x,
            bottom_right_y,
        }
    }

    /// Whether the point `(x, y)` falls inside the rectangle.
    #[must_use]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.top_left_x
            && x <= self.bottom_right_x
            && y >= self.top_left_y
            && y <= self.bottom_right_y
    }

    /// The rectangle's center.
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (
            (self.top_left_x + self.bottom_right_x) / 2.0,
            (self.top_left_y + self.bottom_right_y) / 2.0,
        )
    }

    /// Horizontal extent.
    #[must_use]
    pub fn width(&self) -> f32 {
        self.bottom_right_x - self.top_left_x
    }

    /// Vertical extent.
    #[must_use]
    pub fn height(&self) -> f32 {
        self.bottom_right_y - self.top_left_y
    }

    /// Whether every edge is within `tolerance` of `other`'s.
    #[must_use]
    pub fn approx_eq(&self, other: Self, tolerance: f32) -> bool {
        (self.top_left_x - other.top_left_x).abs() < tolerance
            && (self.top_left_y - other.top_left_y).abs() < tolerance
            && (self.bottom_right_x - other.bottom_right_x).abs() < tolerance
            && (self.bottom_right_y - other.bottom_right_y).abs() < tolerance
    }

    /// The smallest rectangle covering both.
    #[must_use]
    pub fn union(&self, other: Self) -> Self {
        Self {
            top_left_x: self.top_left_x.min(other.top_left_x),
            top_left_y: self.top_left_y.min(other.top_left_y),
            bottom_right_x: self.bottom_right_x.max(other.bottom_right_x),
            bottom_right_y: self.bottom_right_y.max(other.bottom_right_y),
        }
    }
}

/// One glyph placed on a page, in normalized page coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct TextGlyph {
    /// Unicode text for the glyph (may be empty or multiple characters).
    pub text: String,
    /// Where the glyph sits on the page.
    pub rect: PageRect,
}

impl TextGlyph {
    /// Whether the normalized point `(x, y)` falls inside this glyph.
    #[must_use]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.rect.contains(x, y)
    }

    /// The glyph's center in normalized coordinates.
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        self.rect.center()
    }
}

/// What clicking a link on a page should do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// An external URL, opened outside the app.
    Uri(String),
    /// A zero-based page in the same document.
    Page(u32),
}

/// One clickable link region on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct PageLink {
    /// Where the link sits on the page, in normalized page coordinates.
    pub rect: PageRect,
    /// What clicking it should do.
    pub target: LinkTarget,
}

/// One occurrence of a search query in a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    /// Zero-based page the match is on.
    pub page: u32,
    /// Inclusive glyph range inside the page's text layer.
    pub start: usize,
    /// Inclusive glyph range inside the page's text layer.
    pub end: usize,
}
