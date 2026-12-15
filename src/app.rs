//! The root view and shared application state.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, ClickEvent, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, KeyBinding,
    RenderImage, ScrollDelta, ScrollEvent, ScrollHandle, SharedString, Subscription, Window,
    actions,
    component::{
        IndexPath, WindowExt as _,
        input::InputState,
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
    import::import_pdf_file,
    paths::AppPaths,
    pdf::{MAX_RENDER_WIDTH, PdfEvents, PdfRenderer, RenderOutcome},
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

pub(crate) struct ReaderState {
    pub document: Document,
    pub page: u32,
    pub page_count: u32,
    pub zoom: f32,
    pub generation: u64,
    pub image: Option<Arc<RenderImage>>,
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
    prefetched_around: Option<(u32, u32)>,
    pub sidebar_tab: SidebarTab,
    pub show_sidebar: bool,
    /// Width of the sidebar when shown, in logical pixels.
    pub sidebar_width: f32,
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
        let library = db.list_library().unwrap_or_default();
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
        self.library = self.db.list_library().unwrap_or_default();
        self.clamp_library_page();
        self.prune_thumbnails();
        self.enqueue_thumbnails();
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
            image: None,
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
            prefetched_around: None,
            sidebar_tab: SidebarTab::Contents,
            show_sidebar: false,
            sidebar_width: SIDEBAR_WIDTH,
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
        // Lay the page out at its target width right away; the rendered bitmap
        // may be capped below that on large windows or at high zoom.
        let aspect = if reader.display_width > 0.0 && reader.display_height > 0.0 {
            reader.display_height / reader.display_width
        } else {
            1.32
        };
        let logical_changed = (reader.display_width - logical_width).abs() > 0.5;
        reader.requested_logical_width = logical_width;
        if logical_changed {
            reader.display_width = logical_width;
            reader.display_height = logical_width * aspect;
        }
        if reader.requested_width == render_width && (reader.image.is_some() || reader.loading) {
            if logical_changed {
                cx.notify();
            }
            return;
        }
        reader.requested_width = render_width;
        reader.loading = true;
        reader.error = None;
        self.renderer.render(
            &reader.document.id,
            reader.generation,
            reader.page,
            render_width,
        );
        cx.notify();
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
                image,
                text,
                elapsed_ms,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id
                        && reader.generation == generation
                        && reader.page == page
                        && reader.requested_width == width
                });
                if matches {
                    let size = image.size(0);
                    let image_width = u32::from(size.width).max(1) as f32;
                    let image_height = u32::from(size.height) as f32;
                    if let Some(reader) = self.reader.as_mut() {
                        reader.display_width = reader.requested_logical_width;
                        reader.display_height = reader.display_width * image_height / image_width;
                        reader.image = Some(image);
                        reader.text = text;
                        reader.selection = None;
                        reader.loading = false;
                        reader.error = None;
                        if reader.scroll_to_bottom_pending {
                            reader.scroll_to_bottom_pending = false;
                            reader.scroll_handle.scroll_to_bottom();
                        }
                        tracing::debug!(page, width, elapsed_ms, "rendered PDF page");
                    }
                    self.prefetch_neighbors();
                }
            }
            RenderOutcome::Failed {
                doc_id,
                generation,
                page: _,
                message,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id && reader.generation == generation
                });
                if matches && let Some(reader) = self.reader.as_mut() {
                    reader.loading = false;
                    reader.error = Some(message);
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
    fn prefetch_neighbors(&mut self) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let width = reader.requested_width;
        if width == 0 || reader.loading || reader.prefetched_around == Some((reader.page, width)) {
            return;
        }
        let doc_id = reader.document.id.clone();
        let generation = reader.generation;
        let page = reader.page;
        let page_count = reader.page_count;
        if let Some(previous) = page.checked_sub(1) {
            self.renderer.prefetch(&doc_id, generation, previous, width);
        }
        if page + 1 < page_count {
            self.renderer.prefetch(&doc_id, generation, page + 1, width);
        }
        if let Some(reader) = self.reader.as_mut() {
            reader.prefetched_around = Some((page, width));
        }
    }

    pub(crate) fn change_page(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.active_toc = None;
        let max = reader.page_count.saturating_sub(1);
        let next = (reader.page as i64 + delta).clamp(0, max as i64) as u32;
        if next != reader.page {
            reader.page = next;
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

    pub(crate) fn on_copy_click(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_selection(cx);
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

fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = urlencoding::decode(rest).ok()?;
    Some(PathBuf::from(decoded.into_owned()))
}

#[cfg(test)]
mod tests {
    use super::{READER_PADDING, SIDEBAR_MIN_WIDTH, clamp_sidebar_width, file_url_to_path};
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
}
