//! Page layout, tile rendering, and resize handling for the reader.

use genesis_pdf::page_layout::{DEFAULT_ASPECT, PageLayout};
use genesis_pdf::pdf::{MAX_RENDER_WIDTH, PageTone, RenderOutcome};
use gpui_kit::{Context, Rgba, Window};

use super::{READER_MIN_WIDTH, READER_PADDING, trim_memory};
use crate::app::{GenesisApp, PageSize, ReaderState, SidebarTab, View};
use crate::theme;

/// How the reader tones rasterized pages for the active theme.
fn page_tone() -> PageTone {
    match theme::mode() {
        theme::Mode::Light => PageTone::Natural,
        theme::Mode::Dark => PageTone::Recolor {
            background: rgb8(theme::paper()),
            ink: rgb8(theme::ink()),
        },
    }
}

/// An interface color as the 8-bit RGB the PDF worker tones with.
fn rgb8(color: Rgba) -> [u8; 3] {
    [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as u8)
}

impl GenesisApp {
    /// Width of the horizontal scroll viewport that holds the page: the
    /// window viewport minus the sidebar when it is shown.
    pub(crate) fn page_viewport_width_for(viewport: f32, sidebar_width: f32) -> f32 {
        (viewport - sidebar_width).max(0.0)
    }

    /// Width available to the page column: the page scroll viewport minus
    /// the horizontal page padding, floored at [`READER_MIN_WIDTH`] so a
    /// narrow window keeps a readable page and scrolls horizontally instead
    /// of shrinking the page further.
    pub(crate) fn page_area_width_for(viewport: f32, sidebar_width: f32) -> f32 {
        (Self::page_viewport_width_for(viewport, sidebar_width) - READER_PADDING)
            .max(READER_MIN_WIDTH)
    }

    /// Whether a padded page box overflows the horizontal scroll viewport.
    ///
    /// Compare the actual rendered box against the scroll viewport (the
    /// window minus the sidebar), not `display.width` against the floored
    /// `page_area_width`: below the 384px threshold the box overflows even at
    /// fit zoom. The half-pixel tolerance keeps an exact fit from attaching a
    /// scrollbar.
    pub(crate) fn page_needs_h_scroll(page_box_width: f32, page_viewport_width: f32) -> bool {
        page_box_width > page_viewport_width + 0.5
    }

    /// Width available to the page column: the viewport minus the page
    /// padding and the sidebar when it is shown.
    pub(crate) fn page_area_width(&self, viewport: f32) -> f32 {
        Self::page_area_width_for(viewport, self.visible_sidebar_width())
    }

    /// Width of the scroll area that holds the page: the viewport minus the
    /// sidebar when it is shown. The padded page box can be wider than this
    /// on narrow windows, which is when horizontal scrolling is needed.
    pub(crate) fn page_viewport_width(&self, viewport: f32) -> f32 {
        Self::page_viewport_width_for(viewport, self.visible_sidebar_width())
    }

    /// Width of the reader sidebar when it takes space from the page column.
    fn visible_sidebar_width(&self) -> f32 {
        self.reader
            .as_ref()
            .filter(|reader| reader.show_sidebar)
            .map_or(0.0, |reader| reader.sidebar_width)
    }

