//! The root view and shared application state.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, ClickEvent, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable as _,
    KeyBinding, RenderImage, ScrollDelta, ScrollEvent, ScrollHandle, SharedString, Subscription,
    Window, actions,
    component::{
        IndexPath, WindowExt as _,
        input::{InputEvent, InputState},
        searchable_list::SearchableVec,
        select::{SelectEvent, SelectState},
    },
    div, img,
    prelude::*,
    px,
};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::{
    build_info,
    config::BucketConfig,
    db::{Bookmark, Db, Document, LibraryEntry},
    fonts::FontConfig,
    import::{import_pdf_file, normalize_document_name},
    paths::AppPaths,
    pdf::{MAX_RENDER_WIDTH, PdfEvents, PdfRenderer, RenderOutcome, SearchMatch, tile_height_for},
    sync::{BucketSync, SyncEvent, SyncEvents},
    text_layer::{TextGlyph, selection_text},
    theme,
    thumbnails::{ThumbnailEvents, ThumbnailService},
    toc::TocEntry,
};

/// Default width of the reader's contents/bookmarks sidebar.
pub(crate) const SIDEBAR_WIDTH: f32 = 288.0;

/// Narrowest the reader's sidebar can be dragged to.
pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 180.0;

/// Keep the reading area at least this wide when the sidebar is dragged out.
const READER_MIN_WIDTH: f32 = 320.0;

/// Clamp a dragged sidebar edge at window x-coordinate `x` to sensible bounds.
fn clamp_sidebar_width(x: f32, viewport: f32) -> f32 {
    let max = (viewport - READER_PADDING - READER_MIN_WIDTH).max(SIDEBAR_MIN_WIDTH);
    x.clamp(SIDEBAR_MIN_WIDTH, max)
}

/// Number of library entries shown per page.
pub(crate) const LIBRARY_PAGE_SIZE: usize = 10;

/// Horizontal padding of the reader's page area (32px on each side).
pub(crate) const READER_PADDING: f32 = 64.0;

/// Zoom bounds, as a multiplier of the reading area's width.
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 4.0;

actions!(
    genesis,
    [
        NextPage,
        PrevPage,
        FirstPage,
        LastPage,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        BackToLibrary,
        OpenSettings,
        About,
        OpenFile,
        SyncNow,
        ToggleBookmark,
        ToggleBookmarksPanel,
        ToggleContentsPanel,
        CopySelection,
        Find,
        ToggleFullscreen,
        Quit
    ]
);

