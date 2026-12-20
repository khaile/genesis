//! Page geometry shared by the reader and the PDF worker.
//!
//! The reader lays out a page to request tiles; the worker lays it out again to
//! render them. Both go through [`PageLayout`] so a requested tile can never
//! drift from the pixels the worker produces.

/// Fallback height / width for a page whose dimensions are missing or invalid.
pub const DEFAULT_ASPECT: f32 = 1.32;

/// Target maximum bytes for one rendered tile. Tall pages are split into tiles
/// so a single page bitmap stays bounded.
const MAX_TILE_BYTES: usize = 32 * 1024 * 1024;

/// Geometry of a page rendered at one width.
///
/// The default value is the zero layout used before the first render.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageLayout {
    aspect: f32,
    height: f32,
    tile_height: f32,
    tile_count: u32,
}

/// One vertical slice of a laid-out page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileSpan {
    /// Offset from the top of the page, in rendered pixels.
    pub top_px: f32,
    /// Offset of the bottom edge, in rendered pixels.
    pub bottom_px: f32,
    /// Top edge as a fraction of the page height.
    pub top: f32,
    /// Bottom edge as a fraction of the page height.
    pub bottom: f32,
}

impl PageLayout {
    /// Lay out a page of `width` rendered pixels and the given height / width.
    ///
    /// Invalid aspect ratios fall back to [`DEFAULT_ASPECT`], and the page is
    /// always at least wide enough to render one pixel column.
    #[must_use]
    pub fn new(width: u32, aspect: f32) -> Self {
        let width = width.max(1);
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            DEFAULT_ASPECT
        };
        let height = aspect * width as f32;
        let tile_height = tile_height_for(width) as f32;
        let tile_count = (height / tile_height).ceil().max(1.0) as u32;
        Self {
            aspect,
            height,
            tile_height,
            tile_count,
        }
    }

    /// The page's height / width, with invalid values resolved.
    #[must_use]
    pub fn aspect(&self) -> f32 {
        self.aspect
    }

    /// How many tiles the page is split into.
    #[must_use]
    pub fn tile_count(&self) -> u32 {
        self.tile_count
    }

    /// The span of one tile, or `None` when it is outside the page.
    #[must_use]
    pub fn tile(&self, index: u32) -> Option<TileSpan> {
        if index >= self.tile_count {
            return None;
        }
        let top_px = index as f32 * self.tile_height;
        let bottom_px = ((index + 1) as f32 * self.tile_height).min(self.height);
        Some(TileSpan {
            top_px,
            bottom_px,
            top: top_px / self.height,
            bottom: bottom_px / self.height,
        })
    }

    /// Every tile's vertical span as a fraction of the page height.
    pub fn spans(&self) -> impl Iterator<Item = (f32, f32)> + '_ {
        (0..self.tile_count)
            .filter_map(move |index| self.tile(index).map(|span| (span.top, span.bottom)))
    }
}

/// Tile height for a given render width: fewer, taller tiles on narrow pages,
/// where interpreting the page dominates anyway. Clamped to the `u16` height
/// supported by the rasterizer.
fn tile_height_for(width: u32) -> u32 {
    let pixels = MAX_TILE_BYTES / 4 / width.max(1) as usize;
    (pixels as u32).clamp(4800, u16::MAX as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_page_is_one_tile() {
        let layout = PageLayout::new(100, 1.5);
        assert_eq!(layout.tile_count(), 1);
        assert_eq!(
            layout.tile(0),
            Some(TileSpan {
                top_px: 0.0,
                bottom_px: 150.0,
                top: 0.0,
                bottom: 1.0,
            })
        );
        assert_eq!(layout.tile(1), None);
    }

    #[test]
    fn tall_pages_split_into_contiguous_tiles() {
        // 3200px wide, fifteen times taller than wide: ten full tiles.
        let layout = PageLayout::new(3200, 15.0);
        assert_eq!(layout.tile_count(), 10);

        let first = layout.tile(0).unwrap();
        assert_eq!(first.top_px, 0.0);
        assert_eq!(first.top, 0.0);
        assert!((first.bottom - 0.1).abs() < 1e-6);

        let last = layout.tile(9).unwrap();
        assert!(last.top_px > 0.0);
        assert_eq!(last.bottom, 1.0);
        assert_eq!(layout.tile(10), None);

        assert_eq!(layout.spans().count(), 10);
        assert_eq!(layout.spans().last().unwrap().1, 1.0);
    }

    #[test]
    fn a_partial_last_tile_ends_at_the_page_bottom() {
        // Just over ten tiles' worth of height.
        let layout = PageLayout::new(3200, 15.015);
        assert_eq!(layout.tile_count(), 11);
        let last = layout.tile(10).unwrap();
        assert_eq!(last.bottom, 1.0);
        assert!(last.bottom_px > last.top_px);
        assert!(last.bottom_px <= 15.015 * 3200.0);
    }

    #[test]
    fn narrow_pages_stay_one_tile() {
        let layout = PageLayout::new(100, 1.32);
        assert_eq!(layout.tile_count(), 1);
        assert!((layout.tile(0).unwrap().bottom_px - 132.0).abs() < 1e-6);
    }

    #[test]
    fn invalid_aspects_fall_back() {
        for aspect in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            let layout = PageLayout::new(100, aspect);
            assert_eq!(layout.aspect(), DEFAULT_ASPECT, "aspect {aspect}");
            assert_eq!(layout.tile_count(), 1);
        }
        // A zero width still lays out one pixel column.
        assert_eq!(PageLayout::new(0, 1.5).tile_count(), 1);
    }
}
