//! The rendered page and its invisible text layer.

use std::sync::Arc;

use gpui_kit::{
    Bounds, Canvas, Corners, CursorStyle, DispatchPhase, Entity, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Window, canvas, fill, point,
    prelude::*, px, size,
};

use genesis_core::db::{AnnotationStyle, HighlightColor};
use genesis_pdf::text_layer::{PageRect, TextGlyph};

use crate::{app::GenesisApp, theme};

/// An inclusive range of glyph indices into a page's text layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GlyphRange {
    start: usize,
    end: usize,
}

impl GlyphRange {
    /// Build a range, ordering the ends so either drag direction reads the
    /// same.
    pub(super) fn new(start: usize, end: usize) -> Self {
        Self {
            start: start.min(end),
            end: start.max(end),
        }
    }

    /// The glyphs the range covers.
    fn glyphs<'a>(&self, glyphs: &'a [TextGlyph]) -> impl Iterator<Item = &'a TextGlyph> {
        glyphs.iter().take(self.end + 1).skip(self.start)
    }
}

/// A tile's vertical slice of a page, as fractions of the page height.
#[derive(Clone, Copy, Debug)]
pub(super) struct TileSpan {
    top: f32,
    bottom: f32,
}

impl TileSpan {
    pub(super) fn new(top: f32, bottom: f32) -> Self {
        Self { top, bottom }
    }

    /// The slice's height, never zero so it can divide.
    fn height(&self) -> f32 {
        (self.bottom - self.top).max(f32::EPSILON)
    }

    /// Whether a page fraction lies inside the slice.
    fn contains(&self, y: f32) -> bool {
        y >= self.top && y < self.bottom
    }

    /// Whether any part of a rect's vertical extent lies in the slice.
    fn intersects(&self, rect: PageRect) -> bool {
        rect.top_left_y < self.bottom && rect.bottom_right_y > self.top
    }

    /// Where a page fraction sits in the slice: 0 at its top, 1 at its bottom.
    fn local(&self, y: f32) -> f32 {
        (y - self.top) / self.height()
    }

    /// The page fraction at a position in the slice, the inverse of `local`.
    fn at(&self, local: f32) -> f32 {
        self.top + local * self.height()
    }

    /// The point a drag pointer resolves to inside this tile, or `None` when
    /// the pointer belongs to another tile.
    ///
    /// Every tile spans the page's full width, so the pointer is clamped to
    /// the tile horizontally. Vertically the first tile also owns the space
    /// above the page and the last tile the space below it, so dragging past
    /// the page edge still selects up to that edge.
    fn drag_position(
        &self,
        bounds: Bounds<Pixels>,
        position: Point<Pixels>,
    ) -> Option<Point<Pixels>> {
        let y = if position.y < bounds.top() {
            if self.top > 0.0 {
                return None;
            }
            bounds.top()
        } else if position.y >= bounds.bottom() {
            if self.bottom < 1.0 {
                return None;
            }
            bounds.bottom()
        } else {
            position.y
        };
        let x = position.x.clamp(bounds.left(), bounds.right());
        Some(point(x, y))
    }
}

/// How thick an underline is on screen, in logical pixels.
const UNDERLINE_THICKNESS: f32 = 2.0;

/// Merge an inclusive glyph range into per-line runs, keeping glyphs for which
/// `keep` holds.
fn glyph_runs(
    glyphs: &[TextGlyph],
    range: GlyphRange,
    keep: impl Fn(PageRect) -> bool,
) -> Vec<PageRect> {
    let mut runs: Vec<PageRect> = Vec::new();

    for glyph in range.glyphs(glyphs) {
        if !keep(glyph.rect) {
            continue;
        }

        let rect = glyph.rect;
        if let Some(run) = runs.last_mut() {
            let same_line =
                rect.top_left_y < run.bottom_right_y && rect.bottom_right_y > run.top_left_y;
            let gap = rect.top_left_x - run.bottom_right_x;
            // Bridge spaces inside a line, but not a column gutter.
            let bridge = run.height().max(rect.height());

            if same_line && gap <= bridge {
                *run = run.union(rect);

                continue;
            }
        }

        runs.push(rect);
    }

    runs
}