/// Key bindings for the whole app. The text inputs register their own.
pub fn key_bindings() -> Vec<KeyBinding> {
    let mut bindings = Vec::new();
    bindings.extend([
        KeyBinding::new("cmd-o", OpenFile, None),
        KeyBinding::new("ctrl-o", OpenFile, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("cmd-s", SyncNow, None),
        KeyBinding::new("ctrl-s", SyncNow, None),
        KeyBinding::new("escape", BackToLibrary, Some("Reader")),
        KeyBinding::new("escape", BackToLibrary, Some("Settings")),
        KeyBinding::new("left", PrevPage, Some("Reader")),
        KeyBinding::new("right", NextPage, Some("Reader")),
        KeyBinding::new("k", PrevPage, Some("Reader")),
        KeyBinding::new("j", NextPage, Some("Reader")),
        KeyBinding::new("space", NextPage, Some("Reader")),
        KeyBinding::new("shift-space", PrevPage, Some("Reader")),
        KeyBinding::new("home", FirstPage, Some("Reader")),
        KeyBinding::new("end", LastPage, Some("Reader")),
        KeyBinding::new("+", ZoomIn, Some("Reader")),
        KeyBinding::new("=", ZoomIn, Some("Reader")),
        KeyBinding::new("-", ZoomOut, Some("Reader")),
        KeyBinding::new("0", ZoomReset, Some("Reader")),
        KeyBinding::new("b", ToggleBookmark, Some("Reader")),
        KeyBinding::new("m", ToggleBookmarksPanel, Some("Reader")),
        KeyBinding::new("c", ToggleContentsPanel, Some("Reader")),
        KeyBinding::new("cmd-c", CopySelection, Some("Reader")),
        KeyBinding::new("ctrl-c", CopySelection, Some("Reader")),
        KeyBinding::new("cmd-f", Find, Some("Reader")),
        KeyBinding::new("ctrl-f", Find, Some("Reader")),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        KeyBinding::new("f11", ToggleFullscreen, None),
    ]);
    bindings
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
    pub text: SharedString,
    pub kind: StatusKind,
}

/// In-document find: query, results, and which match is active.
pub(crate) struct FindState {
    pub input: Entity<InputState>,
    pub query: String,
    pub matches: Vec<SearchMatch>,
    pub current: Option<usize>,
    /// Bumped whenever the query changes; older worker results are ignored.
    pub search_id: u64,
    pub searching: bool,
}

pub(crate) struct ReaderState {
    pub document: Document,
    pub page: u32,
    pub page_count: u32,
    pub zoom: f32,
    pub generation: u64,
    /// Rendered tiles, indexed by tile number; `None` is a placeholder.
    pub tiles: Vec<Option<Arc<RenderImage>>>,
    /// Vertical span of every tile as a fraction of the page height.
    pub tile_spans: Vec<(f32, f32)>,
    pub tile_count: u32,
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
    pub scroll_handle: ScrollHandle,
    pub last_scroll_turn: Option<Instant>,
    pub last_scroll_event: Option<Instant>,
    /// Going back a page should land at the bottom of it.
    scroll_to_bottom_pending: bool,
    /// Direction of the last page turn: 1 forward, -1 backward, 0 none.
    last_turn_direction: i64,
    pub text: Arc<Vec<TextGlyph>>,
    pub selection: Option<Selection>,
    pub selecting: bool,
    pub sidebar_tab: SidebarTab,
    pub show_sidebar: bool,
    /// Width of the sidebar when shown, in logical pixels.
    pub sidebar_width: f32,
    pub find: Option<FindState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SidebarTab {
    Contents,
    Bookmarks,
}

/// A text selection, stored as glyph indices into the page's text layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    /// Inclusive glyph range, independent of drag direction.
    pub fn range(&self) -> (usize, usize) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

pub(crate) struct SettingsState {
    pub namespace: Entity<InputState>,
    pub bucket: Entity<InputState>,
    pub prefix: Entity<InputState>,
    pub access_key: Entity<InputState>,
    pub secret_key: Entity<InputState>,
    pub auto_sync: bool,
    pub font_family: Entity<SelectState<SearchableVec<SharedString>>>,
    /// Keeps the font-family select wired to the app while Settings is open.
    pub _font_family_subscription: Subscription,
}

pub struct GenesisApp {
    pub(crate) db: Db,
    pub(crate) paths: AppPaths,
    pub(crate) renderer: PdfRenderer,
    pub(crate) bucket: BucketSync,
    pub(crate) library: Vec<LibraryEntry>,
    /// The whole library, before the title search is applied.
    pub(crate) library_all: Vec<LibraryEntry>,
    pub(crate) library_search: Entity<InputState>,
    pub(crate) library_query: String,
    pub(crate) library_page: usize,
    pub(crate) view: View,
    pub(crate) reader: Option<ReaderState>,
    pub(crate) settings: Option<SettingsState>,
    pub(crate) status: Option<Status>,
    pub(crate) bucket_config: BucketConfig,
    /// The interface font currently applied (possibly a Settings preview).
    pub(crate) font: FontConfig,
    /// Every installed family, plus the configured one, for the font picker.
    pub(crate) font_families: Vec<SharedString>,
    pub(crate) sync_running: bool,
    pub(crate) thumbnails: HashMap<String, Arc<RenderImage>>,
    thumbnail_service: ThumbnailService,
    requested_thumbnails: HashSet<String>,
    focus_handle: FocusHandle,
    generation: u64,
    status_sequence: u64,
}

impl GenesisApp {
    pub fn new(
        paths: AppPaths,
        db: Db,
        initial_pdf: Option<PathBuf>,
        open_urls: UnboundedReceiver<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let library_all = db.list_library().unwrap_or_default();
        let library = library_all.clone();
        let library_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search titles…"));
        cx.subscribe(&library_search, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.library_query = input.read(cx).value().to_string();
                this.apply_library_filter();
                this.library_page = 0;
                this.prune_thumbnails();
                this.enqueue_thumbnails();
                cx.notify();
            }
        })
        .detach();
        let bucket_config = BucketConfig::load(&db).unwrap_or_default();
        let font = FontConfig::load(&db).unwrap_or_default();
        let font_families = available_font_families(cx, &font.family);
        let (renderer, render_events) = PdfRenderer::start();
        let (bucket, sync_events) = BucketSync::start();
        let (thumbnail_service, thumbnail_events) = ThumbnailService::start();

        Self::spawn_render_pump(render_events, window, cx);
        Self::spawn_sync_pump(sync_events, window, cx);
        Self::spawn_thumbnail_pump(thumbnail_events, window, cx);
        Self::spawn_open_url_pump(open_urls, window, cx);

        cx.observe_window_bounds(window, |this, window, cx| {
            this.handle_resize(window, cx);
        })
        .detach();

        let mut app = Self {
            db,
            paths,
            renderer,
            bucket,
            library,
            library_all,
            library_search,
            library_query: String::new(),
            library_page: 0,
            view: View::Library,
            reader: None,
            settings: None,
            status: None,
            bucket_config,
            font,
            font_families,
            sync_running: false,
            thumbnails: HashMap::new(),
            thumbnail_service,
            requested_thumbnails: HashSet::new(),
            focus_handle: cx.focus_handle(),
            generation: 0,
            status_sequence: 0,
        };
        if let Some(path) = initial_pdf {
            app.import_paths(vec![path], window, cx);
        }
        app.enqueue_thumbnails();
        if app.bucket_config.auto_sync && app.bucket_config.validate().is_ok() {
            app.start_sync(window, cx);
        }
        app.spawn_auto_sync(window, cx);
        app
    }

    /// Re-run the bucket sync every few minutes while auto sync is on.
    fn spawn_auto_sync(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(5 * 60))
                    .await;
                let updated = this.update_in(cx, |app, window, cx| {
                    if app.bucket_config.auto_sync
                        && !app.sync_running
                        && app.bucket_config.validate().is_ok()
                    {
                        app.start_sync(window, cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_render_pump(mut events: PdfEvents, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(outcome) = events.next().await {
                let updated =
                    this.update_in(cx, |app, window, cx| app.handle_render(outcome, window, cx));
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_sync_pump(mut events: SyncEvents, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated = this.update_in(cx, |app, _window, cx| app.handle_sync(event, cx));
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Files opened through the OS (e.g. Finder's "Open With") arrive as
    /// `file://` URLs and are imported just like files opened in-app.
    fn spawn_open_url_pump(
        mut urls: UnboundedReceiver<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(url) = urls.recv().await {
                let Some(path) = file_url_to_path(&url) else {
                    continue;
                };
                let updated = this.update_in(cx, |app, window, cx| {
                    app.import_paths(vec![path], window, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_thumbnail_pump(
        mut events: ThumbnailEvents,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(thumbnail) = events.next().await {
                let updated = this.update_in(cx, |app, _window, cx| {
                    // A thumbnail can finish after its document was removed or
                    // after the library moved to another page.
                    let (start, end) = app.library_page_bounds();
                    if !app.library[start..end]
                        .iter()
                        .any(|entry| entry.document.id == thumbnail.document_id)
                    {
                        return;
                    }
                    app.thumbnails
                        .insert(thumbnail.document_id, thumbnail.image);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn reload_library(&mut self) {
        self.library_all = self.db.list_library().unwrap_or_default();
        self.apply_library_filter();
        self.clamp_library_page();
        self.prune_thumbnails();
        self.enqueue_thumbnails();
    }

    /// Rebuild the visible list from the full library and the current query.
    fn apply_library_filter(&mut self) {
        self.library = filter_library(&self.library_all, &self.library_query);
    }

    pub(crate) fn library_page_count(&self) -> usize {
        self.library.len().div_ceil(LIBRARY_PAGE_SIZE).max(1)
    }

    pub(crate) fn library_page_bounds(&self) -> (usize, usize) {
        let start = (self.library_page * LIBRARY_PAGE_SIZE).min(self.library.len());
        let end = (start + LIBRARY_PAGE_SIZE).min(self.library.len());
        (start, end)
    }

    pub(crate) fn clamp_library_page(&mut self) {
        self.library_page = self.library_page.min(self.library_page_count() - 1);
    }

    pub(crate) fn change_library_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let last = self.library_page_count() as isize - 1;
        let next = (self.library_page as isize + delta).clamp(0, last) as usize;
        if next != self.library_page {
            self.library_page = next;
            self.prune_thumbnails();
            self.enqueue_thumbnails();
            cx.notify();
        }
    }

    /// Delete a document's database row, local PDF and cached cover.
    pub(crate) fn remove_document_now(&mut self, document: &Document, cx: &mut Context<Self>) {
        let mut warning = None;
        // Every bucket key this document may occupy: its current key plus both
        // ends of a rename that has not finished yet.
        let mut keys: Vec<String> = document.remote_key.clone().into_iter().collect();
        match self.db.pending_rename(&document.id) {
            Ok(Some((old_key, new_key))) => {
                keys.push(old_key);
                keys.push(new_key);
            }
            Ok(None) => {}
            Err(error) => {
                warning = Some(format!("could not read the pending rename: {error}"));
            }
        }
        keys.sort();
        keys.dedup();

        if let Err(error) = self.db.remove_document(&document.id) {
            self.set_status(
                format!("Could not remove “{}”: {error}", document.title),
                StatusKind::Error,
                cx,
            );
            return;
        }

        for key in keys {
            // Mark it before the bucket request: if that fails or the app
            // quits, the next sync retries the deletion instead of
            // re-downloading the file.
            if let Err(error) = self.db.mark_object_deleted(&key) {
                warning.get_or_insert_with(|| {
                    format!("could not remember to delete {key} from the bucket: {error}")
                });
            }
            self.bucket
                .delete(self.bucket_config.clone(), self.db.clone(), key);
        }

        match std::fs::remove_file(&document.local_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warning = Some(format!("could not delete {}: {error}", document.local_path));
            }
        }
        let cover = self.paths.covers_dir.join(format!("{}.png", document.id));
        if let Err(error) = std::fs::remove_file(&cover)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warning.get_or_insert_with(|| format!("could not delete {}: {error}", cover.display()));
        }

        self.thumbnails.remove(&document.id);
        self.requested_thumbnails.remove(&document.id);
        self.reload_library();

        match warning {
            Some(warning) => self.set_status(
                format!(
                    "Removed “{}” from the library, but {warning}.",
                    document.title
                ),
                StatusKind::Error,
                cx,
            ),
            None => self.set_status(
                format!("Removed “{}” from the library.", document.title),
                StatusKind::Success,
                cx,
            ),
        }
    }

    /// Rename a document locally and, when it is synced, in the bucket as well.
    /// The bucket rename is stored first so a failed request is retried by the
    /// next sync instead of being lost.
    pub(crate) fn rename_document_now(
        &mut self,
        document: &Document,
        input: &str,
        cx: &mut Context<Self>,
    ) {
        let name = normalize_document_name(input);
        if name.is_empty() {
            self.set_status("A document name cannot be empty.", StatusKind::Error, cx);
            return;
        }
        // Read the current row: a queued rename or a double submit may have
        // changed it since the caller captured the document.
        let current = self.db.get_document(&document.id).ok().flatten();
        let (title, file_name, remote_key) = match current {
            Some(current) => (current.title, current.file_name, current.remote_key),
            None => (
                document.title.clone(),
                document.file_name.clone(),
                document.remote_key.clone(),
            ),
        };
        if name == title && file_name == format!("{name}.pdf") {
            return;
        }
        let file_name = format!("{name}.pdf");
        if let Err(error) = self.db.rename_document(&document.id, &name, &file_name) {
            self.set_status(
                format!("Could not rename “{}”: {error}", document.title),
                StatusKind::Error,
                cx,
            );
            return;
        }

        if let Some(old_key) = remote_key {
            let new_key = self.bucket_config.object_key(&file_name);
            if let Err(error) = self
                .db
                .mark_pending_rename(&document.id, &old_key, &new_key)
            {
                self.set_status(
                    format!("Renamed locally, but could not queue the bucket rename: {error}"),
                    StatusKind::Error,
                    cx,
                );
            } else {
                self.bucket.rename(
                    self.bucket_config.clone(),
                    self.db.clone(),
                    document.id.clone(),
                    old_key,
                    new_key,
                );
            }
        }

        self.reload_library();
        self.set_status(format!("Renamed to “{name}”."), StatusKind::Success, cx);
    }

    /// Keep only the covers the current library page can show. Only one page
    /// is visible at a time, so caching every cover in the library would grow
    /// with the library for no benefit.
    fn prune_thumbnails(&mut self) {
        let (start, end) = self.library_page_bounds();
        let visible: HashSet<String> = self.library[start..end]
            .iter()
            .map(|entry| entry.document.id.clone())
            .collect();
        self.thumbnails.retain(|id, _| visible.contains(id));
        self.requested_thumbnails.retain(|id| visible.contains(id));
    }

    fn enqueue_thumbnails(&mut self) {
        let (start, end) = self.library_page_bounds();
        for entry in &self.library[start..end] {
            let document_id = entry.document.id.clone();
            if self.thumbnails.contains_key(&document_id)
                || !self.requested_thumbnails.insert(document_id.clone())
            {
                continue;
            }
            tracing::debug!(%document_id, "queueing cover thumbnail");
            self.thumbnail_service.request(
                &document_id,
                PathBuf::from(&entry.document.local_path),
                self.paths.covers_dir.clone(),
            );
        }
    }

    pub(crate) fn set_status(
        &mut self,
        text: impl Into<SharedString>,
        kind: StatusKind,
        cx: &mut Context<Self>,
    ) {
        let text: SharedString = text.into();
        self.status = Some(Status {
            text: text.clone(),
            kind,
        });
        self.status_sequence += 1;
        let sequence = self.status_sequence;
        let timeout = if kind == StatusKind::Error { 12 } else { 6 };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(timeout))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.status_sequence == sequence {
                    app.status = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn open_document(
        &mut self,
        document: Document,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = PathBuf::from(&document.local_path);
        if !path.exists() {
            self.set_status(
                format!("File is missing: {}", document.local_path),
                StatusKind::Error,
                cx,
            );
            return;
        }
        let reading = self.db.reading_state(&document.id).unwrap_or_default();
        let page_count = document.page_count.unwrap_or(0);
        let page = if page_count > 0 {
            reading.page.min(page_count.saturating_sub(1))
        } else {
            reading.page
        };
        let _ = self.db.touch_opened(&document.id);
        let bookmarks = self.db.bookmarks(&document.id).unwrap_or_default();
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
            tile_spans: Vec::new(),
            tile_count: 0,
            requested_tiles: HashSet::new(),
            aspects: Vec::new(),
            page_aspect: 1.32,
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
            scroll_handle: ScrollHandle::new(),
            last_scroll_turn: None,
            last_scroll_event: None,
            scroll_to_bottom_pending: false,
            last_turn_direction: 0,
            text: Arc::new(Vec::new()),
            selection: None,
            selecting: false,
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

    pub(crate) fn request_page_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let viewport_width = f32::from(window.bounds().size.width);
        let sidebar_width = if reader.show_sidebar {
            reader.sidebar_width
        } else {
            0.0
        };
        let available = (viewport_width - READER_PADDING - sidebar_width).max(320.0);
        let logical_width = available * reader.zoom;
        let scale = window.scale_factor();
        let render_width = (logical_width * scale)
            .round()
            .clamp(64.0, MAX_RENDER_WIDTH as f32) as u32;
        let aspect = reader.page_aspect.max(0.05);
        reader.requested_logical_width = logical_width;
        reader.display_width = logical_width;
        reader.display_height = logical_width * aspect;

        if reader.requested_width != render_width {
            reader.requested_width = render_width;
            reader.tiles.clear();
            reader.requested_tiles.clear();
            reader.tile_spans.clear();
            let scaled_height = aspect * render_width as f32;
            let tile_height = tile_height_for(render_width) as f32;
            let count = (scaled_height / tile_height).ceil().max(1.0) as u32;
            reader.tile_count = count;
            reader.tiles.resize(count as usize, None);
            for index in 0..count {
                let top = index as f32 * tile_height;
                let bottom = ((index + 1) as f32 * tile_height).min(scaled_height);
                reader
                    .tile_spans
                    .push((top / scaled_height, bottom / scaled_height));
            }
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
            if width == 0 || reader.tile_count == 0 {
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

    fn handle_render(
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
                            .unwrap_or(1.32);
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

    fn handle_sync(&mut self, event: SyncEvent, cx: &mut Context<Self>) {
        match event {
            SyncEvent::Status(message) => {
                self.set_status(message, StatusKind::Info, cx);
            }
            SyncEvent::Progress { done, total, label } => {
                self.status_sequence += 1;
                self.status = Some(Status {
                    text: format!("{label} · {done}/{total}").into(),
                    kind: StatusKind::Info,
                });
                cx.notify();
            }
            SyncEvent::Downloaded { title, .. } => {
                self.reload_library();
                self.set_status(format!("Downloaded {title}"), StatusKind::Success, cx);
            }
            SyncEvent::Uploaded { key, .. } => {
                self.reload_library();
                self.set_status(format!("Uploaded {key}"), StatusKind::Success, cx);
            }
            SyncEvent::Deleted { key } => {
                self.set_status(
                    format!("Deleted {key} from the bucket"),
                    StatusKind::Success,
                    cx,
                );
            }
            SyncEvent::Renamed {
                document_id: _,
                old_key,
                new_key,
            } => {
                self.reload_library();
                self.set_status(
                    format!("Renamed {old_key} to {new_key} in the bucket"),
                    StatusKind::Success,
                    cx,
                );
            }
            SyncEvent::Finished {
                downloaded,
                uploaded,
                skipped,
                failed,
            } => {
                self.sync_running = false;
                self.reload_library();
                let message = format!(
                    "Sync finished · {downloaded} downloaded · {uploaded} uploaded · \
                     {skipped} up to date · {failed} failed"
                );
                self.set_status(
                    message,
                    if failed > 0 {
                        StatusKind::Error
                    } else {
                        StatusKind::Success
                    },
                    cx,
                );
            }
            SyncEvent::Failed(message) => {
                self.set_status(message, StatusKind::Error, cx);
            }
        }
    }

    fn handle_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Reader {
            return;
        }
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let viewport_width = f32::from(window.bounds().size.width);
        let sidebar_width = if reader.show_sidebar {
            reader.sidebar_width
        } else {
            0.0
        };
        let available = (viewport_width - READER_PADDING - sidebar_width).max(320.0);
        let logical_width = available * reader.zoom;
        let wanted = (logical_width * window.scale_factor()).round() as u32;
        if (wanted as i64 - reader.requested_width as i64).abs() > 32 {
            self.request_page_render(window, cx);
        }
    }

    /// Render the neighbouring pages while the reader is idle, so turning a
    /// page usually costs only a channel round-trip.
    pub(crate) fn change_page(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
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
            reader.selection = None;
            reader.requested_width = 0;
            reader.loading = true;
            reader.scroll_handle = ScrollHandle::new();
            reader.scroll_to_bottom_pending = delta < 0;
        }
        self.persist_progress();
        self.request_page_render(window, cx);
        cx.notify();
    }

    pub(crate) fn jump_to_page(&mut self, page: u32, window: &mut Window, cx: &mut Context<Self>) {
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
            reader.selection = None;
            reader.requested_width = 0;
            reader.loading = true;
            reader.scroll_handle = ScrollHandle::new();
            reader.scroll_to_bottom_pending = false;
        }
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
                .db
                .save_reading_state(&reader.document.id, reader.page, reader.zoom);
        }
    }

    pub(crate) fn back_to_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Leaving Settings without saving drops any font preview.
        if self.settings.is_some() {
            let saved = FontConfig::load(&self.db).unwrap_or_default();
            if saved != self.font {
                self.font = saved;
                self.apply_font(cx);
            }
        }
        self.persist_progress();
        self.view = View::Library;
        self.reader = None;
        // Drop any queued page rasterization for the document being closed.
        self.renderer.viewport("", 0, 0, 1, 0);
        self.settings = None;
        self.reload_library();
        self.reader_focus(window, cx);
        cx.notify();
    }

    /// Push the current interface font into the GPUI Kit theme. The root view
    /// and the window's rem size are set from `self.font` while rendering.
    pub(crate) fn apply_font(&mut self, cx: &mut Context<Self>) {
        theme::set_font(self.font.family.clone(), self.font.size, cx);
        cx.notify();
    }

    /// Increase or decrease the interface font size, previewing immediately.
    pub(crate) fn change_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let font = self.font.with_size_offset(delta);
        if font.size != self.font.size {
            self.font = font;
            self.apply_font(cx);
        }
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bucket_config = BucketConfig::load(&self.db).unwrap_or_default();
        self.font = FontConfig::load(&self.db).unwrap_or_default();
        self.apply_font(cx);
        let config = self.bucket_config.clone();

        let families = self.font_families.clone();
        let selected = families
            .iter()
            .position(|family| *family == self.font.family);
        let font_family = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(families),
                selected.map(|index| IndexPath::default().row(index)),
                window,
                cx,
            )
            .searchable(true)
        });
        let _font_family_subscription = cx.subscribe(
            &font_family,
            |this, _, event: &SelectEvent<SearchableVec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(family)) = event {
                    this.font.family = family.clone();
                    this.apply_font(cx);
                }
            },
        );

        self.settings = Some(SettingsState {
            namespace: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("your-name or org")
                    .default_value(config.namespace)
            }),
            bucket: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("my-bucket")
                    .default_value(config.bucket)
            }),
            prefix: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("pdfs")
                    .default_value(config.prefix)
            }),
            access_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("HFAK…")
                    .default_value(config.access_key)
            }),
            secret_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("S3 secret key")
                    .default_value(config.secret_key)
                    .masked(true)
            }),
            auto_sync: config.auto_sync,
            font_family,
            _font_family_subscription,
        });
        self.view = View::Settings;
        cx.notify();
    }

    pub(crate) fn collect_bucket_config(&self, cx: &App) -> BucketConfig {
        match self.settings.as_ref() {
            Some(settings) => BucketConfig {
                namespace: settings.namespace.read(cx).value().trim().to_string(),
                bucket: settings.bucket.read(cx).value().trim().to_string(),
                prefix: settings.prefix.read(cx).value().trim().to_string(),
                access_key: settings.access_key.read(cx).value().trim().to_string(),
                secret_key: settings.secret_key.read(cx).value().trim().to_string(),
                auto_sync: settings.auto_sync,
            },
            None => self.bucket_config.clone(),
        }
    }

    pub(crate) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        let result = config
            .save(&self.db)
            .and_then(|()| self.font.save(&self.db));
        match result {
            Ok(()) => {
                self.bucket_config = BucketConfig::from_db(&self.db).unwrap_or(config);
                self.font = FontConfig::load(&self.db).unwrap_or_default();
                self.set_status("Settings saved.", StatusKind::Success, cx);
                self.view = View::Library;
                self.settings = None;
            }
            Err(error) => {
                self.set_status(
                    format!("Could not save settings: {error}"),
                    StatusKind::Error,
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn start_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_running {
            return;
        }
        let config = self.collect_bucket_config(cx);
        if let Err(message) = config.validate() {
            self.set_status(message, StatusKind::Error, cx);
            if self.settings.is_none() {
                self.open_settings(window, cx);
            } else {
                self.view = View::Settings;
                cx.notify();
            }
            return;
        }
        self.bucket_config = config.clone();
        let _ = config.save(&self.db);
        self.sync_running = true;
        self.set_status("Contacting the bucket…", StatusKind::Info, cx);
        self.bucket
            .sync(config, self.db.clone(), self.paths.library_dir.clone());
    }

    pub(crate) fn test_connection(&mut self, cx: &mut Context<Self>) {
        let config = self.collect_bucket_config(cx);
        if let Err(message) = config.validate() {
            self.set_status(message, StatusKind::Error, cx);
            return;
        }
        self.set_status("Testing the bucket connection…", StatusKind::Info, cx);
        self.bucket.test_connection(config);
    }

    pub(crate) fn pick_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The native file dialog runs its own event loop. Calling it directly
        // from a click handler would re-enter the app while GPUI still holds a
        // mutable borrow, so open it from a task instead.
        cx.spawn_in(window, async move |this, cx| {
            let picked = rfd::AsyncFileDialog::new()
                .add_filter("PDF", &["pdf"])
                .pick_files()
                .await;
            let Some(files) = picked else {
                return;
            };
            let paths: Vec<PathBuf> = files
                .into_iter()
                .map(|file| file.path().to_path_buf())
                .collect();
            let _ = this.update_in(cx, |app, window, cx| app.import_paths(paths, window, cx));
        })
        .detach();
    }

    pub(crate) fn handle_file_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.import_paths(paths.paths().to_vec(), window, cx);
    }

    pub(crate) fn import_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pdfs: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
            })
            .collect();
        if pdfs.is_empty() {
            self.set_status("Drop a PDF file to add it.", StatusKind::Info, cx);
            return;
        }
        for path in pdfs {
            let library_dir = self.paths.library_dir.clone();
            let db = self.db.clone();
            let display_name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { import_pdf_file(&path, &library_dir, &db) })
                    .await;
                let _ = this.update_in(cx, |app, window, cx| match result {
                    Ok(document) => {
                        app.reload_library();
                        app.open_document(document, window, cx);
                    }
                    Err(error) => {
                        app.set_status(
                            format!("Could not import {display_name}: {error:#}"),
                            StatusKind::Error,
                            cx,
                        );
                    }
                });
            })
            .detach();
        }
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

    fn handle_copy_selection(
        &mut self,
        _: &CopySelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_selection(cx);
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

    fn handle_find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(window, cx);
    }

    /// Show the find bar and focus its input.
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in document…"));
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
            selection_text(&reader.text, start, end)
        };
        if copied.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        self.set_status(
            format!("Copied {} characters", copied.chars().count()),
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
            let previous_event = reader.last_scroll_event.replace(now);
            // A turn is followed by the edge of the new page. Wait until that
            // page has actually been scrolled away from the edge (or the
            // gesture paused), so one flick cannot flip several pages, while
            // a long gesture can still turn again after reading a page.
            let paused = previous_event
                .is_none_or(|event| now.duration_since(event) >= Duration::from_millis(220));
            let delta_y = match event.delta {
                ScrollDelta::Pixels(point) => f32::from(point.y),
                ScrollDelta::Lines(point) => point.y * 40.0,
            };
            if delta_y == 0.0 {
                return;
            }
            let offset = reader.scroll_handle.offset().y;
            let max = reader.scroll_handle.max_offset().y;
            // Judge the edge the scroll is heading for, so the page turns on
            // the event that reaches it rather than one event later.
            let projected = (offset + px(delta_y)).clamp(-max, px(0.));
            let at_top = projected >= px(-1.);
            let at_bottom = projected <= -max + px(1.);
            let wants = if delta_y < 0.0 && at_bottom {
                Some(1)
            } else if delta_y > 0.0 && at_top {
                Some(-1)
            } else {
                None
            };
            let continuing = wants == Some(reader.last_turn_direction);
            let left_edge = !continuing
                || paused
                || match wants {
                    // Only a page with real room to scroll can re-arm by being
                    // traversed; a short page needs the gesture to pause.
                    Some(1) => max > px(96.) && offset < px(-48.),
                    Some(-1) => max > px(96.) && offset > -max + px(48.),
                    _ => true,
                };
            let cooling_down = continuing
                && reader
                    .last_scroll_turn
                    .is_some_and(|last| now.duration_since(last) < Duration::from_millis(150));
            let turn = if left_edge && !cooling_down {
                wants
            } else {
                None
            };
            if let Some(direction) = turn {
                reader.last_scroll_turn = Some(now);
                reader.last_turn_direction = direction;
            }
            tracing::trace!(
                delta_y,
                offset = f32::from(offset),
                max = f32::from(max),
                at_top,
                at_bottom,
                ?turn,
                "scroll"
            );
            turn
        };
        if let Some(delta) = turn {
            self.change_page(delta, window, cx);
        }
        self.request_visible_tiles(window);
    }

    fn handle_next_page(&mut self, _: &NextPage, window: &mut Window, cx: &mut Context<Self>) {
        self.change_page(1, window, cx);
    }

    fn handle_prev_page(&mut self, _: &PrevPage, window: &mut Window, cx: &mut Context<Self>) {
        self.change_page(-1, window, cx);
    }

    fn handle_first_page(&mut self, _: &FirstPage, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_to_page(0, window, cx);
    }

    fn handle_last_page(&mut self, _: &LastPage, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_to_page(u32::MAX, window, cx);
    }

    fn handle_zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        self.change_zoom(1.18, window, cx);
    }

    fn handle_zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        self.change_zoom(0.85, window, cx);
    }

    fn handle_zoom_reset(&mut self, _: &ZoomReset, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_zoom(window, cx);
    }

    fn handle_toggle_bookmark(
        &mut self,
        _: &ToggleBookmark,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_bookmark(cx);
    }

    fn handle_toggle_bookmarks_panel(
        &mut self,
        _: &ToggleBookmarksPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(SidebarTab::Bookmarks, window, cx);
    }

    fn handle_toggle_contents_panel(
        &mut self,
        _: &ToggleContentsPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(SidebarTab::Contents, window, cx);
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
        match self.db.toggle_bookmark(&document_id, page) {
            Ok(true) => self.set_status(
                format!("Bookmarked page {}", page + 1),
                StatusKind::Success,
                cx,
            ),
            Ok(false) => self.set_status(
                format!("Removed bookmark on page {}", page + 1),
                StatusKind::Info,
                cx,
            ),
            Err(error) => self.set_status(
                format!("Could not update bookmark: {error}"),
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
        if let Err(error) = self.db.remove_bookmark(&document_id, page) {
            self.set_status(
                format!("Could not remove bookmark: {error}"),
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
        reader.bookmarks = self.db.bookmarks(&reader.document.id).unwrap_or_default();
    }

    fn handle_open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_pdf(window, cx);
    }

    fn handle_open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(window, cx);
    }

    fn handle_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        self.show_about(window, cx);
    }

    pub(crate) fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, |dialog, _, _| {
            dialog.w(px(340.)).content(|content, _, _| {
                content.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_4()
                        .py_3()
                        .child(img(crate::assets::APP_ICON).w(px(96.)).h(px(96.)))
                        .child(
                            div()
                                .font_family(theme::SERIF)
                                .text_size(theme::rem(30.))
                                .line_height(theme::rem(32.))
                                .child("Genesis"),
                        )
                        .child(
                            div()
                                .text_size(theme::rem(12.5))
                                .line_height(theme::rem(19.))
                                .text_color(theme::muted())
                                .child(format!(
                                    "Version {} ({})",
                                    build_info::VERSION,
                                    build_info::COMMIT
                                )),
                        )
                        .child(
                            div()
                                .text_size(theme::rem(12.5))
                                .line_height(theme::rem(19.))
                                .text_color(theme::faint())
                                .child("A quiet, local-first PDF reader."),
                        ),
                )
            })
        });
    }

    fn handle_sync_action(&mut self, _: &SyncNow, window: &mut Window, cx: &mut Context<Self>) {
        self.start_sync(window, cx);
    }

    fn handle_back(&mut self, _: &BackToLibrary, window: &mut Window, cx: &mut Context<Self>) {
        self.back_to_library(window, cx);
    }

    fn handle_toggle_fullscreen(
        &mut self,
        _: &ToggleFullscreen,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        window.toggle_fullscreen();
    }

    fn handle_quit(&mut self, _: &Quit, _window: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }
}

