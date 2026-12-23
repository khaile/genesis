//! Colored highlights over selected passages.

/// The palette a highlight can be drawn in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HighlightColor {
    /// Strong red.
    Red,
    /// Warm orange.
    Orange,
    /// Reading yellow, the default.
    #[default]
    Yellow,
    /// Leaf green.
    Green,
    /// Bright blue.
    Blue,
    /// Violet purple.
    Purple,
    /// Neutral gray.
    Gray,
}

impl HighlightColor {
    /// Every color, in palette order.
    pub const ALL: [Self; 7] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    /// The stored spelling of this color.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
        }
    }

    /// Parse a stored spelling, accepting either case; `None` when unknown.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "purple" => Some(Self::Purple),
            "gray" | "grey" => Some(Self::Gray),
            _ => None,
        }
    }
}

/// How an annotation is drawn over the text it covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnnotationStyle {
    /// A translucent fill behind the text.
    #[default]
    Highlight,
    /// A line under the text.
    Underline,
}

impl AnnotationStyle {
    /// The stored spelling of this style.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Highlight => "highlight",
            Self::Underline => "underline",
        }
    }

    /// Parse a stored spelling, accepting either case; `None` when unknown.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "highlight" => Some(Self::Highlight),
            "underline" => Some(Self::Underline),
            _ => None,
        }
    }
}

/// A highlighted passage on one page.
///
/// The range is glyph indices into the page's text layer, the same space the
/// reader's selection uses. The passage's text is kept alongside it so a
/// highlight can still be listed and matched when the text layer changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Highlight {
    /// Database row id.
    pub id: i64,
    /// The highlighted document's id.
    pub document_id: String,
    /// Zero-based page the passage is on.
    pub page: u32,
    /// First glyph of the range, inclusive.
    pub start: usize,
    /// Last glyph of the range, inclusive.
    pub end: usize,
    /// The color it is drawn in.
    pub color: HighlightColor,
    /// Whether it is filled or underlined.
    pub style: AnnotationStyle,
    /// The passage's text.
    pub text: String,
    /// When it was created, as a Unix timestamp.
    pub created_at: i64,
}

impl Highlight {
    /// Whether this highlight shares any glyph with `start..=end`.
    #[must_use]
    pub fn intersects(&self, start: usize, end: usize) -> bool {
        self.start <= end && self.end >= start
    }
}

/// Whether these inclusive glyph ranges together cover `start..=end`.
///
/// The reader's "remove this color" ring and the database toggle share this
/// predicate, so a ringed swatch is exactly a click that removes.
#[must_use]
pub fn ranges_cover(ranges: &[(usize, usize)], start: usize, end: usize) -> bool {
    let mut ranges = ranges.to_vec();
    ranges.sort_unstable();
    let mut cursor = start;
    for (range_start, range_end) in ranges {
        if range_start > cursor {
            return false;
        }
        cursor = cursor.max(range_end.saturating_add(1));
        if cursor > end {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_round_trip_through_their_stored_spelling() {
        for color in HighlightColor::ALL {
            assert_eq!(HighlightColor::parse(color.as_str()), Some(color));
        }
        assert_eq!(
            HighlightColor::parse(" Yellow "),
            Some(HighlightColor::Yellow)
        );
        assert_eq!(HighlightColor::parse("grey"), Some(HighlightColor::Gray));
        assert_eq!(HighlightColor::parse("pink"), None);
    }

    #[test]
    fn styles_round_trip_through_their_stored_spelling() {
        for style in [AnnotationStyle::Highlight, AnnotationStyle::Underline] {
            assert_eq!(AnnotationStyle::parse(style.as_str()), Some(style));
        }
        assert_eq!(
            AnnotationStyle::parse(" Underline "),
            Some(AnnotationStyle::Underline)
        );
        assert_eq!(AnnotationStyle::parse("strike"), None);
    }

    #[test]
    fn the_default_annotation_is_a_yellow_highlight() {
        assert_eq!(HighlightColor::default(), HighlightColor::Yellow);
        assert_eq!(AnnotationStyle::default(), AnnotationStyle::Highlight);
    }

    #[test]
    fn highlights_intersect_by_glyph_range() {
        let highlight = Highlight {
            id: 1,
            document_id: "doc".to_string(),
            page: 0,
            start: 10,
            end: 20,
            color: HighlightColor::Yellow,
            style: AnnotationStyle::Highlight,
            text: "passage".to_string(),
            created_at: 0,
        };
        assert!(highlight.intersects(10, 20));
        assert!(highlight.intersects(20, 30));
        assert!(highlight.intersects(5, 10));
        assert!(highlight.intersects(12, 14));
        assert!(!highlight.intersects(21, 30));
        assert!(!highlight.intersects(0, 9));
    }

    #[test]
    fn ranges_cover_the_selection_when_they_join() {
        assert!(ranges_cover(&[(10, 20)], 10, 20));
        assert!(
            ranges_cover(&[(15, 25), (10, 14)], 10, 25),
            "out of order and adjacent ranges still cover"
        );
        assert!(ranges_cover(&[(5, 30)], 10, 20), "wider than the selection");
        assert!(!ranges_cover(&[(10, 14)], 10, 20), "stops short");
        assert!(!ranges_cover(&[(10, 12), (14, 20)], 10, 20), "a gap");
        assert!(!ranges_cover(&[], 10, 20));
    }
}
