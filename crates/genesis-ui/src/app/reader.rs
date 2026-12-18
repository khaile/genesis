//! Reader state transitions: page layout, rendering, selection, find, and the sidebar.

use super::{
    ExplainState, ExplainStatus, FindState, GenesisApp, MAX_ZOOM, MIN_ZOOM, PageSize,
    READER_MIN_WIDTH, READER_PADDING, ReaderState, SIDEBAR_WIDTH, Selection, SidebarTab,
    StatusKind, View, clamp_sidebar_width,
};
use crate::fonts::FontConfig;
use genesis_core::db::Document;
use genesis_core::llm::{ExplainRequest, LlmConfig, explain};
use genesis_pdf::page_layout::{DEFAULT_ASPECT, PageLayout};
use genesis_pdf::pdf::{MAX_RENDER_WIDTH, RenderOutcome, SearchMatch};
use genesis_pdf::text_flow::TextFlow;
use genesis_pdf::text_layer::PageRect;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    ClickEvent, ClipboardItem, Context, ScrollDelta, ScrollEvent, ScrollHandle, Window,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::Focusable as _;
use gpui_kit::prelude::*;
use rust_i18n::t;

impl GenesisApp {
    pub(crate) fn open_document(
        &mut self,
        document: Document,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = PathBuf::from(&document.local_path);
        if !path.exists() {
            self.set_status(
                t!("status.file_missing", path = document.local_path.clone()),
                StatusKind::Error,
                cx,
            );
            return;
        }
        let reading = self.library.reading_state(&document.id).unwrap_or_default();
        let page_count = document.page_count.unwrap_or(0);
        let page = if page_count > 0 {
            reading.page.min(page_count.saturating_sub(1))
        } else {
            reading.page
        };
        let _ = self.library.touch_opened(&document.id);
        let bookmarks = self.library.bookmarks(&document.id).unwrap_or_default();
        self.generation += 1;
        let generation = self.generation;
        self.renderer.open(&document.id, path, generation);
        self.reader = Some(ReaderState {
            document,
            page,
            page_count,
            zoom: reading.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
            generation,
            tiles: Vec::new(),
            layout: PageLayout::default(),
            requested_tiles: HashSet::new(),
            aspects: Vec::new(),
            page_aspect: DEFAULT_ASPECT,
            display: PageSize::default(),
            requested_width: 0,
            requested_logical_width: 0.0,
            loading: true,
            error: None,
            bookmarks,
            toc: Vec::new(),
            collapsed_toc: HashSet::new(),
            active_toc: None,
            scroll_handle: ScrollHandle::new(),
            last_scroll_turn: None,
            last_scroll_event: None,
            scroll_to_bottom_pending: false,
            last_turn_direction: 0,
            text: Arc::new(Vec::new()),
            selection: None,
            selecting: false,
            explain: None,
            sidebar_tab: SidebarTab::Contents,
            show_sidebar: false,
            sidebar_width: SIDEBAR_WIDTH,
            find: None,
        });
        self.view = View::Reader;
        self.persist_progress();
        self.reader_focus(window, cx);
        cx.notify();
    }