impl Render for GenesisApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Every design length is in rems, so the chosen font size scales the
        // whole interface, GPUI Kit components included.
        window.set_rem_size(px(self.font.size));

        let content = match self.view {
            View::Library => self.render_library(window, cx).into_any_element(),
            View::Reader => self.render_reader(window, cx).into_any_element(),
            View::Settings => self.render_settings(window, cx).into_any_element(),
        };

        let key_context = match self.view {
            View::Library => "Library",
            View::Reader => "Reader",
            View::Settings => "Settings",
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme::paper())
            .font_family(self.font.family.clone())
            .text_color(theme::ink())
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .on_drop(cx.listener(Self::handle_file_drop))
            .on_action(cx.listener(Self::handle_next_page))
            .on_action(cx.listener(Self::handle_prev_page))
            .on_action(cx.listener(Self::handle_first_page))
            .on_action(cx.listener(Self::handle_last_page))
            .on_action(cx.listener(Self::handle_zoom_in))
            .on_action(cx.listener(Self::handle_zoom_out))
            .on_action(cx.listener(Self::handle_zoom_reset))
            .on_action(cx.listener(Self::handle_toggle_bookmark))
            .on_action(cx.listener(Self::handle_toggle_bookmarks_panel))
            .on_action(cx.listener(Self::handle_toggle_contents_panel))
            .on_action(cx.listener(Self::handle_copy_selection))
            .on_action(cx.listener(Self::handle_find))
            .on_action(cx.listener(Self::handle_open_file))
            .on_action(cx.listener(Self::handle_open_settings))
            .on_action(cx.listener(Self::handle_about))
            .on_action(cx.listener(Self::handle_sync_action))
            .on_action(cx.listener(Self::handle_back))
            .on_action(cx.listener(Self::handle_toggle_fullscreen))
            .on_action(cx.listener(Self::handle_quit))
            .child(content)
    }
}