    /// Re-render the open page after a theme change: rasterized tiles carry
    /// the theme's colors, so they cannot be reused across a mode switch.
    pub(crate) fn refresh_page_tone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        if reader.tone != page_tone() {
            self.request_page_render(window, cx);
        }
    }

    pub(crate) fn request_page_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let available = self.page_area_width(f32::from(window.bounds().size.width));
        let scale = window.scale_factor();
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let logical_width = available * reader.zoom;
        let render_width = (logical_width * scale)
            .round()
            .clamp(64.0, MAX_RENDER_WIDTH as f32) as u32;
        let layout = PageLayout::new(render_width, reader.page_aspect);
        reader.requested_logical_width = logical_width;
        reader.display = PageSize {
            width: logical_width,
            height: logical_width * layout.aspect(),
        };

        if reader.requested_width != render_width {
            reader.requested_width = render_width;
            reader.layout = layout;
            reader.tiles.clear();
            reader.requested_tiles.clear();
            reader.tiles.resize(layout.tile_count() as usize, None);
            reader.loading = true;
            reader.error = None;
        }
        self.request_visible_tiles(window);
        cx.notify();
    }

    /// Retry the tiles that failed for the current page.
    pub(crate) fn retry_page_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.requested_tiles.clear();
            reader.error = None;
        }
        self.request_page_render(window, cx);
    }

    /// Ask the renderer for the tiles currently on screen (plus one tile of
    /// margin), skipping ones that are already rendered or in flight.
    pub(super) fn request_visible_tiles(&mut self, window: &mut Window) {
        let (doc_id, generation, page, width, first, last, requests, tone) = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            // Tiles rasterize in the theme's colors, so a mode switch makes
            // every one of them stale.
            let tone = page_tone();
            if reader.tone != tone {
                reader.tone = tone;
                reader.tiles.iter_mut().for_each(|tile| *tile = None);
                reader.requested_tiles.clear();
            }
            let width = reader.requested_width;
            if width == 0 || reader.layout.tile_count() == 0 {
                return;
            }
            let bounds = reader.scroll_handle.bounds();
            let viewport_height = if f32::from(bounds.size.height) > 1.0 {
                f32::from(bounds.size.height)
            } else {
                f32::from(window.bounds().size.height) * 0.8
            };
            let (first, last) = visible_tile_range(reader, viewport_height);
            // In-flight requests outside the viewport may be skipped by the
            // worker without a result, so forget them here.
            reader
                .requested_tiles
                .retain(|index| *index >= first && *index <= last);
            // Drop bitmaps that scrolled far away. The renderer keeps a byte
            // budget of its own, so scrolling back stays cheap without the UI
            // holding every tile of a very tall page forever.
            for (index, slot) in reader.tiles.iter_mut().enumerate() {
                if (index as u32) < first || (index as u32) > last {
                    *slot = None;
                }
            }
            let mut requests = Vec::new();
            for index in first..=last {
                if reader
                    .tiles
                    .get(index as usize)
                    .is_some_and(|tile| tile.is_some())
                    || reader.requested_tiles.contains(&index)
                {
                    continue;
                }
                requests.push(index);
            }
            if !requests.is_empty() {
                reader.requested_tiles.extend(requests.iter().copied());
                reader.loading = true;
                reader.error = None;
            }
            (
                reader.document.id.clone(),
                reader.generation,
                reader.page,
                width,
                first,
                last,
                requests,
                tone,
            )
        };
        self.renderer
            .viewport(&doc_id, page, width, first, last, tone);
        for index in requests {
            self.renderer
                .render(&doc_id, generation, page, width, index, tone);
        }
    }

    pub(crate) fn handle_render(
        &mut self,
        outcome: RenderOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            RenderOutcome::Loaded {
                doc_id,
                generation,
                page_count,
                toc,
                aspects,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id && reader.generation == generation
                });
                if matches {
                    if let Some(reader) = self.reader.as_mut() {
                        reader.page_count = page_count;
                        if page_count > 0 {
                            reader.page = reader.page.min(page_count - 1);
                        }
                        reader.aspects = aspects;
                        reader.page_aspect = reader
                            .aspects
                            .get(reader.page as usize)
                            .copied()
                            .unwrap_or(DEFAULT_ASPECT);
                        reader.toc = toc;
                        reader.collapsed_toc.clear();
                        reader.active_toc = None;
                        if !reader.toc.is_empty() {
                            reader.show_sidebar = true;
                            reader.sidebar_tab = SidebarTab::Contents;
                        }
                        reader.requested_width = 0;
                    }
                    self.request_page_render(window, cx);
                }
            }
            RenderOutcome::Rendered {
                doc_id,
                generation,
                page,
                width,
                tone,
                tile,
                text,
                links,
                elapsed_ms,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id
                        && reader.generation == generation
                        && reader.page == page
                        && reader.requested_width == width
                        && reader.tone == tone
                });
                if matches
                    && let Some(reader) = self.reader.as_mut()
                    && let Some(slot) = reader.tiles.get_mut(tile.index as usize)
                {
                    *slot = Some(tile.image);
                    reader.text = text;
                    reader.links = links;
                    reader.requested_tiles.remove(&tile.index);
                    reader.loading = false;
                    if reader.scroll_to_bottom_pending && tile.index == 0 {
                        reader.scroll_to_bottom_pending = false;
                        reader.scroll_handle.scroll_to_bottom();
                    }
                    tracing::debug!(
                        page,
                        width,
                        tile = tile.index,
                        tiles = tile.count,
                        elapsed_ms,
                        "rendered PDF tile"
                    );
                }
                self.request_visible_tiles(window);
            }
            RenderOutcome::Searched {
                doc_id,
                generation,
                search_id,
                query,
                matches,
                next_page,
            } => {
                if let Some(page) = self
                    .apply_search_result(doc_id, generation, search_id, query, matches, next_page)
                {
                    self.jump_to_page(page, window, cx);
                }
            }
            RenderOutcome::SearchFailed {
                doc_id,
                generation,
                search_id,
                message,
            } => {
                tracing::debug!(%doc_id, generation, search_id, %message, "PDF search failed");
                // Settle the find indicator for the request that failed, so a
                // stale failure cannot stop a newer search. The reader itself
                // stays as it was: a failed search says nothing new about the
                // document or its page.
                if let Some(reader) = self.reader.as_mut()
                    && reader.document.id == doc_id
                    && reader.generation == generation
                    && let Some(find) = reader.find.as_mut()
                    && find.search_id == search_id
                {
                    find.searching = false;
                }
            }
            RenderOutcome::Failed {
                doc_id,
                generation,
                page,
                message,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id
                        && reader.generation == generation
                        && page.is_none_or(|page| reader.page == page)
                });
                if matches && let Some(reader) = self.reader.as_mut() {
                    reader.loading = false;
                    reader.error = Some(message);
                    // The failed tile stays marked as requested, so it is not
                    // retried in a loop; "Try again" clears it.
                }
            }
            RenderOutcome::Closed => {
                // The worker has dropped the document and its tiles; now
                // release whatever the allocators kept cached.
                trim_memory();
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Reader {
            return;
        }
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let available = self.page_area_width(f32::from(window.bounds().size.width));
        let logical_width = available * reader.zoom;
        let wanted = (logical_width * window.scale_factor()).round() as u32;
        if (wanted as i64 - reader.requested_width as i64).abs() > 32 {
            self.request_page_render(window, cx);
        }
    }
}