    fn reader_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    /// Width available to the page column: the viewport minus the page
    /// padding and the sidebar when it is shown.
    pub(crate) fn page_area_width(&self, viewport: f32) -> f32 {
        let sidebar_width = self
            .reader
            .as_ref()
            .filter(|reader| reader.show_sidebar)
            .map_or(0.0, |reader| reader.sidebar_width);
        (viewport - READER_PADDING - sidebar_width).max(READER_MIN_WIDTH)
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
    fn request_visible_tiles(&mut self, window: &mut Window) {
        let (doc_id, generation, page, width, first, last, requests) = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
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
            )
        };
        self.renderer.viewport(&doc_id, page, width, first, last);
        for index in requests {
            self.renderer
                .render(&doc_id, generation, page, width, index);
        }
    }

    pub(super) fn handle_render(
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
                tile,
                text,
                elapsed_ms,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id
                        && reader.generation == generation
                        && reader.page == page
                        && reader.requested_width == width
                });
                if matches
                    && let Some(reader) = self.reader.as_mut()
                    && let Some(slot) = reader.tiles.get_mut(tile.index as usize)
                {
                    *slot = Some(tile.image);
                    reader.text = text;
                    reader.requested_tiles.remove(&tile.index);
                    reader.loading = false;
                    if reader.scroll_to_bottom_pending && tile.index == 0 {
                        reader.scroll_to_bottom_pending = false;
                        reader.scroll_handle.scroll_to_bottom();
                    }
                    tracing::debug!(page, width, elapsed_ms, "rendered PDF tile");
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
        }
        cx.notify();
    }

    pub(super) fn handle_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Move to `page` (clamped to the document) and reset per-page state,
    /// unless it is the page already shown. `scroll_to_bottom` decides where
    /// the new page starts.
    fn set_page(&mut self, page: u32, scroll_to_bottom: bool) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.active_toc = None;
        let next = page.min(reader.page_count.saturating_sub(1));
        if next == reader.page {
            return;
        }
        reader.page = next;
        reader.page_aspect = reader
            .aspects
            .get(next as usize)
            .copied()
            .unwrap_or(reader.page_aspect);
        reader.text = Arc::new(Vec::new());
        reader.selection = None;
        reader.requested_width = 0;
        reader.loading = true;
        reader.scroll_handle = ScrollHandle::new();
        reader.scroll_to_bottom_pending = scroll_to_bottom;
    }

    /// Render the neighbouring pages while the reader is idle, so turning a
    /// page usually costs only a channel round-trip.
    pub(crate) fn change_page(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next) = self.reader.as_ref().map(|reader| {
            let max = reader.page_count.saturating_sub(1);
            (reader.page as i64 + delta).clamp(0, max as i64) as u32
        }) else {
            return;
        };
        self.set_page(next, delta < 0);
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    pub(crate) fn jump_to_page(&mut self, page: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.reader.is_none() {
            return;
        }
        self.set_page(page, false);
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Jump to the page of a contents entry and keep that entry highlighted,
    /// even when other entries start on the same page.
    pub(crate) fn jump_to_toc_entry(
        &mut self,
        index: usize,
        page: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_to_page(page, window, cx);
        if let Some(reader) = self.reader.as_mut() {
            reader.active_toc = Some(index);
        }
        cx.notify();
    }

    pub(crate) fn change_zoom(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let next = (reader.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (next - reader.zoom).abs() < f32::EPSILON {
            return;
        }
        reader.zoom = next;
        reader.requested_width = 0;
        reader.loading = true;
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Fit the page to the available width. `zoom` is a multiplier of that
    /// width, so one is exactly fit-to-width.
    pub(crate) fn reset_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.zoom = 1.0;
        reader.requested_width = 0;
        reader.loading = true;
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    pub(crate) fn persist_progress(&mut self) {
        if let Some(reader) = &self.reader {
            let _ = self
                .library
                .save_reading_state(&reader.document.id, reader.page, reader.zoom);
        }
    }

    pub(crate) fn back_to_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Leaving Settings without saving drops any font preview.
        if self.settings.is_some() {
            let saved = FontConfig::load(&self.prefs).unwrap_or_default();
            if saved != self.font {
                self.font = saved;
                self.apply_font(cx);
            }
        }
        let from_reader = self.view == View::Reader;
        self.persist_progress();
        self.view = View::Library;
        self.reader = None;
        // Drop any queued page rasterization for the document being closed.
        self.renderer.viewport("", 0, 0, 1, 0);
        self.settings = None;
        if from_reader {
            self.library_view.reload_at_first_page();
        } else {
            self.reload_library();
        }
        self.reader_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn begin_selection(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.selection = Some(Selection {
                anchor: index,
                head: index,
            });
            reader.selecting = true;
        }
        cx.notify();
    }

    pub(crate) fn extend_selection(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut()
            && reader.selecting
            && let Some(selection) = reader.selection.as_mut()
            && selection.head != index
        {
            selection.head = index;
            cx.notify();
        }
    }

    pub(crate) fn end_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut()
            && reader.selecting
        {
            reader.selecting = false;
            cx.notify();
        }
    }

    pub(crate) fn on_copy_popup_click(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_selection(cx);
        // The popup exists for this selection, so dismiss both together.
        if let Some(reader) = self.reader.as_mut() {
            reader.selection = None;
            reader.selecting = false;
        }
        cx.notify();
    }

    pub(crate) fn on_explain_popup_click(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.explain_selection(cx);
    }

    /// Send the selected passage to the local model and show the answer in a
    /// card next to it.
    pub(crate) fn explain_selection(&mut self, cx: &mut Context<Self>) {
        let Some((text, anchor, page, page_text)) = self.reader.as_ref().and_then(|reader| {
            let selection = reader.selection?;
            let (start, end) = selection.range();
            let text = TextFlow::new(&reader.text).text(start, end);
            if text.trim().is_empty() {
                return None;
            }
            let glyph = reader.text.get(selection.head)?;
            Some((text, glyph.rect, reader.page, reader_page_text(reader)))
        }) else {
            return;
        };
        self.start_explanation(text, anchor, page, page_text, cx);
    }

    /// Ask the model again for the passage already in the card.
    pub(crate) fn retry_explanation(&mut self, cx: &mut Context<Self>) {
        let Some((text, anchor, page, page_text)) = self.reader.as_ref().and_then(|reader| {
            let explain = reader.explain.as_ref()?;
            Some((
                explain.text.clone(),
                explain.anchor,
                explain.page,
                reader_page_text(reader),
            ))
        }) else {
            return;
        };
        self.start_explanation(text, anchor, page, page_text, cx);
    }

    fn start_explanation(
        &mut self,
        text: String,
        anchor: PageRect,
        page: u32,
        page_text: String,
        cx: &mut Context<Self>,
    ) {
        let config = LlmConfig::load(&self.prefs).unwrap_or_default();
        if !config.is_configured() {
            self.set_status(t!("reader.explain_not_configured"), StatusKind::Error, cx);
            return;
        }
        let Some(document_title) = self
            .reader
            .as_ref()
            .map(|reader| reader.document.title.clone())
        else {
            return;
        };
        self.explain_sequence += 1;
        let request_id = self.explain_sequence;
        if let Some(reader) = self.reader.as_mut() {
            reader.explain = Some(ExplainState {
                text: text.clone(),
                page,
                anchor,
                request_id,
                status: ExplainStatus::Loading,
            });
            // The explanation card replaces the selection popup.
            reader.selection = None;
            reader.selecting = false;
        }

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    explain(
                        &config,
                        ExplainRequest {
                            document_title: &document_title,
                            passage: &text,
                            page_text: &page_text,
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(explain) = app
                    .reader
                    .as_mut()
                    .and_then(|reader| reader.explain.as_mut())
                    .filter(|explain| explain.request_id == request_id)
                else {
                    return;
                };
                explain.status = match result {
                    Ok(answer) => ExplainStatus::Done(answer),
                    Err(error) => ExplainStatus::Error(format!("{error:#}")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Drop the explanation card.
    pub(crate) fn clear_explanation(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.explain = None;
        }
        cx.notify();
    }

    /// Show the find bar and focus its input.
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.find.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(t!("reader.find_placeholder")));
            cx.subscribe_in(
                &input,
                window,
                |this, _input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.on_find_query_changed(cx),
                    InputEvent::PressEnter { shift, .. } => {
                        this.step_match(if *shift { -1 } else { 1 }, window, cx);
                    }
                    _ => {}
                },
            )
            .detach();
            reader.find = Some(FindState {
                input: input.clone(),
                query: String::new(),
                matches: Vec::new(),
                current: None,
                search_id: 0,
                searching: false,
            });
        }
        if let Some(find) = reader.find.as_ref() {
            find.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_find(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.find = None;
        }
        cx.notify();
    }

    fn on_find_query_changed(&mut self, cx: &mut Context<Self>) {
        let request = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let Some(find) = reader.find.as_mut() else {
                return;
            };
            let query = find.input.read(cx).value().trim().to_string();
            if query == find.query {
                return;
            }
            find.query = query;
            find.matches.clear();
            find.current = None;
            find.search_id += 1;
            find.searching = !find.query.is_empty();
            if find.searching {
                Some((
                    reader.document.id.clone(),
                    reader.generation,
                    find.search_id,
                    find.query.clone(),
                ))
            } else {
                None
            }
        };
        if let Some((doc_id, generation, search_id, query)) = request {
            self.renderer
                .search(&doc_id, generation, search_id, query, 0);
        }
        cx.notify();
    }

    /// Move to the next (or previous) match, wrapping around.
    pub(crate) fn step_match(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let Some(find) = reader.find.as_mut() else {
                return;
            };
            if find.matches.is_empty() {
                return;
            }
            let count = find.matches.len() as isize;
            let current = find.current.unwrap_or(0) as isize;
            let next = (current + delta).rem_euclid(count) as usize;
            find.current = Some(next);
            find.matches[next].page
        };
        self.jump_to_page(target, window, cx);
    }

    /// Apply one chunk of search results. Returns a page to jump to and, while
    /// more pages remain, the continuation request.
    fn apply_search_result(
        &mut self,
        doc_id: String,
        generation: u64,
        search_id: u64,
        query: String,
        matches: Vec<SearchMatch>,
        next_page: Option<u32>,
    ) -> Option<u32> {
        let (request, jump) = {
            let reader = self.reader.as_mut()?;
            if reader.document.id != doc_id || reader.generation != generation {
                return None;
            }
            let find = reader.find.as_mut()?;
            if find.search_id != search_id || find.query != query {
                return None;
            }
            let first_result = find.matches.is_empty();
            find.matches.extend(matches);
            find.searching = next_page.is_some();
            let jump = first_result
                .then(|| find.matches.first().map(|m| m.page))
                .flatten();
            if jump.is_some() {
                find.current = Some(0);
            }
            let request = next_page.map(|from| {
                (
                    reader.document.id.clone(),
                    reader.generation,
                    find.search_id,
                    find.query.clone(),
                    from,
                )
            });
            (request, jump)
        };
        if let Some((doc_id, generation, search_id, query, from)) = request {
            self.renderer
                .search(&doc_id, generation, search_id, query, from);
        }
        jump
    }

    pub(crate) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let copied = {
            let Some(reader) = self.reader.as_ref() else {
                return;
            };
            let Some(selection) = reader.selection else {
                return;
            };
            let (start, end) = selection.range();
            TextFlow::new(&reader.text).text(start, end)
        };
        if copied.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        self.set_status(
            t!("status.copied", count = copied.chars().count()),
            StatusKind::Success,
            cx,
        );
    }

    /// Turn pages when a scroll gesture reaches the edge of the current page.
    pub(crate) fn handle_scroll(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let now = Instant::now();
            let since_event = reader
                .last_scroll_event
                .replace(now)
                .map(|event| now.duration_since(event));
            let since_turn = reader.last_scroll_turn.map(|last| now.duration_since(last));
            let (delta_y, discrete) = match event.delta {
                ScrollDelta::Pixels(point) => (f32::from(point.y), false),
                ScrollDelta::Lines(point) => (point.y * 40.0, true),
            };
            let turn = decide_scroll_turn(ScrollTurnInput {
                delta_y,
                offset: f32::from(reader.scroll_handle.offset().y),
                max: f32::from(reader.scroll_handle.max_offset().y),
                since_event,
                since_turn,
                last_direction: reader.last_turn_direction,
                discrete,
            });
            if let Some(direction) = turn {
                reader.last_scroll_turn = Some(now);
                reader.last_turn_direction = direction;
            }
            tracing::trace!(delta_y, ?turn, "scroll");
            turn
        };
        if let Some(delta) = turn {
            self.change_page(delta, window, cx);
        }
        self.request_visible_tiles(window);
    }

    pub(crate) fn toggle_sidebar(
        &mut self,
        tab: SidebarTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.show_sidebar && reader.sidebar_tab == tab {
            reader.show_sidebar = false;
        } else {
            reader.show_sidebar = true;
            reader.sidebar_tab = tab;
        }
        reader.requested_width = 0;
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Resize the sidebar as its edge is dragged to window x-coordinate `x`.
    pub(crate) fn resize_sidebar(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        let viewport = f32::from(window.bounds().size.width);
        let width = clamp_sidebar_width(x, viewport);
        {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            if (reader.sidebar_width - width).abs() < 0.5 {
                return;
            }
            reader.sidebar_width = width;
        }
        // Only re-render the page once the width has moved enough to matter;
        // the sidebar itself follows the pointer on every frame.
        self.handle_resize(window, cx);
        cx.notify();
    }

    pub(crate) fn switch_sidebar_tab(
        &mut self,
        tab: SidebarTab,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.sidebar_tab != tab {
            reader.sidebar_tab = tab;
            reader.show_sidebar = true;
            cx.notify();
        }
    }

    pub(crate) fn toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let document_id = reader.document.id.clone();
        let page = reader.page;
        match self.library.toggle_bookmark(&document_id, page) {
            Ok(true) => self.set_status(
                t!("status.bookmarked", page = page + 1),
                StatusKind::Success,
                cx,
            ),
            Ok(false) => self.set_status(
                t!("status.bookmark_removed", page = page + 1),
                StatusKind::Info,
                cx,
            ),
            Err(error) => self.set_status(
                t!("status.bookmark_update_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            ),
        }
        self.reload_bookmarks();
    }

    pub(crate) fn remove_bookmark(&mut self, page: u32, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let document_id = reader.document.id.clone();
        if let Err(error) = self.library.remove_bookmark(&document_id, page) {
            self.set_status(
                t!("status.bookmark_remove_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            );
            return;
        }
        self.reload_bookmarks();
    }

    fn reload_bookmarks(&mut self) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.bookmarks = self
            .library
            .bookmarks(&reader.document.id)
            .unwrap_or_default();
    }
}

/// The whole page's text in reading order, for the model's context.
fn reader_page_text(reader: &ReaderState) -> String {
    if reader.text.is_empty() {
        return String::new();
    }
    TextFlow::new(&reader.text).text(0, reader.text.len() - 1)
}

/// One scroll event, reduced to what decides a page turn.
#[derive(Clone, Copy, Debug)]
struct ScrollTurnInput {
    /// Vertical delta in pixels; negative scrolls down the page.
    delta_y: f32,
    /// Current scroll offset (negative once scrolled down).
    offset: f32,
    /// Largest offset the page allows.
    max: f32,
    /// Time since the previous scroll event.
    since_event: Option<Duration>,
    /// Time since the last page turn.
    since_turn: Option<Duration>,
    /// Direction of the last page turn: 1 forward, -1 backward, 0 none.
    last_direction: i64,
    /// A wheel notch (line delta) rather than a continuous scroll.
    discrete: bool,
}

/// How long a wheel notch is debounced for, in case one notch arrives as
/// several events.
const WHEEL_DEBOUNCE: Duration = Duration::from_millis(50);
/// A continuous scroll must pause this long after a turn before a short page
/// turns again.
const TURN_PAUSE: Duration = Duration::from_millis(120);
/// A continuous scroll ignores turns for this long after one.
const TURN_COOLDOWN: Duration = Duration::from_millis(80);
/// Scroll room a page needs before traversing it re-arms the next turn.
const REARM_SCROLL_ROOM: f32 = 96.0;

/// Decide whether this scroll event turns a page, and which way.
///
/// A turn is followed by the edge of the new page, so one gesture must not
/// flip several pages: after the first turn, a continuous scroll (trackpad
/// momentum) waits until the new page is traversed or the gesture pauses. A
/// wheel notch is a separate impulse, so it turns again right away.
fn decide_scroll_turn(input: ScrollTurnInput) -> Option<i64> {
    if input.delta_y == 0.0 {
        return None;
    }
    // Judge the edge the scroll is heading for, so the page turns on the
    // event that reaches it rather than one event later.
    let projected = (input.offset + input.delta_y).clamp(-input.max, 0.0);
    let wants = if input.delta_y < 0.0 && projected <= -input.max + 1.0 {
        1
    } else if input.delta_y > 0.0 && projected >= -1.0 {
        -1
    } else {
        return None;
    };
    let continuing = wants == input.last_direction;
    if input.discrete {
        return (!continuing || input.since_turn.is_none_or(|since| since >= WHEEL_DEBOUNCE))
            .then_some(wants);
    }
    let paused = input.since_event.is_none_or(|since| since >= TURN_PAUSE);
    let left_edge = !continuing
        || paused
        || match wants {
            // Only a page with real room to scroll can re-arm by being
            // traversed; a short page needs the gesture to pause.
            1 => input.max > REARM_SCROLL_ROOM && input.offset < -48.0,
            -1 => input.max > REARM_SCROLL_ROOM && input.offset > -input.max + 48.0,
            _ => true,
        };
    let cooling_down = continuing && input.since_turn.is_some_and(|since| since < TURN_COOLDOWN);
    (left_edge && !cooling_down).then_some(wants)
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
    use super::{ScrollTurnInput, decide_scroll_turn, tile_range_for};
    use genesis_pdf::page_layout::PageLayout;
    use std::time::Duration;

    fn turn_input() -> ScrollTurnInput {
        ScrollTurnInput {
            delta_y: -40.0,
            offset: 0.0,
            max: 0.0,
            since_event: None,
            since_turn: None,
            last_direction: 0,
            discrete: false,
        }
    }

    #[test]
    fn a_scroll_inside_the_page_does_not_turn() {
        let input = ScrollTurnInput {
            offset: -100.0,
            max: 400.0,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), None);
    }

    #[test]
    fn a_wheel_notch_turns_one_page_at_a_time() {
        let mut input = ScrollTurnInput {
            discrete: true,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), Some(1));
        // One notch split into several events is debounced.
        input.last_direction = 1;
        input.since_turn = Some(Duration::from_millis(10));
        assert_eq!(decide_scroll_turn(input), None);
        // The next notch turns again.
        input.since_turn = Some(Duration::from_millis(60));
        assert_eq!(decide_scroll_turn(input), Some(1));
    }

    #[test]
    fn trackpad_momentum_cannot_skip_pages() {
        let mut input = turn_input();
        assert_eq!(decide_scroll_turn(input), Some(1));
        // Continuous momentum at the top of the next page stays latched.
        input.last_direction = 1;
        input.since_event = Some(Duration::from_millis(16));
        input.since_turn = Some(Duration::from_millis(16));
        assert_eq!(decide_scroll_turn(input), None);
        // Once the gesture pauses, the next page can turn again.
        input.since_event = Some(Duration::from_millis(150));
        input.since_turn = Some(Duration::from_millis(150));
        assert_eq!(decide_scroll_turn(input), Some(1));
    }

    #[test]
    fn reaching_the_bottom_of_a_long_page_re_arms_the_turn() {
        let mut input = ScrollTurnInput {
            offset: -400.0,
            max: 400.0,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), Some(1));
        // Right after the turn the cooldown still holds.
        input.last_direction = 1;
        input.since_event = Some(Duration::from_millis(16));
        input.since_turn = Some(Duration::from_millis(16));
        assert_eq!(decide_scroll_turn(input), None);
        // Traversing the new page re-arms without waiting for a pause.
        input.since_turn = Some(Duration::from_millis(500));
        assert_eq!(decide_scroll_turn(input), Some(1));
    }

    #[test]
    fn scrolling_up_at_the_top_turns_back() {
        let input = ScrollTurnInput {
            delta_y: 40.0,
            max: 400.0,
            ..turn_input()
        };
        assert_eq!(decide_scroll_turn(input), Some(-1));
    }

    #[test]
    fn visible_tile_range_follows_the_scroll_offset() {
        // Ten equal tiles: a 3200px-wide page fifteen times taller than wide.
        let layout = PageLayout::new(3200, 15.0);
        assert_eq!(layout.tile_count(), 10);

        // At the top, tiles 0 and 1 are visible.
        assert_eq!(tile_range_for(&layout, 1000.0, 0.0, 200.0), (0, 1));
        // Halfway down, tiles 5 and 6 are visible.
        assert_eq!(tile_range_for(&layout, 1000.0, 536.0, 200.0), (5, 6));
        // Beyond the end, fall back to the first tiles.
        assert_eq!(tile_range_for(&layout, 1000.0, 5000.0, 200.0), (0, 1));
        assert_eq!(
            tile_range_for(&PageLayout::new(3200, 1.32), 1000.0, 0.0, 200.0),
            (0, 0)
        );
    }
}