/// Installed font families, sorted, with the configured family kept even if
/// it is no longer installed so the picker can still show it.
fn available_font_families(cx: &App, current: &SharedString) -> Vec<SharedString> {
    let mut families: Vec<SharedString> = cx
        .text_system()
        .all_font_names()
        .into_iter()
        .map(SharedString::from)
        .collect();
    if !families.iter().any(|family| family == current) {
        families.push(current.clone());
    }
    families.sort();
    families.dedup();
    families
}

fn visible_tile_range(reader: &ReaderState, viewport_height: f32) -> (u32, u32) {
    tile_range_for(
        &reader.tile_spans,
        reader.display_height,
        (-f32::from(reader.scroll_handle.offset().y)).max(0.0),
        viewport_height,
        reader.tile_count,
    )
}

fn tile_range_for(
    tile_spans: &[(f32, f32)],
    display_height: f32,
    offset: f32,
    viewport_height: f32,
    tile_count: u32,
) -> (u32, u32) {
    if tile_count == 0 {
        return (0, 0);
    }
    let total = display_height.max(1.0);
    // The page column sits inside the scroll area's 36px vertical padding.
    let top = (offset - 36.0).max(0.0);
    let bottom = (top + viewport_height.max(1.0)).min(total);
    let mut first = None;
    let mut last = 0;
    for (index, (span_top, span_bottom)) in tile_spans.iter().enumerate() {
        let tile_top = span_top * total;
        let tile_bottom = span_bottom * total;
        if tile_bottom > top && tile_top < bottom {
            first.get_or_insert(index as u32);
            last = index as u32;
        }
    }
    let Some(first) = first else {
        return (0, tile_count.saturating_sub(1).min(1));
    };
    // No extra margin: a tile is expensive to rasterize and big to keep, so
    // only the ones actually on screen are requested and retained.
    (first.min(tile_count - 1), last.min(tile_count - 1))
}

