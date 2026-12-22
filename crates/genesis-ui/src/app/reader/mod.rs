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
use genesis_pdf::links::LinkTarget;
use genesis_pdf::page_layout::{DEFAULT_ASPECT, PageLayout};
use genesis_pdf::pdf::PageTone;
use gpui_kit::{Context, ScrollHandle, Window};
use rust_i18n::t;
use ureq::http::Uri;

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
        // Opening a document (e.g. ⌘O from the menu while the modal is up)
        // dismisses the modal first, discarding unsaved edits.
        if self.settings.is_some() {
            self.close_settings(window, cx);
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
        let highlights = self.library.highlights(&document.id).unwrap_or_default();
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
            tone: PageTone::Natural,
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
            highlights,
            toc: Vec::new(),
            collapsed_toc: HashSet::new(),
            active_toc: None,
            scroll_handle: ScrollHandle::new(),
            last_scroll_turn: None,
            last_scroll_event: None,
            scroll_to_bottom_pending: false,
            last_turn_direction: 0,
            text: Arc::new(Vec::new()),
            links: Arc::new(Vec::new()),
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

    /// Follow a link clicked on a page: open external URLs in the browser and
    /// jump to pages inside the document.
    pub(crate) fn activate_link(
        &mut self,
        target: LinkTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Link overlays sit above the page, but its window-level mouse
        // handlers still fire; ignore clicks while the settings modal covers
        // the reader, as selection does.
        if self.settings.is_some() {
            return;
        }
        match target {
            LinkTarget::Uri(uri) => {
                if !is_safe_uri(&uri) {
                    self.set_status(
                        t!("status.open_link_unsupported", url = uri),
                        StatusKind::Error,
                        cx,
                    );
                    return;
                }
                if let Err(error) = open_url_in_browser(&uri) {
                    self.set_status(
                        t!(
                            "status.open_link_failed",
                            url = uri,
                            error = error.to_string()
                        ),
                        StatusKind::Error,
                        cx,
                    );
                }
            }
            LinkTarget::Page(page) => self.jump_to_page(page, window, cx),
        }
    }

    pub(crate) fn persist_progress(&mut self) {
        if let Some(reader) = &self.reader {
            let _ = self
                .library
                .save_reading_state(&reader.document.id, reader.page, reader.zoom);
        }
    }

    pub(crate) fn back_to_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Back while the settings modal is open closes the modal (dropping
        // any font or theme preview) and stays on the current page.
        if self.settings.is_some() {
            self.close_settings(window, cx);
            return;
        }
        let from_reader = self.view == View::Reader;
        self.persist_progress();
        self.view = View::Library;
        self.reader = None;
        // Drop any queued page rasterization for the document being closed.
        self.renderer.viewport("", 0, 0, 1, 0, PageTone::Natural);
        if from_reader {
            self.library_view.reload_at_first_page();
        } else {
            self.reload_library();
        }
        self.reader_focus(window, cx);
        cx.notify();
    }
}

/// URI schemes a PDF link may open. Anything else (a `file:` path, a custom
/// handler) is not something a document should be able to launch.
const SAFE_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

/// Whether a PDF link's URI may be handed to the system, and is well formed
/// enough to do so.
///
/// [`Uri`] is the HTTP-shaped parser, so it validates http(s) addresses but
/// cannot classify opaque ones (`mailto:` parses as an authority with no
/// scheme); the scheme is split off by hand and the parser confirms the rest.
fn is_safe_uri(uri: &str) -> bool {
    let scheme = uri
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    scheme
        .as_deref()
        .is_some_and(|scheme| SAFE_SCHEMES.contains(&scheme))
        && uri.parse::<Uri>().is_ok()
}

/// Hand a URL to the platform's default handler.
fn open_url_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = url;
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "opening links is not supported on this platform",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{READER_PADDING, SIDEBAR_MIN_WIDTH, clamp_sidebar_width, is_safe_uri};

    #[test]
    fn only_web_and_mail_links_may_launch() {
        assert!(is_safe_uri("https://example.com/a?b=1"));
        assert!(is_safe_uri("HTTP://example.com"));
        assert!(is_safe_uri("mailto:reader@example.com"));
        assert!(!is_safe_uri("file:///etc/passwd"));
        assert!(!is_safe_uri("javascript:alert(1)"));
        assert!(!is_safe_uri("example.com/no-scheme"));
        // Malformed URLs are rejected even with an allowed scheme.
        assert!(!is_safe_uri("https://exa mple.com"));
    }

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