/// Paint a horizontal slice of a line run, from `from` to `to` (page
/// fractions of the height).
fn paint_run_slice(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    tile: TileSpan,
    run: PageRect,
    from: f32,
    to: f32,
    color: gpui_kit::Hsla,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let top = tile.local(from);
    let bottom = tile.local(to);
    let origin = point(
        bounds.left() + px(run.top_left_x * width),
        bounds.top() + px(top * height),
    );

    let quad_size = size(px(run.width() * width), px((bottom - top) * height));
    window.paint_quad(fill(Bounds::new(origin, quad_size), color));
}

/// Paint one inclusive glyph range, merging neighbours into line runs so the
/// highlight has no seams between glyphs.
fn paint_glyph_range(
    window: &mut Window,
    glyphs: &[TextGlyph],
    range: GlyphRange,
    tile: TileSpan,
    bounds: Bounds<Pixels>,
    color: gpui_kit::Hsla,
) {
    for run in glyph_runs(glyphs, range, |rect| {
        tile.contains((rect.top_left_y + rect.bottom_right_y) / 2.0)
    }) {
        paint_run_slice(
            window,
            bounds,
            tile,
            run,
            run.top_left_y,
            run.bottom_right_y,
            color,
        );
    }
}

/// Paint one inclusive glyph range as a line under the text.
fn paint_underline_range(
    window: &mut Window,
    glyphs: &[TextGlyph],
    range: GlyphRange,
    tile: TileSpan,
    bounds: Bounds<Pixels>,
    color: gpui_kit::Hsla,
) {
    // The thickness is fixed on screen, so convert it to page fractions for
    // this tile; a zoomed-out page draws it proportionally thicker.
    let px_per_fraction = f32::from(bounds.size.height) / tile.height();
    let thickness = UNDERLINE_THICKNESS / px_per_fraction.max(1.0);
    // Paint any line the slice overlaps: a thin underline at the very bottom
    // of a glyph would otherwise be clipped away at a tile boundary.
    for run in glyph_runs(glyphs, range, |rect| tile.intersects(rect)) {
        let top = run.bottom_right_y - thickness;
        paint_run_slice(window, bounds, tile, run, top, run.bottom_right_y, color);
    }
}

/// One search hit on a page.
#[derive(Clone, Copy)]
pub(super) struct MatchMark {
    pub(super) range: GlyphRange,
    pub(super) active: bool,
}

/// One stored annotation painted over a page tile.
#[derive(Clone, Copy)]
pub(super) struct HighlightMark {
    pub(super) range: GlyphRange,
    pub(super) color: HighlightColor,
    pub(super) style: AnnotationStyle,
}

/// Text ranges painted over a page tile: stored highlights, the user's
/// selection, and search hits.
#[derive(Clone, Default)]
pub(super) struct PageMarks {
    pub(super) highlights: Vec<HighlightMark>,
    pub(super) selection: Option<GlyphRange>,
    pub(super) matches: Vec<MatchMark>,
}

/// A rendered page with an invisible text layer: drag to select, ⌘C to copy.
pub(super) fn selectable_page(
    image: Arc<RenderImage>,
    display_width: f32,
    display_height: f32,
    glyphs: Arc<Vec<TextGlyph>>,
    marks: PageMarks,
    tile: TileSpan,
    entity: Entity<GenesisApp>,
) -> Canvas<Bounds<Pixels>> {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _prepaint, window, _cx| {
            if let Err(error) =
                window.paint_image(bounds, bounds, Corners::default(), image, 0, false)
            {
                tracing::error!(%error, "could not paint the PDF page");
            }

            // Stored annotations first, then search hits (the active one on
            // top), then the live selection.
            for mark in &marks.highlights {
                match mark.style {
                    AnnotationStyle::Highlight => paint_glyph_range(
                        window,
                        &glyphs,
                        mark.range,
                        tile,
                        bounds,
                        theme::highlight(mark.color),
                    ),
                    AnnotationStyle::Underline => paint_underline_range(
                        window,
                        &glyphs,
                        mark.range,
                        tile,
                        bounds,
                        theme::underline(mark.color),
                    ),
                }
            }

            for active in [false, true] {
                for mark in marks.matches.iter() {
                    if mark.active != active {
                        continue;
                    }

                    let color = if active {
                        theme::accent_soft(0.45)
                    } else {
                        theme::accent_soft(0.16)
                    };

                    paint_glyph_range(window, &glyphs, mark.range, tile, bounds, color);
                }
            }

            if let Some(selection) = marks.selection {
                paint_glyph_range(
                    window,
                    &glyphs,
                    selection,
                    tile,
                    bounds,
                    theme::accent_soft(0.28),
                );
            }

            if glyphs.is_empty() {
                return;
            }

            let down_entity = entity.clone();
            let down_glyphs = glyphs.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !bounds.contains(&event.position)
                {
                    return;
                }
                let index = hit_test(&down_glyphs, bounds, event.position, tile);
                down_entity.update(cx, |app, cx| app.begin_selection(index, cx));
            });

            let move_entity = entity.clone();
            let move_glyphs = glyphs.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                // Every tile registers this handler, so only the tile the
                // pointer is in may extend the selection. This is what lets
                // a drag cross tile boundaries: `hit_test` maps the point
                // to the page fraction using this tile's own span.
                let Some(position) = tile.drag_position(bounds, event.position) else {
                    return;
                };

                let selecting = move_entity.read_with(cx, |app: &GenesisApp, _| {
                    app.reader.as_ref().is_some_and(|reader| reader.selecting)
                });
                if !selecting {
                    return;
                }

                let index = hit_test(&move_glyphs, bounds, position, tile);
                move_entity.update(cx, |app, cx| app.extend_selection(index, cx));
            });

            let up_entity = entity;
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Bubble {
                    up_entity.update(cx, |app, cx| app.end_selection(cx));
                }
            });
        },
    )
    .w(px(display_width))
    .h(px(display_height))
    .cursor(CursorStyle::IBeam)
}