fn filter_library(entries: &[LibraryEntry], query: &str) -> Vec<LibraryEntry> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return entries.to_vec();
    }
    entries
        .iter()
        .filter(|entry| entry.document.title.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = urlencoding::decode(rest).ok()?;
    Some(PathBuf::from(decoded.into_owned()))
}

#[cfg(test)]
mod tests {
    use super::{
        LibraryEntry, READER_PADDING, SIDEBAR_MIN_WIDTH, clamp_sidebar_width, file_url_to_path,
        filter_library, tile_range_for,
    };
    use crate::db::{Document, ReadingState};
    use std::path::PathBuf;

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
    fn file_urls_become_paths() {
        assert_eq!(
            file_url_to_path("file:///Users/me/My%20Book.pdf"),
            Some(PathBuf::from("/Users/me/My Book.pdf"))
        );
        assert_eq!(
            file_url_to_path("file://localhost/tmp/a.pdf"),
            Some(PathBuf::from("/tmp/a.pdf"))
        );
        assert_eq!(file_url_to_path("https://example.com/a.pdf"), None);
    }

    fn entry(title: &str) -> LibraryEntry {
        LibraryEntry {
            document: Document {
                id: title.to_lowercase().replace(' ', "-"),
                title: title.to_string(),
                file_name: format!("{title}.pdf"),
                local_path: format!("/tmp/{title}.pdf"),
                size_bytes: 1,
                page_count: None,
                remote_key: None,
                created_at: 0,
                updated_at: 0,
                last_opened_at: None,
            },
            reading: ReadingState::default(),
        }
    }

