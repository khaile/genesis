//! The rendered page and its invisible text layer.

use std::sync::Arc;

use gpui_kit::{
    Bounds, Canvas, Corners, CursorStyle, DispatchPhase, Entity, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Window, canvas, fill, point,
    prelude::*, px, size,
};

use genesis_core::db::HighlightColor;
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

    /// How many glyphs the range covers.
    pub(super) fn len(&self) -> usize {
        self.end.saturating_sub(self.start) + 1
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

    /// Where a page fraction sits in the slice: 0 at its top, 1 at its bottom.
    fn local(&self, y: f32) -> f32 {
        (y - self.top) / self.height()
    }

    /// The page fraction at a position in the slice, the inverse of `local`.
    fn at(&self, local: f32) -> f32 {
        self.top + local * self.height()
    }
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
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let mut runs: Vec<PageRect> = Vec::new();

    for glyph in range.glyphs(glyphs) {
        let center = (glyph.rect.top_left_y + glyph.rect.bottom_right_y) / 2.0;
        if !tile.contains(center) {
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

    for run in runs {
        let top = tile.local(run.top_left_y);
        let bottom = tile.local(run.bottom_right_y);
        let origin = point(
            bounds.left() + px(run.top_left_x * width),
            bounds.top() + px(top * height),
        );

        let quad_size = size(px(run.width() * width), px((bottom - top) * height));
        window.paint_quad(fill(Bounds::new(origin, quad_size), color));
    }
}

/// One search hit on a page.
#[derive(Clone, Copy)]
pub(super) struct MatchMark {
    pub(super) range: GlyphRange,
    pub(super) active: bool,
}

/// One stored highlight painted over a page tile.
#[derive(Clone, Copy)]
pub(super) struct HighlightMark {
    pub(super) range: GlyphRange,
    pub(super) color: HighlightColor,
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

            // Stored highlights first, then search hits (the active one on
            // top), then the live selection.
            for mark in &marks.highlights {
                paint_glyph_range(
                    window,
                    &glyphs,
                    mark.range,
                    tile,
                    bounds,
                    theme::highlight(mark.color),
                );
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
                // Every tile registers this handler, so only the tile that
                // owns the selection anchor may extend it.
                let anchor_here = move_entity.read_with(cx, |app: &GenesisApp, _| {
                    let Some(reader) = app.reader.as_ref() else {
                        return false;
                    };
                    reader.selecting
                        && reader.selection.is_some_and(|selection| {
                            move_glyphs.get(selection.anchor).is_none_or(|glyph| {
                                let center =
                                    (glyph.rect.top_left_y + glyph.rect.bottom_right_y) / 2.0;
                                tile.contains(center)
                            })
                        })
                });

                if !anchor_here {
                    return;
                }

                let position = point(
                    event.position.x.clamp(bounds.left(), bounds.right()),
                    event.position.y.clamp(bounds.top(), bounds.bottom()),
                );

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
