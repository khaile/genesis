//! The root state and shared application logic.

use std::{
    cell::RefCell,
    collections::HashSet,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use rune::{AppHandle, FileDialogOptions, Key, KeyEvent, Pixels, PositionedText, TextEdit, Tx};

use crate::{fonts::FontConfig, library_view::LibraryView, update::UpdateController};
use genesis_core::{
    config::BucketConfig,
    db::{Bookmark, Document},
    library::{Library, LibraryEvent, LibraryEvents},
    preferences::Preferences,
};
use genesis_pdf::{
    page_layout::{DEFAULT_ASPECT, PageLayout},
    pdf::{MAX_RENDER_WIDTH, PdfEvents, PdfRenderer, RenderOutcome, SearchMatch},
    text_flow::inferred_break,
    text_layer::TextGlyph,
    thumbnails::ThumbnailEvents,
    toc::TocEntry,
};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Library,
    Reader,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct Status {
    pub text: String,
    pub kind: StatusKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SidebarTab {
    Contents,
    Bookmarks,
}

/// Version and revision of the running build, supplied by the binary.
#[derive(Clone, Debug)]
pub struct BuildInfo {
    pub version: &'static str,
    pub commit: &'static str,
}

/// Everything the composition root hands to a new app window.
pub struct AppServices {
    pub library: Library,
    pub prefs: Preferences,
    pub library_events: LibraryEvents,
    pub build: BuildInfo,
}

/// In-document find: query, results, and which match is active.
pub(crate) struct FindState {
    pub input: TextEdit,
    pub query: String,
    pub matches: Vec<SearchMatch>,
    pub current: Option<usize>,
    /// Bumped whenever the query changes; older worker results are ignored.
    pub search_id: u64,
    pub searching: bool,
}

/// A selectable text layer built from a page's glyphs.
pub(crate) struct PageTextLayer {
    pub positioned: PositionedText,
    /// UTF-8 byte offset where each glyph's text starts and ends.
    glyph_bytes: Vec<u32>,
    glyph_ends: Vec<u32>,
}

impl PageTextLayer {
    /// Build the layer from the page's glyphs, inserting the word and line
    /// breaks the PDF itself only implies through geometry.
    fn new(glyphs: &[TextGlyph]) -> Self {
        let mut content = String::new();
        let mut rects: Vec<[f32; 4]> = Vec::new();
        let mut glyph_bytes = Vec::with_capacity(glyphs.len());
        let mut glyph_ends = Vec::with_capacity(glyphs.len());
        let mut previous: Option<&TextGlyph> = None;
        for glyph in glyphs {
            if let Some(prev) = previous
                && let Some(break_char) = inferred_break(prev, glyph)
            {
                content.push(break_char);
                rects.push([0.0; 4]);
            }
            glyph_bytes.push(content.len() as u32);
            for ch in glyph.text.chars() {
                content.push(ch);
                rects.push([
                    glyph.rect.top_left_x,
                    glyph.rect.top_left_y,
                    glyph.rect.width(),
                    glyph.rect.height(),
                ]);
            }
            glyph_ends.push(content.len() as u32);
            previous = Some(glyph);
        }
        let positioned = PositionedText::new(content, rects).view_box(1.0, 1.0);
        Self {
            positioned,
            glyph_bytes,
            glyph_ends,
        }
    }

    /// The UTF-8 byte range covering glyphs `start..=end`.
    pub(crate) fn byte_range(&self, start: usize, end: usize) -> Option<std::ops::Range<usize>> {
        let start = *self.glyph_bytes.get(start)? as usize;
        let end = *self.glyph_ends.get(end)? as usize;
        Some(start..end)
    }
}

/// Feedback from the reader's scroll viewport, shared with its live observer.
#[derive(Default)]
pub(crate) struct ScrollSignal {
    pub offset: f32,
    pub max: f32,
    pub last_offset: f32,
    pub last_event: Option<Instant>,
    pub last_turn: Option<Instant>,
    pub last_turn_direction: i64,
    /// Each edge arms once the reader has moved away from it, so a page never
    /// turns by itself just from being opened.
    pub armed_top: bool,
    pub armed_bottom: bool,
    /// A page turn decided by the scroll observer, drained by `poll`.
    pub pending_turn: Option<i64>,
    /// Visible tile range observed while scrolling, drained by `poll`.
    pub visible: Option<(u32, u32)>,
    pub dirty: bool,
}

pub(crate) struct ReaderState {
    pub document: Document,
    pub page: u32,
    pub page_count: u32,
    pub zoom: f32,
    pub generation: u64,
    /// Rendered tiles, indexed by tile number; `None` is a placeholder.
    pub tiles: Vec<Option<Pixels>>,
    /// Geometry of the current page at the requested render width.
    pub layout: PageLayout,
    pub requested_tiles: HashSet<u32>,
    /// Height / width of every page, learned when the document loads.
    pub aspects: Vec<f32>,
    pub page_aspect: f32,
    pub display_width: f32,
    pub display_height: f32,
    pub requested_width: u32,
    pub requested_logical_width: f32,
    pub loading: bool,
    pub error: Option<String>,
    pub bookmarks: Vec<Bookmark>,
    pub toc: Vec<TocEntry>,
    /// Outline entries whose descendants are hidden in the contents list.
    pub collapsed_toc: HashSet<usize>,
    /// Contents entry the reader arrived through, highlighted until the page
    /// changes by another route.
    pub active_toc: Option<usize>,
    pub text: Arc<Vec<TextGlyph>>,
    /// Selectable text layer over the rendered page.
    pub layer: Option<PageTextLayer>,
    pub sidebar_tab: SidebarTab,
    pub show_sidebar: bool,
    /// Width of the sidebar when shown, in logical pixels.
    pub sidebar_width: f32,
    pub find: Option<FindState>,
    /// Scroll position feedback shared with the page viewport.
    pub scroll: Rc<RefCell<ScrollSignal>>,
    /// The tile range last acted on, so scroll bookkeeping only rebuilds on change.
    pub last_visible_range: Option<(u32, u32)>,
    /// Size of the page viewport, learned from its layout report.
    pub viewport: [f32; 2],
    /// Going back a page should land at the bottom of it.
    pub scroll_to_bottom_pending: bool,
}

pub(crate) struct SettingsState {
    pub namespace: TextEdit,
    pub bucket: TextEdit,
    pub prefix: TextEdit,
    pub mount_path: TextEdit,
    pub use_mount: bool,
    pub access_key: TextEdit,
    pub secret_key: TextEdit,
    pub secret_revealed: bool,
    pub auto_sync: bool,
    pub font_family: String,
    pub font_filter: TextEdit,
    pub font_picker_open: bool,
}

/// A modal card drawn over the current view.
pub(crate) enum Dialog {
    Rename {
        document: Document,
        input: Box<TextEdit>,
    },
    Remove {
        document: Document,
    },
    About,
}

pub struct GenesisApp {
    pub(crate) library: Library,
    pub(crate) prefs: Preferences,
    /// Search, paging, and covers for the library screen.
    pub(crate) library_view: LibraryView,
    /// Handle used by background workers to come back to the UI thread.
    pub(crate) handle: AppHandle<Self>,
    pub(crate) renderer: PdfRenderer,
    pub(crate) library_search: TextEdit,
    pub(crate) view: View,
    pub(crate) reader: Option<ReaderState>,
    pub(crate) settings: Option<SettingsState>,
    pub(crate) status: Option<Status>,
    pub(crate) bucket_config: BucketConfig,
    pub(crate) font: FontConfig,
    /// Every installed family, plus the configured one, for the font picker.
    pub(crate) font_families: Vec<String>,
    pub(crate) sync_running: bool,
    pub(crate) dialog: Option<Dialog>,
    /// The application icon, decoded once for the About card.
    pub(crate) app_icon: Option<Pixels>,
    /// Window width in points, from the root layout report.
    pub(crate) window_width: f32,
    /// Version display and the in-app update flow shown in About.
    pub(crate) update: UpdateController,
    /// A document named on the command line, imported on the first frame.
    initial_pdf: Option<PathBuf>,
    /// Counts document opens; stale worker results carry an older number.
    generation: u64,
    /// Set by updates that change what the view draws; `poll` drains it.
    dirty: bool,
    status_sequence: u64,
}

impl GenesisApp {
    pub fn new(
        services: AppServices,
        handle: AppHandle<Self>,
        initial_pdf: Option<PathBuf>,
    ) -> Self {
        let AppServices {
            library,
            prefs,
            library_events,
            build,
        } = services;
        let (library_view, thumbnail_events) = LibraryView::start(library.clone());
        let (renderer, render_events) = PdfRenderer::start();
        Self::spawn_render_pump(handle.clone(), render_events);
        Self::spawn_library_pump(handle.clone(), library_events);
        Self::spawn_thumbnail_pump(handle.clone(), thumbnail_events);

        let bucket_config = BucketConfig::load(&prefs).unwrap_or_default();
        let font = FontConfig::load(&prefs).unwrap_or_default();
        let font_families = available_font_families(&font.family);
        let update = UpdateController::new(build);

        let app = Self {
            library,
            prefs,
            library_view,
            handle,
            renderer,
            library_search: TextEdit::default(),
            view: View::Library,
            reader: None,
            settings: None,
            status: None,
            bucket_config,
            font,
            font_families,
            sync_running: false,
            dialog: None,
            app_icon: crate::assets::app_icon(),
            window_width: 1120.0,
            update,
            initial_pdf,
            generation: 0,
            dirty: false,
            status_sequence: 0,
        };
        app.schedule_auto_sync();
        app
    }

    /// The interface scale: every design length multiplies by it.
    pub(crate) fn text_scale(&self) -> f32 {
        self.font.scale()
    }

    /// Increase or decrease the interface font size, previewing immediately.
    pub(crate) fn change_font_size(&mut self, delta: f32, tx: &mut Tx) {
        let font = self.font.with_size_offset(delta);
        if font.size != self.font.size {
            self.font = font;
            tx.request_poll();
        }
    }

    // ------------------------------------------------------------------
    // Background workers
    // ------------------------------------------------------------------

    /// Ask for a bucket sync every few minutes while auto sync is on.
    fn schedule_auto_sync(&self) {
        let handle = self.handle.clone();
        let _ = rune::task::spawn_after(
            "genesis-auto-sync",
            Duration::from_secs(5 * 60),
            move || {
                handle.update(|app, tx| {
                    if app.bucket_config.auto_sync && app.bucket_config.validate().is_ok() {
                        if !app.sync_running {
                            app.start_sync(tx);
                        }
                        app.schedule_auto_sync();
                    }
                });
            },
        );
    }

    fn spawn_render_pump(handle: AppHandle<Self>, mut events: PdfEvents) {
        let _ = rune::task::spawn("genesis-render-events", move || {
            while let Some(outcome) = events.recv() {
                handle.update(move |app, tx| app.handle_render(outcome, tx));
            }
        });
    }

    fn spawn_library_pump(handle: AppHandle<Self>, mut events: LibraryEvents) {
        let _ = rune::task::spawn("genesis-library-events", move || {
            while let Some(event) = events.blocking_next() {
                handle.update(move |app, tx| app.handle_library_event(event, tx));
            }
        });
    }

    fn spawn_thumbnail_pump(handle: AppHandle<Self>, mut events: ThumbnailEvents) {
        let _ = rune::task::spawn("genesis-thumbnail-events", move || {
            while let Some(thumbnail) = events.blocking_next() {
                handle.update(move |app, tx| {
                    // A thumbnail can finish after its document was removed or
                    // after the library moved to another page.
                    if app.library_view.accept_cover(thumbnail) {
                        app.dirty = true;
                        tx.request_poll();
                    }
                });
            }
        });
    }

    // ------------------------------------------------------------------
    // Status messages
    // ------------------------------------------------------------------

    pub(crate) fn message_text(&self, message: &genesis_core::message::Message) -> String {
        crate::i18n::format_message(message)
    }

    pub(crate) fn set_status(&mut self, text: impl Into<String>, kind: StatusKind, tx: &mut Tx) {
        self.status = Some(Status {
            text: text.into(),
            kind,
        });
        self.status_sequence += 1;
        let sequence = self.status_sequence;
        let timeout = if kind == StatusKind::Error { 12 } else { 6 };
        let handle = self.handle.clone();
        let _ = rune::task::spawn_after(
            "genesis-status-timeout",
            Duration::from_secs(timeout),
            move || {
                handle.update(move |app, tx| {
                    if app.status_sequence == sequence {
                        app.status = None;
                        app.dirty = true;
                        tx.request_poll();
                    }
                });
            },
        );
        tx.request_poll();
    }

    // ------------------------------------------------------------------
    // Library
    // ------------------------------------------------------------------

    pub(crate) fn reload_library(&mut self) {
        self.library_view.reload();
    }

    pub(crate) fn change_library_page(&mut self, delta: isize) {
        self.library_view.change_page(delta);
    }

    /// Remove a document's database row, local PDF and cached cover.
    pub(crate) fn remove_document_now(&mut self, document: &Document, tx: &mut Tx) {
        match self.library.remove(&document.id) {
            Ok(summary) => {
                self.reload_library();
                if summary.warnings.is_empty() {
                    self.set_status(
                        format!("Removed “{}” from the library.", summary.title),
                        StatusKind::Success,
                        tx,
                    );
                } else {
                    self.set_status(
                        format!(
                            "Removed “{}” from the library, but {}.",
                            summary.title,
                            summary.warnings.join("; ")
                        ),
                        StatusKind::Error,
                        tx,
                    );
                }
            }
            Err(error) => self.set_status(
                format!("Could not remove “{}”: {error}", document.title),
                StatusKind::Error,
                tx,
            ),
        }
    }

    /// Rename a document locally and, when it is synced, in the bucket as well.
    /// The library commits the local rename and the bucket move together, so a
    /// failed request is retried by the next sync instead of being lost.
    pub(crate) fn rename_document_now(&mut self, document: &Document, input: &str, tx: &mut Tx) {
        match self.library.rename(&document.id, input) {
            Ok(renamed) => {
                self.reload_library();
                self.set_status(
                    format!("Renamed to “{}”.", renamed.title),
                    StatusKind::Success,
                    tx,
                );
            }
            Err(error) => self.set_status(
                format!("Could not rename “{}”: {error}", document.title),
                StatusKind::Error,
                tx,
            ),
        }
    }

    fn handle_library_event(&mut self, event: LibraryEvent, tx: &mut Tx) {
        self.dirty = true;
        match event {
            LibraryEvent::Status(message) => {
                self.set_status(self.message_text(&message), StatusKind::Info, tx);
            }
            LibraryEvent::Problem(message) => {
                self.set_status(self.message_text(&message), StatusKind::Error, tx);
            }
            LibraryEvent::Tested(message) => {
                self.set_status(self.message_text(&message), StatusKind::Success, tx);
            }
            LibraryEvent::Progress { done, total, label } => {
                self.status_sequence += 1;
                self.status = Some(Status {
                    text: format!("{} · {done}/{total}", self.message_text(&label)),
                    kind: StatusKind::Info,
                });
                tx.request_poll();
            }
            LibraryEvent::Changed => {
                self.reload_library();
                tx.request_poll();
            }
            LibraryEvent::Finished(summary) => {
                self.sync_running = false;
                self.reload_library();
                let message = format!(
                    "Sync finished · {} downloaded · {} uploaded · \
                     {} up to date · {} failed",
                    summary.downloaded, summary.uploaded, summary.skipped, summary.failed
                );
                self.set_status(
                    message,
                    if summary.failed > 0 {
                        StatusKind::Error
                    } else {
                        StatusKind::Success
                    },
                    tx,
                );
            }
            LibraryEvent::Failed(message) => {
                self.sync_running = false;
                self.set_status(self.message_text(&message), StatusKind::Error, tx);
            }
        }
    }

    // ------------------------------------------------------------------
    // Opening documents
    // ------------------------------------------------------------------

    pub(crate) fn open_document(&mut self, document: Document, tx: &mut Tx) {
        let path = PathBuf::from(&document.local_path);
        if !path.exists() {
            self.set_status(
                format!("File is missing: {}", document.local_path),
                StatusKind::Error,
                tx,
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
        let generation = self.next_generation();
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
            display_width: 0.0,
            display_height: 0.0,
            requested_width: 0,
            requested_logical_width: 0.0,
            loading: true,
            error: None,
            bookmarks,
            toc: Vec::new(),
            collapsed_toc: HashSet::new(),
            active_toc: None,
            text: Arc::new(Vec::new()),
            layer: None,
            sidebar_tab: SidebarTab::Contents,
            show_sidebar: false,
            sidebar_width: SIDEBAR_WIDTH,
            find: None,
            scroll: Rc::new(RefCell::new(ScrollSignal::default())),
            last_visible_range: None,
            viewport: [0.0, 0.0],
            scroll_to_bottom_pending: false,
        });
        self.view = View::Reader;
        self.persist_progress();
        self.request_page_render(tx);
    }

    /// Bump and return the document generation, so stale worker results for a
    /// previous document are dropped.
    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    pub(crate) fn open_document_by_id(&mut self, document_id: &str, tx: &mut Tx) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        self.open_document(document, tx);
    }

    // ------------------------------------------------------------------
    // Page rendering
    // ------------------------------------------------------------------

    pub(crate) fn request_page_render(&mut self, tx: &mut Tx) {
        let viewport_width = self.window_width;
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let sidebar_width = if reader.show_sidebar {
            reader.sidebar_width
        } else {
            0.0
        };
        let available = (viewport_width - READER_PADDING - sidebar_width).max(320.0);
        let logical_width = available * reader.zoom;
        let scale = tx.scale().max(0.5);
        let render_width = (logical_width * scale)
            .round()
            .clamp(64.0, MAX_RENDER_WIDTH as f32) as u32;
        let layout = PageLayout::new(render_width, reader.page_aspect);
        reader.requested_logical_width = logical_width;
        reader.display_width = logical_width;
        reader.display_height = logical_width * layout.aspect();

        if reader.requested_width != render_width {
            reader.requested_width = render_width;
            reader.layout = layout;
            reader.tiles.clear();
            reader.requested_tiles.clear();
            reader.tiles.resize(layout.tile_count() as usize, None);
            reader.loading = true;
            reader.error = None;
        }
        self.request_visible_tiles(tx);
        tx.request_poll();
    }

    /// Retry the tiles that failed for the current page.
    pub(crate) fn retry_page_render(&mut self, tx: &mut Tx) {
        if let Some(reader) = self.reader.as_mut() {
            reader.requested_tiles.clear();
            reader.error = None;
        }
        self.request_page_render(tx);
    }

    /// Ask the renderer for the tiles currently on screen (plus one tile of
    /// margin), skipping ones that are already rendered or in flight.
    pub(crate) fn request_visible_tiles(&mut self, _tx: &mut Tx) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let width = reader.requested_width;
        if width == 0 || reader.layout.tile_count() == 0 {
            return;
        }
        let offset = (-reader.scroll.borrow().offset).max(0.0);
        let viewport_height = if reader.viewport[1] > 1.0 {
            reader.viewport[1]
        } else {
            reader.display_height.min(800.0)
        };
        let (first, last) = tile_range_for(
            &reader.layout,
            reader.display_height,
            offset,
            viewport_height,
        );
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
        let (doc_id, generation, page) =
            (reader.document.id.clone(), reader.generation, reader.page);
        self.renderer.viewport(&doc_id, page, width, first, last);
        for index in requests {
            self.renderer
                .render(&doc_id, generation, page, width, index);
        }
    }

    fn handle_render(&mut self, outcome: RenderOutcome, tx: &mut Tx) {
        self.dirty = true;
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
                    self.request_page_render(tx);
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
                    *slot = Some(Pixels::from_rgba(
                        tile.image.width,
                        tile.image.height,
                        tile.image.rgba.to_vec(),
                    ));
                    if !text.is_empty() {
                        reader.text = text;
                        reader.layer = Some(PageTextLayer::new(&reader.text));
                    }
                    reader.requested_tiles.remove(&tile.index);
                    reader.loading = false;
                    if reader.scroll_to_bottom_pending && tile.index == 0 {
                        reader.scroll_to_bottom_pending = false;
                        tx.scroll_to_bottom("reader-scroll");
                    }
                    tracing::debug!(page, width, elapsed_ms, "rendered PDF tile");
                }
                self.request_visible_tiles(tx);
                tx.request_poll();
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
                    self.jump_to_page(page, tx);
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
                tx.request_poll();
            }
        }
    }

    /// The viewport's size changed; re-render when it moved enough to matter.
    pub(crate) fn reader_viewport(&mut self, width: f32, height: f32, tx: &mut Tx) {
        let (changed, requested_width) = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let changed = (reader.viewport[1] - height).abs() > 1.0;
            reader.viewport = [width, height];
            let wanted = ((width.max(1.0)) * tx.scale().max(0.5) * reader.zoom).round() as u32;
            let needs_width = (wanted as i64 - reader.requested_width as i64).abs() > 32;
            if needs_width {
                reader.requested_width = 0;
            }
            (changed, needs_width)
        };
        if changed {
            self.request_visible_tiles(tx);
        }
        if requested_width {
            self.request_page_render(tx);
        }
    }

    /// The window size changed; re-render if the reading width moved.
    pub(crate) fn set_window_width(&mut self, width: f32, tx: &mut Tx) {
        if (self.window_width - width).abs() < 0.5 {
            return;
        }
        self.window_width = width;
        if self.view == View::Reader {
            let Some(reader) = self.reader.as_ref() else {
                return;
            };
            let sidebar_width = if reader.show_sidebar {
                reader.sidebar_width
            } else {
                0.0
            };
            let available = (width - READER_PADDING - sidebar_width).max(320.0);
            let logical_width = available * reader.zoom;
            let wanted = (logical_width * tx.scale().max(0.5)).round() as u32;
            if (wanted as i64 - reader.requested_width as i64).abs() > 32 {
                self.request_page_render(tx);
            }
        }
    }

    // ------------------------------------------------------------------
    // Paging and zoom
    // ------------------------------------------------------------------

    pub(crate) fn change_page(&mut self, delta: i64, tx: &mut Tx) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.active_toc = None;
        let max = reader.page_count.saturating_sub(1);
        let next = (reader.page as i64 + delta).clamp(0, max as i64) as u32;
        if next != reader.page {
            reader.page = next;
            reader.page_aspect = reader
                .aspects
                .get(next as usize)
                .copied()
                .unwrap_or(reader.page_aspect);
            reader.text = Arc::new(Vec::new());
            reader.layer = None;
            reader.requested_width = 0;
            reader.loading = true;
            reader.tiles.clear();
            reader.requested_tiles.clear();
            reader.scroll_to_bottom_pending = delta < 0;
            *reader.scroll.borrow_mut() = ScrollSignal::default();
            reader.last_visible_range = None;
            tx.scroll_to_y("reader-scroll", 0.0);
        }
        self.persist_progress();
        self.request_page_render(tx);
    }

    pub(crate) fn jump_to_page(&mut self, page: u32, tx: &mut Tx) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.active_toc = None;
        let max = reader.page_count.saturating_sub(1);
        let next = page.min(max);
        if next != reader.page {
            reader.page = next;
            reader.page_aspect = reader
                .aspects
                .get(next as usize)
                .copied()
                .unwrap_or(reader.page_aspect);
            reader.text = Arc::new(Vec::new());
            reader.layer = None;
            reader.requested_width = 0;
            reader.loading = true;
            reader.tiles.clear();
            reader.requested_tiles.clear();
            reader.scroll_to_bottom_pending = false;
            *reader.scroll.borrow_mut() = ScrollSignal::default();
            reader.last_visible_range = None;
            tx.scroll_to_y("reader-scroll", 0.0);
        }
        self.persist_progress();
        self.request_page_render(tx);
    }

    /// Jump to the page of a contents entry and keep that entry highlighted,
    /// even when other entries start on the same page.
    pub(crate) fn jump_to_toc_entry(&mut self, index: usize, page: u32, tx: &mut Tx) {
        self.jump_to_page(page, tx);
        if let Some(reader) = self.reader.as_mut() {
            reader.active_toc = Some(index);
        }
    }

    pub(crate) fn change_zoom(&mut self, factor: f32, tx: &mut Tx) {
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
        self.request_page_render(tx);
    }

    /// Fit the page to the available width. `zoom` is a multiplier of that
    /// width, so one is exactly fit-to-width.
    pub(crate) fn reset_zoom(&mut self, tx: &mut Tx) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.zoom = 1.0;
        reader.requested_width = 0;
        reader.loading = true;
        self.persist_progress();
        self.request_page_render(tx);
    }

    pub(crate) fn persist_progress(&mut self) {
        if let Some(reader) = &self.reader {
            let _ = self
                .library
                .save_reading_state(&reader.document.id, reader.page, reader.zoom);
        }
    }

    pub(crate) fn back_to_library(&mut self, tx: &mut Tx) {
        // Leaving Settings without saving drops any font preview.
        if self.settings.is_some() {
            self.font = FontConfig::load(&self.prefs).unwrap_or_default();
        }
        let from_reader = self.view == View::Reader;
        self.persist_progress();
        self.view = View::Library;
        self.reader = None;
        // Drop any queued page rasterization for the document being closed.
        self.renderer.viewport("", 0, 0, 1, 0);
        self.settings = None;
        self.dialog = None;
        if from_reader {
            self.library_view.reload_at_first_page();
        } else {
            self.reload_library();
        }
        tx.request_poll();
    }

    // ------------------------------------------------------------------
    // Sidebar
    // ------------------------------------------------------------------

    pub(crate) fn toggle_sidebar(&mut self, tab: SidebarTab, tx: &mut Tx) {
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
        self.request_page_render(tx);
    }

    /// Resize the sidebar as its edge is dragged to `width` points.
    pub(crate) fn set_sidebar_width(&mut self, width: f32, tx: &mut Tx) {
        let viewport = self.window_width;
        let changed = {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let width = clamp_sidebar_width(width, viewport);
            if (reader.sidebar_width - width).abs() < 0.5 {
                return;
            }
            reader.sidebar_width = width;
            true
        };
        if changed {
            // Only re-render the page once the width has moved enough to
            // matter; the sidebar itself follows the pointer every frame.
            self.request_page_render(tx);
        }
    }

    pub(crate) fn switch_sidebar_tab(&mut self, tab: SidebarTab) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.sidebar_tab != tab {
            reader.sidebar_tab = tab;
            reader.show_sidebar = true;
        }
    }

    pub(crate) fn toggle_toc_entry(&mut self, index: usize) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if !reader.collapsed_toc.remove(&index) {
            reader.collapsed_toc.insert(index);
        }
    }

    // ------------------------------------------------------------------
    // Bookmarks
    // ------------------------------------------------------------------

    pub(crate) fn toggle_bookmark(&mut self, tx: &mut Tx) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let document_id = reader.document.id.clone();
        let page = reader.page;
        match self.library.toggle_bookmark(&document_id, page) {
            Ok(true) => self.set_status(
                format!("Bookmarked page {}", page + 1),
                StatusKind::Success,
                tx,
            ),
            Ok(false) => self.set_status(
                format!("Removed bookmark on page {}", page + 1),
                StatusKind::Info,
                tx,
            ),
            Err(error) => self.set_status(
                format!("Could not update bookmark: {error}"),
                StatusKind::Error,
                tx,
            ),
        }
        self.reload_bookmarks();
    }

    pub(crate) fn remove_bookmark(&mut self, page: u32, tx: &mut Tx) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let document_id = reader.document.id.clone();
        if let Err(error) = self.library.remove_bookmark(&document_id, page) {
            self.set_status(
                format!("Could not remove bookmark: {error}"),
                StatusKind::Error,
                tx,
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

    // ------------------------------------------------------------------
    // Settings, sync and files
    // ------------------------------------------------------------------

    pub(crate) fn open_settings(&mut self, tx: &mut Tx) {
        self.bucket_config = BucketConfig::load(&self.prefs).unwrap_or_default();
        self.font = FontConfig::load(&self.prefs).unwrap_or_default();
        let config = self.bucket_config.clone();
        self.settings = Some(SettingsState {
            namespace: TextEdit::new(config.namespace),
            bucket: TextEdit::new(config.bucket),
            prefix: TextEdit::new(config.prefix),
            mount_path: TextEdit::new(config.mount_path),
            use_mount: config.mount,
            access_key: TextEdit::new(config.access_key),
            secret_key: TextEdit::new(config.secret_key),
            secret_revealed: false,
            auto_sync: config.auto_sync,
            font_family: self.font.family.clone(),
            font_filter: TextEdit::default(),
            font_picker_open: false,
        });
        self.view = View::Settings;
        tx.focus("settings-back", false);
    }

    pub(crate) fn collect_bucket_config(&self) -> BucketConfig {
        match self.settings.as_ref() {
            Some(settings) => BucketConfig {
                namespace: settings.namespace.text.trim().to_string(),
                bucket: settings.bucket.text.trim().to_string(),
                prefix: settings.prefix.text.trim().to_string(),
                mount: settings.use_mount,
                mount_path: settings.mount_path.text.trim().to_string(),
                access_key: settings.access_key.text.trim().to_string(),
                secret_key: settings.secret_key.text.trim().to_string(),
                auto_sync: settings.auto_sync,
            },
            None => self.bucket_config.clone(),
        }
    }

    pub(crate) fn save_settings(&mut self, tx: &mut Tx) {
        let config = self.collect_bucket_config();
        if let Some(settings) = self.settings.as_mut() {
            self.font.family = settings.font_family.clone();
        }
        let result = config
            .save(&self.prefs)
            .and_then(|()| self.font.save(&self.prefs));
        match result {
            Ok(()) => {
                self.bucket_config = BucketConfig::from_preferences(&self.prefs).unwrap_or(config);
                self.font = FontConfig::load(&self.prefs).unwrap_or_default();
                self.library.configure(self.bucket_config.clone());
                self.set_status("Settings saved.", StatusKind::Success, tx);
                self.view = View::Library;
                self.settings = None;
            }
            Err(error) => {
                self.set_status(
                    format!("Could not save settings: {error}"),
                    StatusKind::Error,
                    tx,
                );
            }
        }
    }

    pub(crate) fn start_sync(&mut self, tx: &mut Tx) {
        if self.sync_running {
            return;
        }
        let config = self.collect_bucket_config();
        if let Err(message) = config.validate() {
            let message = self.message_text(&message);
            self.set_status(message, StatusKind::Error, tx);
            if self.settings.is_none() {
                self.open_settings(tx);
            } else {
                self.view = View::Settings;
            }
            return;
        }
        self.bucket_config = config.clone();
        let _ = config.save(&self.prefs);
        self.library.configure(config);
        self.sync_running = true;
        self.set_status("Contacting the bucket…", StatusKind::Info, tx);
        self.library.sync();
    }

    pub(crate) fn test_connection(&mut self, tx: &mut Tx) {
        let config = self.collect_bucket_config();
        if let Err(message) = config.validate() {
            let message = self.message_text(&message);
            self.set_status(message, StatusKind::Error, tx);
            return;
        }
        self.library.configure(config);
        self.set_status("Testing the bucket connection…", StatusKind::Info, tx);
        self.library.test_connection();
    }

    pub(crate) fn pick_pdf(&mut self, tx: &mut Tx) {
        let options = FileDialogOptions {
            title: "Open PDF".into(),
            ..FileDialogOptions::default()
        }
        .filter("PDF", &["pdf"]);
        tx.open_files(options, |app: &mut GenesisApp, result, tx| match result {
            Ok(Some(paths)) => app.import_paths(paths, tx),
            Ok(None) => {}
            Err(error) => app.set_status(
                format!("Could not open the file dialog: {error}"),
                StatusKind::Error,
                tx,
            ),
        });
    }

    pub(crate) fn import_paths(&mut self, paths: Vec<PathBuf>, tx: &mut Tx) {
        let pdfs: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
            })
            .collect();
        if pdfs.is_empty() {
            self.set_status("Drop a PDF file to add it.", StatusKind::Info, tx);
            return;
        }
        for path in pdfs {
            let library = self.library.clone();
            let handle = self.handle.clone();
            let display_name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            let _ = rune::task::spawn("genesis-import", move || {
                let result = library.import_file(&path);
                handle.update(move |app, tx| match result {
                    Ok(document) => {
                        app.reload_library();
                        app.open_document(document, tx);
                    }
                    Err(error) => {
                        app.set_status(
                            format!("Could not import {display_name}: {error:#}"),
                            StatusKind::Error,
                            tx,
                        );
                    }
                });
            });
        }
    }

    // ------------------------------------------------------------------
    // Find
    // ------------------------------------------------------------------

    pub(crate) fn open_find(&mut self, tx: &mut Tx) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.find.is_none() {
            reader.find = Some(FindState {
                input: TextEdit::default(),
                query: String::new(),
                matches: Vec::new(),
                current: None,
                search_id: 0,
                searching: false,
            });
        }
        tx.focus("find-input", false);
    }

    pub(crate) fn close_find(&mut self) {
        if let Some(reader) = self.reader.as_mut() {
            reader.find = None;
        }
    }

    /// Pick up edits to the find field: Rune text fields edit their own model,
    /// so the query is synced here before the next commit.
    fn sync_find_query(&mut self) -> bool {
        let renderer = self.renderer.clone();
        let Some(reader) = self.reader.as_mut() else {
            return false;
        };
        let Some(find) = reader.find.as_mut() else {
            return false;
        };
        let query = find.input.text.trim().to_string();
        if query == find.query {
            return false;
        }
        find.query = query;
        find.matches.clear();
        find.current = None;
        find.search_id += 1;
        find.searching = !find.query.is_empty();
        if find.searching {
            renderer.search(
                &reader.document.id,
                reader.generation,
                find.search_id,
                find.query.clone(),
                0,
            );
        }
        true
    }

    /// Move to the next (or previous) match, wrapping around.
    pub(crate) fn step_match(&mut self, delta: isize, tx: &mut Tx) {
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
        self.jump_to_page(target, tx);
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
        let renderer = self.renderer.clone();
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
        if let Some(from) = next_page {
            renderer.search(
                &doc_id,
                generation,
                find.search_id,
                find.query.clone(),
                from,
            );
        }
        jump
    }

    // ------------------------------------------------------------------
    // Dialogs
    // ------------------------------------------------------------------

    pub(crate) fn show_about(&mut self) {
        self.dialog = Some(Dialog::About);
    }

    pub(crate) fn close_dialog(&mut self) {
        self.dialog = None;
    }

    /// Save the rename card's field.
    pub(crate) fn submit_rename(&mut self, tx: &mut Tx) {
        let Some(Dialog::Rename { document, input }) = self.dialog.as_ref() else {
            return;
        };
        let document = document.clone();
        let value = input.text.clone();
        self.rename_document_now(&document, &value, tx);
        self.close_dialog();
    }

    /// Confirm the remove card.
    pub(crate) fn submit_remove(&mut self, tx: &mut Tx) {
        let Some(Dialog::Remove { document }) = self.dialog.as_ref() else {
            return;
        };
        let document = document.clone();
        self.remove_document_now(&document, tx);
        self.close_dialog();
    }

    pub(crate) fn confirm_rename_document(&mut self, document_id: &str) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        let input = TextEdit::new(document.title.clone());
        self.dialog = Some(Dialog::Rename {
            document,
            input: Box::new(input),
        });
    }

    pub(crate) fn confirm_remove_document(&mut self, document_id: &str) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        self.dialog = Some(Dialog::Remove {
            document: entry.document.clone(),
        });
    }

    // ------------------------------------------------------------------
    // Per-frame work
    // ------------------------------------------------------------------

    /// The scroll observer leaves what it saw here; apply it once per frame.
    fn drain_scroll(&mut self, tx: &mut Tx) -> bool {
        let Some(reader) = self.reader.as_mut() else {
            return false;
        };
        let (turn, visible) = {
            let mut signal = reader.scroll.borrow_mut();
            if !signal.dirty {
                return false;
            }
            signal.dirty = false;
            (signal.pending_turn.take(), signal.visible.take())
        };
        let mut changed = false;
        if let Some((first, last)) = visible
            && reader.last_visible_range != Some((first, last))
        {
            reader.last_visible_range = Some((first, last));
            // Prune and request for the observed range.
            let width = reader.requested_width;
            if width > 0 {
                reader
                    .requested_tiles
                    .retain(|index| *index >= first && *index <= last);
                for (index, slot) in reader.tiles.iter_mut().enumerate() {
                    if ((index as u32) < first || (index as u32) > last) && slot.is_some() {
                        *slot = None;
                        changed = true;
                    }
                }
                let (doc_id, generation, page) =
                    (reader.document.id.clone(), reader.generation, reader.page);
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
                }
                self.renderer.viewport(&doc_id, page, width, first, last);
                for index in requests {
                    self.renderer
                        .render(&doc_id, generation, page, width, index);
                }
            }
        }
        if let Some(direction) = turn {
            self.change_page(direction, tx);
            changed = true;
        }
        changed
    }

    pub(crate) fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = std::mem::take(&mut self.dirty);
        if let Some(path) = self.initial_pdf.take() {
            self.import_paths(vec![path], tx);
            changed = true;
        }
        if self.library_search.text != self.library_view.query() {
            let query = self.library_search.text.clone();
            self.library_view.set_query(&query);
            changed = true;
        }
        if self.reader.is_some() {
            changed |= self.drain_scroll(tx);
            changed |= self.sync_find_query();
        }
        changed
    }

    pub(crate) fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.dialog.is_some() {
            if event.key == Key::Escape {
                self.close_dialog();
                return true;
            }
            return false;
        }
        match &event.key {
            Key::Command('o') => {
                self.pick_pdf(tx);
                true
            }
            Key::Command('s') => {
                self.start_sync(tx);
                true
            }
            Key::Command(',') => {
                self.open_settings(tx);
                true
            }
            Key::Command('q') => {
                tx.quit();
                true
            }
            Key::Escape => {
                if self.view != View::Library {
                    self.back_to_library(tx);
                    true
                } else {
                    false
                }
            }
            key => match self.view {
                View::Reader => self.reader_key(key, tx),
                _ => false,
            },
        }
    }

    fn reader_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        match key {
            Key::Command('f') => {
                self.open_find(tx);
                true
            }
            Key::Left => {
                self.change_page(-1, tx);
                true
            }
            Key::Right => {
                self.change_page(1, tx);
                true
            }
            Key::Home => {
                self.jump_to_page(0, tx);
                true
            }
            Key::End => {
                self.jump_to_page(u32::MAX, tx);
                true
            }
            Key::Text(ch) => match ch.as_str() {
                "k" | "h" => {
                    self.change_page(-1, tx);
                    true
                }
                "j" | "l" | " " => {
                    self.change_page(1, tx);
                    true
                }
                "+" | "=" => {
                    self.change_zoom(1.18, tx);
                    true
                }
                "-" => {
                    self.change_zoom(0.85, tx);
                    true
                }
                "0" => {
                    self.reset_zoom(tx);
                    true
                }
                "b" => {
                    self.toggle_bookmark(tx);
                    true
                }
                "m" => {
                    self.toggle_sidebar(SidebarTab::Bookmarks, tx);
                    true
                }
                "c" => {
                    self.toggle_sidebar(SidebarTab::Contents, tx);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }
}

/// Free functions the `AppSpec` holds.
pub fn poll(app: &mut GenesisApp, _t: f64, tx: &mut Tx) -> bool {
    app.poll(tx)
}

pub fn on_key(app: &mut GenesisApp, event: &KeyEvent, tx: &mut Tx) -> bool {
    app.on_key(event, tx)
}

/// Installed font families, sorted, with the configured family kept even if
/// it is no longer installed so the picker can still show it.
fn available_font_families(current: &str) -> Vec<String> {
    let mut families: Vec<String> = rune::text::installed_families()
        .iter()
        .map(|family| family.name().to_owned())
        .collect();
    if !families.iter().any(|family| family == current) {
        families.push(current.to_string());
    }
    families.sort();
    families.dedup();
    families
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
    use super::{READER_PADDING, SIDEBAR_MIN_WIDTH, clamp_sidebar_width, tile_range_for};
    use genesis_pdf::page_layout::PageLayout;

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