/// Find the glyph under a point, falling back to the closest one so dragging
/// into whitespace still extends the selection sensibly.
fn hit_test(
    glyphs: &[TextGlyph],
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
    tile: TileSpan,
) -> usize {
    if glyphs.is_empty() {
        return 0;
    }

    let width = f32::from(bounds.size.width).max(1.0);
    let height = f32::from(bounds.size.height).max(1.0);
    let x = (f32::from(position.x - bounds.left()) / width).clamp(0.0, 1.0);
    let local_y = (f32::from(position.y - bounds.top()) / height).clamp(0.0, 1.0);
    let y = tile.at(local_y);

    let mut best: Option<(usize, f32)> = None;
    for (index, glyph) in glyphs.iter().enumerate() {
        if glyph.contains(x, y) {
            let area = glyph.rect.width() * glyph.rect.height();
            if best.is_none_or(|(_, best_area)| area < best_area) {
                best = Some((index, area));
            }
        }
    }

    if let Some((index, _)) = best {
        return index;
    }

    glyphs
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            glyph_distance(a, x, y)
                .partial_cmp(&glyph_distance(b, x, y))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(index, _)| index)
        .unwrap_or(0)
}

fn glyph_distance(glyph: &TextGlyph, x: f32, y: f32) -> f32 {
    let (center_x, center_y) = glyph.center();

    let horizontal = if x < glyph.rect.top_left_x {
        glyph.rect.top_left_x - x
    } else if x > glyph.rect.bottom_right_x {
        x - glyph.rect.bottom_right_x
    } else {
        0.0
    };

    (center_y - y).abs() * 4.0 + horizontal + (center_x - x).abs() * 0.05
}

#[cfg(test)]
mod tests {
    use super::{GlyphRange, TileSpan, glyph_runs};
    use genesis_pdf::text_layer::{PageRect, TextGlyph};
    use gpui_kit::{Bounds, Pixels, point, px, size};

    fn glyph(x0: f32, x1: f32, y0: f32, y1: f32) -> TextGlyph {
        TextGlyph {
            text: "a".to_string(),
            rect: PageRect::new(x0, y0, x1, y1),
        }
    }

