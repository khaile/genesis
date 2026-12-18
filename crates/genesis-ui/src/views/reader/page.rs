//! The rendered page and its invisible text layer.

use std::sync::Arc;

use gpui_kit::{
    Bounds, Canvas, Corners, CursorStyle, DispatchPhase, Entity, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Window, canvas, fill, point,
    prelude::*, px, size,
};

use genesis_pdf::text_layer::TextGlyph;

use crate::{app::GenesisApp, theme};

/// Paint one inclusive glyph range, merging neighbours into line runs so the
/// highlight has no seams between glyphs.
#[allow(clippy::too_many_arguments)]
fn paint_glyph_range(
    window: &mut Window,
    glyphs: &[TextGlyph],
    (start, end): (usize, usize),
    (tile_top, tile_bottom): (f32, f32),
    span: f32,
    bounds: Bounds<Pixels>,
    color: gpui_kit::Hsla,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let mut runs: Vec<[f32; 4]> = Vec::new();
    for glyph in glyphs.iter().take(end + 1).skip(start) {
        let center = (glyph.rect[1] + glyph.rect[3]) / 2.0;
        if center < tile_top || center >= tile_bottom {
            continue;
        }
        let [x0, y0, x1, y1] = glyph.rect;
        if let Some(run) = runs.last_mut() {
            let same_line = y0 < run[3] && y1 > run[1];
            let gap = x0 - run[2];
            // Bridge spaces inside a line, but not a column gutter.
            let bridge = (run[3] - run[1]).max(y1 - y0);
            if same_line && gap <= bridge {
                run[0] = run[0].min(x0);
                run[1] = run[1].min(y0);
                run[2] = run[2].max(x1);
                run[3] = run[3].max(y1);
                continue;
            }
        }
        runs.push([x0, y0, x1, y1]);
    }
    for [x0, y0, x1, y1] in runs {
        let top = (y0 - tile_top) / span;
        let bottom = (y1 - tile_top) / span;
        let origin = point(
            bounds.left() + px(x0 * width),
            bounds.top() + px(top * height),
        );
        let quad_size = size(px((x1 - x0) * width), px((bottom - top) * height));
        window.paint_quad(fill(Bounds::new(origin, quad_size), color));
    }
}

/// Text ranges painted over a page tile: the user's selection and search hits.
#[derive(Clone, Default)]
pub(super) struct PageMarks {
    pub(super) selection: Option<(usize, usize)>,
    /// Inclusive glyph ranges, with whether each match is the active one.
    pub(super) matches: Vec<(usize, usize, bool)>,
}

/// A rendered page with an invisible text layer: drag to select, ⌘C to copy.
pub(super) fn selectable_page(
    image: Arc<RenderImage>,
    display_width: f32,
    display_height: f32,
    glyphs: Arc<Vec<TextGlyph>>,
    marks: PageMarks,
    (tile_top, tile_bottom): (f32, f32),
    entity: Entity<GenesisApp>,
) -> Canvas<Bounds<Pixels>> {
    let span = (tile_bottom - tile_top).max(f32::EPSILON);
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _prepaint, window, _cx| {
            if let Err(error) =
                window.paint_image(bounds, bounds, Corners::default(), image, 0, false)
            {
                tracing::error!(%error, "could not paint the PDF page");
            }

            // Search hits first, the active one on top, then the selection.
            for active in [false, true] {
                for (start, end, is_active) in marks.matches.iter() {
                    if *is_active != active {
                        continue;
                    }
                    let color = if active {
                        theme::accent_soft(0.45)
                    } else {
                        theme::accent_soft(0.16)
                    };
                    paint_glyph_range(
                        window,
                        &glyphs,
                        (*start, *end),
                        (tile_top, tile_bottom),
                        span,
                        bounds,
                        color,
                    );
                }
            }
            if let Some(selection) = marks.selection {
                paint_glyph_range(
                    window,
                    &glyphs,
                    selection,
                    (tile_top, tile_bottom),
                    span,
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
                let index = hit_test(&down_glyphs, bounds, event.position, tile_top, span);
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
                                let center = (glyph.rect[1] + glyph.rect[3]) / 2.0;
                                center >= tile_top && center < tile_bottom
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
                let index = hit_test(&move_glyphs, bounds, position, tile_top, span);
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
    tile_top: f32,
    span: f32,
) -> usize {
    if glyphs.is_empty() {
        return 0;
    }
    let width = f32::from(bounds.size.width).max(1.0);
    let height = f32::from(bounds.size.height).max(1.0);
    let x = (f32::from(position.x - bounds.left()) / width).clamp(0.0, 1.0);
    let local_y = (f32::from(position.y - bounds.top()) / height).clamp(0.0, 1.0);
    let y = tile_top + local_y * span;

    let mut best: Option<(usize, f32)> = None;
    for (index, glyph) in glyphs.iter().enumerate() {
        if glyph.contains(x, y) {
            let area = (glyph.rect[2] - glyph.rect[0]) * (glyph.rect[3] - glyph.rect[1]);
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
    let horizontal = if x < glyph.rect[0] {
        glyph.rect[0] - x
    } else if x > glyph.rect[2] {
        x - glyph.rect[2]
    } else {
        0.0
    };
    (center_y - y).abs() * 4.0 + horizontal + (center_x - x).abs() * 0.05
}