fn visible_tile_range(reader: &ReaderState, viewport_height: f32) -> (u32, u32) {
    tile_range_for(
        &reader.layout,
        reader.display.height,
        (-f32::from(reader.scroll_handle.offset().y)).max(0.0),
        viewport_height,
    )
}

fn tile_range_for(
    layout: &PageLayout,
    display_height: f32,
    offset: f32,
    viewport_height: f32,
) -> (u32, u32) {
    let tile_count = layout.tile_count();
    if tile_count == 0 {
        return (0, 0);
    }
    let total = display_height.max(1.0);
    // The page column sits inside the scroll area's 36px vertical padding.
    let top = (offset - 36.0).max(0.0);
    let bottom = (top + viewport_height.max(1.0)).min(total);
    let mut first = None;
    let mut last = 0;
    for index in 0..tile_count {
        let Some(span) = layout.tile(index) else {
            continue;
        };
        let tile_top = span.top * total;
        let tile_bottom = span.bottom * total;
        if tile_bottom > top && tile_top < bottom {
            first.get_or_insert(index);
            last = index;
        }
    }
    let Some(first) = first else {
        return (0, tile_count.saturating_sub(1).min(1));
    };
    // No extra margin: a tile is expensive to rasterize and big to keep, so
    // only the ones actually on screen are requested and retained.
    (first.min(tile_count - 1), last.min(tile_count - 1))
}

#[cfg(test)]
mod tests {
    use super::tile_range_for;
    use genesis_pdf::page_layout::PageLayout;

    #[test]
    fn visible_tile_range_follows_the_scroll_offset() {
        // A 3200px-wide page 15 times taller than wide, split into tiles
        // bounded by the bitmap budget.
        let layout = PageLayout::new(3200, 15.0);
        assert_eq!(layout.tile_count(), 37);

        // At the top, tiles 0 through 7 are visible.
        assert_eq!(tile_range_for(&layout, 1000.0, 0.0, 200.0), (0, 7));
        // Partway down, the tiles around that window are visible.
        assert_eq!(tile_range_for(&layout, 1000.0, 536.0, 200.0), (18, 25));
        // Beyond the end, fall back to the first tiles.
        assert_eq!(tile_range_for(&layout, 1000.0, 5000.0, 200.0), (0, 1));
        assert_eq!(
            tile_range_for(&PageLayout::new(3200, 1.32), 1000.0, 0.0, 200.0),
            (0, 0)
        );
    }
}