    /// One tile's on-screen bounds: a 300px-wide page column inset 32px.
    fn tile_bounds(top: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(32.), px(top)), size(px(300.), px(height)))
    }

    #[test]
    fn glyph_runs_join_neighbours_on_a_line_but_not_across_lines() {
        let glyphs = vec![
            glyph(0.10, 0.20, 0.10, 0.12),
            glyph(0.20, 0.30, 0.10, 0.12),
            glyph(0.10, 0.20, 0.20, 0.22),
        ];
        let runs = glyph_runs(&glyphs, GlyphRange::new(0, 2), |_| true);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0], PageRect::new(0.10, 0.10, 0.30, 0.12));
        assert_eq!(runs[1], PageRect::new(0.10, 0.20, 0.20, 0.22));
    }

    #[test]
    fn glyph_runs_bridge_spaces_but_not_column_gutters() {
        let near = vec![glyph(0.10, 0.20, 0.10, 0.12), glyph(0.22, 0.30, 0.10, 0.12)];
        assert_eq!(glyph_runs(&near, GlyphRange::new(0, 1), |_| true).len(), 1);

        let gutter = vec![glyph(0.10, 0.20, 0.10, 0.12), glyph(0.50, 0.60, 0.10, 0.12)];
        assert_eq!(
            glyph_runs(&gutter, GlyphRange::new(0, 1), |_| true).len(),
            2
        );
    }

    #[test]
    fn glyph_runs_keep_only_what_the_filter_accepts() {
        let glyphs = vec![glyph(0.10, 0.20, 0.10, 0.12), glyph(0.20, 0.30, 0.10, 0.12)];
        assert!(glyph_runs(&glyphs, GlyphRange::new(0, 1), |_| false).is_empty());
        // Only the second glyph: the first cannot bridge into it.
        let runs = glyph_runs(&glyphs, GlyphRange::new(0, 1), |rect| {
            rect.top_left_x >= 0.2
        });
        assert_eq!(runs, vec![PageRect::new(0.20, 0.10, 0.30, 0.12)]);
    }

    #[test]
    fn a_tile_keeps_runs_that_only_intersect_it() {
        let tile = TileSpan::new(0.2, 0.4);
        // The glyph's center is above the slice, but its bottom crosses in.
        let straddling = PageRect::new(0.0, 0.18, 1.0, 0.205);
        assert!(!tile.contains((straddling.top_left_y + straddling.bottom_right_y) / 2.0));
        assert!(tile.intersects(straddling));
        // A rect entirely above the slice touches neither.
        let above = PageRect::new(0.0, 0.10, 1.0, 0.19);
        assert!(!tile.intersects(above));
    }

    #[test]
    fn a_drag_pointer_belongs_to_the_tile_it_is_in() {
        // Three stacked tiles of a page: 0..0.4, 0.4..0.7, 0.7..1.0, laid
        // out on screen at 0..400, 400..700, 700..1000.
        let first = TileSpan::new(0.0, 0.4);
        let middle = TileSpan::new(0.4, 0.7);
        let last = TileSpan::new(0.7, 1.0);
        let first_bounds = tile_bounds(0.0, 400.0);
        let middle_bounds = tile_bounds(400.0, 300.0);
        let last_bounds = tile_bounds(700.0, 300.0);

        // Inside the middle tile the pointer passes through unchanged.
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(100.), px(500.))),
            Some(point(px(100.), px(500.)))
        );
        // Horizontally the pointer clamps to the page column's edges.
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(10.), px(500.))),
            Some(point(px(32.), px(500.)))
        );
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(400.), px(500.))),
            Some(point(px(332.), px(500.)))
        );

        // A pointer in another tile is not this tile's to handle...
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(100.), px(100.))),
            None
        );
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(100.), px(800.))),
            None
        );
        // ...and a shared boundary belongs to the tile below it.
        assert_eq!(
            first.drag_position(first_bounds, point(px(100.), px(400.))),
            None
        );
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(100.), px(400.))),
            Some(point(px(100.), px(400.)))
        );

        // Above the page only the first tile answers, clamped to its top.
        assert_eq!(
            first.drag_position(first_bounds, point(px(100.), px(-50.))),
            Some(point(px(100.), px(0.)))
        );
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(100.), px(-50.))),
            None
        );
        // Below the page only the last tile answers, clamped to its bottom.
        assert_eq!(
            last.drag_position(last_bounds, point(px(100.), px(1100.))),
            Some(point(px(100.), px(1000.)))
        );
        assert_eq!(
            middle.drag_position(middle_bounds, point(px(100.), px(1100.))),
            None
        );

        // A single-tile page owns the space above and below the page too.
        let whole = TileSpan::new(0.0, 1.0);
        let whole_bounds = tile_bounds(0.0, 400.0);
        assert_eq!(
            whole.drag_position(whole_bounds, point(px(100.), px(-20.))),
            Some(point(px(100.), px(0.)))
        );
        assert_eq!(
            whole.drag_position(whole_bounds, point(px(100.), px(500.))),
            Some(point(px(100.), px(400.)))
        );
    }
}
