//! Reader state transitions.
//!
//! The reader is split by concern: document lifecycle here, with rendering,
//! navigation, selection, explanations, find, and the sidebar in submodules.

mod explain;
mod find;
mod navigation;
mod rendering;
mod selection;
mod sidebar;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use genesis_core::db::Document;
use genesis_pdf::page_layout::{DEFAULT_ASPECT, PageLayout};
use gpui_kit::{Context, ScrollHandle, Window};
use rust_i18n::t;

use crate::appearance::ThemePreference;
use crate::fonts::FontConfig;
use crate::theme;

use super::{GenesisApp, PageSize, ReaderState, SidebarTab, StatusKind, View};

/// Default width of the reader's contents/bookmarks sidebar.
pub(crate) const SIDEBAR_WIDTH: f32 = 288.0;

/// Narrowest the reader's sidebar can be dragged to.
pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 180.0;

/// Keep the reading area at least this wide when the sidebar is dragged out.
const READER_MIN_WIDTH: f32 = 320.0;

/// Horizontal padding of the reader's page area (32px on each side).
pub(crate) const READER_PADDING: f32 = 64.0;

/// Zoom bounds, as a multiplier of the reading area's width.
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 4.0;

/// Clamp a dragged sidebar edge at window x-coordinate `x` to sensible bounds.
fn clamp_sidebar_width(x: f32, viewport: f32) -> f32 {
    let max = (viewport - READER_PADDING - READER_MIN_WIDTH).max(SIDEBAR_MIN_WIDTH);
    x.clamp(SIDEBAR_MIN_WIDTH, max)
}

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

    pub(crate) fn persist_progress(&mut self) {
        if let Some(reader) = &self.reader {
            let _ = self
                .library
                .save_reading_state(&reader.document.id, reader.page, reader.zoom);
        }
    }

    pub(crate) fn back_to_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Leaving Settings without saving drops any font or theme preview.
        if self.settings.is_some() {
            let saved = FontConfig::load(&self.prefs).unwrap_or_default();
            if saved != self.font {
                self.font = saved;
                self.apply_font(cx);
            }
            let saved_theme = ThemePreference::load(&self.prefs);
            if saved_theme != self.theme_preference {
                self.theme_preference = saved_theme;
                theme::set_mode(saved_theme.mode(window.appearance()), cx);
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
}

#[cfg(test)]
mod tests {
    use super::{READER_PADDING, SIDEBAR_MIN_WIDTH, clamp_sidebar_width};

    #[test]
    fn sidebar_width_stays_within_bounds() {
        assert_eq!(clamp_sidebar_width(20.0, 1400.0), SIDEBAR_MIN_WIDTH);
        assert_eq!(clamp_sidebar_width(320.0, 1400.0), 320.0);
        // Leave at least 320px of reading area plus the page padding.
        assert_eq!(
            clamp_sidebar_width(1200.0, 1400.0),
            1400.0 - READER_PADDING - 320.0
        );
        // On a tiny window the minimum wins over the reading area.
        assert_eq!(clamp_sidebar_width(500.0, 400.0), SIDEBAR_MIN_WIDTH);
    }
}