    #[test]
    fn visible_tile_range_follows_the_scroll_offset() {
        let spans: Vec<(f32, f32)> = (0..10)
            .map(|index| (index as f32 / 10.0, (index + 1) as f32 / 10.0))
            .collect();

        // At the top, tiles 0 and 1 are visible.
        assert_eq!(tile_range_for(&spans, 1000.0, 0.0, 200.0, 10), (0, 1));
        // Halfway down, tiles 4-6 are visible.
        assert_eq!(tile_range_for(&spans, 1000.0, 536.0, 200.0, 10), (5, 6));
        // Beyond the end, fall back to the first tiles.
        assert_eq!(tile_range_for(&spans, 1000.0, 5000.0, 200.0, 10), (0, 1));
        assert_eq!(tile_range_for(&spans, 1000.0, 0.0, 200.0, 1), (0, 0));
    }

    #[test]
    fn library_search_matches_titles_case_insensitively() {
        let entries = vec![
            entry("Quantum Computation"),
            entry("Attention Is All You Need"),
            entry("The Art of War"),
        ];

        assert_eq!(filter_library(&entries, "").len(), 3);
        assert_eq!(filter_library(&entries, "   ").len(), 3);
        assert_eq!(filter_library(&entries, "quantum").len(), 1);
        assert_eq!(filter_library(&entries, "ALL").len(), 1);
        assert_eq!(filter_library(&entries, "art").len(), 1);
        assert!(filter_library(&entries, "nothing").is_empty());
    }
}
