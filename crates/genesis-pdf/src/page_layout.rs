//! Page geometry shared by the reader and the PDF worker.
//!
//! The reader lays out a page to request tiles; the worker lays it out again to
//! render them. Both go through [`PageLayout`] so a requested tile can never
//! drift from the pixels the worker produces.

/// Fallback height / width for a page whose dimensions are missing or invalid.
pub const DEFAULT_ASPECT: f32 = 1.32;

/// Target maximum bytes for one rendered tile. Tall pages are split into tiles
/// so a single page bitmap stays bounded. Kept modest because a tile lives
/// twice (the CPU buffer plus the GPU texture GPUI uploads from it), and only
/// the tiles intersecting the viewport are rendered.
///
/// Shared with the worker's `LoadedDoc::render_tile` allocation guard so the
/// layout and the rendered pixmap can never disagree about the budget.
pub(crate) const MAX_TILE_BYTES: usize = 16 * 1024 * 1024;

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
/// where interpreting the page dominates anyway, but never taller than the
/// byte budget allows. Clamped to the `u16` height supported by the rasterizer.
fn tile_height_for(width: u32) -> u32 {
    let pixels = MAX_TILE_BYTES / 4 / width.max(1) as usize;
    (pixels as u32).clamp(1, u16::MAX as u32)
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
        // 3200px wide, fifteen times taller than wide: several full tiles.
        let layout = PageLayout::new(3200, 15.0);
        let count = layout.tile_count();
        assert!(count > 1);

        let first = layout.tile(0).unwrap();
        assert_eq!(first.top_px, 0.0);
        assert_eq!(first.top, 0.0);

        for index in 1..count {
            let previous = layout.tile(index - 1).unwrap();
            let tile = layout.tile(index).unwrap();
            assert!((tile.top_px - previous.bottom_px).abs() < 1e-3);
            assert!((tile.top - previous.bottom).abs() < 1e-6);
        }

        let last = layout.tile(count - 1).unwrap();
        assert!(last.top_px > 0.0);
        assert_eq!(last.bottom, 1.0);
        assert_eq!(layout.tile(count), None);

        assert_eq!(layout.spans().count() as u32, count);
        assert_eq!(layout.spans().last().unwrap().1, 1.0);
    }

    #[test]
    fn a_partial_last_tile_ends_at_the_page_bottom() {
        // A normal page is taller than one budget-sized tile at this width.
        let layout = PageLayout::new(3200, 1.5);
        assert_eq!(layout.tile_count(), 4);
        let last = layout.tile(3).unwrap();
        assert_eq!(last.bottom, 1.0);
        assert!(last.top_px > 0.0);
        assert!(last.bottom_px > last.top_px);
        assert!(last.bottom_px <= 1.5 * 3200.0);
    }

    #[test]
    fn tiles_stay_within_the_byte_budget() {
        // Cover the 1747/1748 pixel boundary where the old 4800-row floor
        // started to exceed the budget, and widths above MAX_RENDER_WIDTH.
        for width in [
            1u32, 64, 100, 1000, 1746, 1747, 1748, 2300, 3199, 3200, 4000,
        ] {
            for aspect in [1.32f32, 1.5, 15.0] {
                let layout = PageLayout::new(width, aspect);
                assert_eq!(layout.spans().count() as u32, layout.tile_count());
                assert_eq!(layout.tile(0).unwrap().top_px, 0.0);

                let mut previous_bottom = 0.0;
                for index in 0..layout.tile_count() {
                    let span = layout.tile(index).unwrap();
                    assert_eq!(
                        span.top_px, previous_bottom,
                        "width {width}, aspect {aspect}: tile {index} is not contiguous"
                    );
                    let pixels = (span.bottom_px - span.top_px).ceil().max(1.0) as usize;
                    let bytes = pixels * width as usize * 4;
                    assert!(
                        bytes <= MAX_TILE_BYTES,
                        "width {width}, aspect {aspect}: tile {index} would be {bytes} bytes"
                    );
                    previous_bottom = span.bottom_px;
                }

                let last = layout.tile(layout.tile_count() - 1).unwrap();
                assert_eq!(last.bottom, 1.0, "width {width}, aspect {aspect}");
                assert!(
                    last.bottom_px <= (aspect * width as f32).ceil() + 1.0,
                    "width {width}, aspect {aspect}: page ends at {}",
                    last.bottom_px
                );
            }
        }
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
