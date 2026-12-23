//! The root state and shared application logic.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use rune::{
    AppHandle, FileDialogOptions, Key, KeyEvent, Pixels, PositionedText, SelectionChange, TextEdit,
    Tx,
};

use crate::{
    appearance::ThemePreference, fonts::FontConfig, library_view::LibraryView,
    update::UpdateController,
};
use genesis_core::{
    config::BucketConfig,
    db::{Bookmark, Document, Highlight, HighlightChange, HighlightColor, ranges_cover},
    library::{Library, LibraryEvent, LibraryEvents},
    llm::LlmConfig,
    preferences::Preferences,
};
use genesis_pdf::{
    page_layout::{DEFAULT_ASPECT, PageLayout},
    pdf::{MAX_RENDER_WIDTH, PageTone, PdfEvents, PdfRenderer, RenderOutcome, SearchMatch},
    text_flow::{TextFlow, inferred_break},
    text_layer::{PageRect, TextGlyph},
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

/// Height of the reader toolbar, in design pixels.
pub(crate) const READER_TOOLBAR_HEIGHT: f32 = 56.0;

/// Height of the find bar when it is open, in design pixels.
pub(crate) const READER_FIND_BAR_HEIGHT: f32 = 42.0;

/// Vertical space in the reader's scroll content above the page: the scroll
/// area's own padding. The toolbar and find bar are laid out above it.
pub(crate) fn reader_top_padding(scale: f32) -> f32 {
    36.0 * scale
}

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
}

/// The settings modal's categories, in sidebar order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    #[default]
    Appearance,
    Assistant,
    Sync,
    Updates,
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

/// An action a toast button can take, continuing the update flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastAction {
    /// Download and install the available update.
    Install,
    /// Start the freshly installed build.
    Restart,
}

/// A transient message shown in the bottom-right corner of the window.
#[derive(Clone, Debug)]
pub(crate) struct Toast {
    pub message: String,
    pub kind: StatusKind,
    /// Toasts with an action stay until the user acts or dismisses them.
    pub action: Option<ToastAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SidebarTab {
    Contents,
    Bookmarks,
}

/// Version and revision of the running build, supplied by the binary.
#[derive(Clone, Debug)]
pub struct BuildInfo {
    /// The application version, from `Cargo.toml`.
    pub version: &'static str,
    /// The short commit hash of the build.
    pub commit: &'static str,
}

/// Everything the composition root hands to a new app window.
pub struct AppServices {
    /// The document library and bucket configuration.
    pub library: Library,
    /// Stored user preferences.
    pub prefs: Preferences,
    /// Progress and change notifications from the library worker.
    pub library_events: LibraryEvents,
    /// Version and revision of this build.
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

/// The reader's current text selection, kept for the copy/explain popup.
pub(crate) struct SelectionState {
    /// Byte range in the page's text layer.
    pub range: Range<usize>,
    /// Rectangle of the glyph at the selection's moving end.
    pub anchor: PageRect,
    /// A press is still extending the selection.
    pub dragging: bool,
}

/// The inline explanation card for a selected passage.
pub(crate) struct ExplainState {
    /// The selected passage.
    pub text: String,
    /// Glyph offset of the passage in the page text, for context windows.
    pub passage_offset: usize,
    /// Rectangle of the glyph the card is anchored to.
    pub anchor: PageRect,
    /// Page the passage was selected on.
    pub page: u32,
    /// Identifies this request; stale stream chunks are ignored.
    pub request_id: u64,
    pub status: ExplainStatus,
}

/// Where an explanation is in its request.
pub(crate) enum ExplainStatus {
    Loading,
    Done(String),
    Error(String),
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

    /// The glyph under a byte offset, if any.
    pub(crate) fn glyph_at(&self, byte: usize) -> Option<usize> {
        let index = self
            .glyph_ends
            .partition_point(|end| (*end as usize) <= byte);
        (index < self.glyph_ends.len()).then_some(index)
    }

    /// The inclusive glyph range overlapping a byte range. `None` when the
    /// range covers only inserted breaks, not glyphs.
    pub(crate) fn glyphs_in(&self, range: Range<usize>) -> Option<(usize, usize)> {
        if range.is_empty() {
            return None;
        }
        let first = self
            .glyph_ends
            .partition_point(|end| (*end as usize) <= range.start);
        let last = self
            .glyph_bytes
            .partition_point(|start| (*start as usize) < range.end)
            .checked_sub(1)?;
        (first <= last).then_some((first, last))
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
    /// Clickable link regions of the current page.
    pub links: Arc<Vec<genesis_pdf::links::PageLink>>,
    /// Selectable text layer over the rendered page.
    pub layer: Option<PageTextLayer>,
    pub sidebar_tab: SidebarTab,
    pub show_sidebar: bool,
    /// Width of the sidebar when shown, in logical pixels.
    pub sidebar_width: f32,
    pub find: Option<FindState>,
    /// The current text selection, for the copy/explain popup.
    pub selection: Option<SelectionState>,
    /// The explanation card, if one was asked for on this document.
    pub explain: Option<ExplainState>,
    /// Colored highlights on this document's pages.
    pub highlights: Vec<Highlight>,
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
    pub tab: SettingsTab,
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
    pub theme_preference: ThemePreference,
    pub llm_endpoint: TextEdit,
    pub llm_model: TextEdit,
    pub llm_api_key: TextEdit,
    pub llm_api_key_revealed: bool,
    pub llm_enable_thinking: bool,
    pub llm_reasoning_effort: genesis_core::llm::ReasoningEffort,
    pub llm_temperature: TextEdit,
    pub llm_top_p: TextEdit,
    pub llm_top_k: TextEdit,
    pub llm_presence_penalty: TextEdit,
    pub llm_repetition_penalty: TextEdit,
    pub llm_testing: bool,
    pub llm_test_id: u64,
    pub auto_update: bool,
}

/// A modal card drawn over the current view.
pub(crate) enum Dialog {
    Rename {
        document: Document,
        input: Box<TextEdit>,
    },
    Categorize {
        document: Document,
        picker: Box<CategorizePicker>,
    },
    RenameCategory {
        category: String,
        input: Box<TextEdit>,
    },
    Remove {
        document: Document,
    },
    About,
}

/// The category editor inside the Categorize dialog.
pub(crate) struct CategorizePicker {
    /// Every category in the library, plus any created while the dialog is
    /// open, sorted.
    pub categories: Vec<String>,
    /// Categories toggled on.
    pub selected: Vec<String>,
    /// Stored colors by name, including names no document uses any more, so a
    /// re-created category shows the color it will keep after saving.
    pub colors: HashMap<String, u32>,
    /// Comma-separated names not picked from a suggestion, applied on save.
    pub input: TextEdit,
}

impl CategorizePicker {
    /// Start the picker from the library's categories, a document's own, and
    /// the stored category colors.
    fn new(categories: Vec<String>, selected: Vec<String>, colors: HashMap<String, u32>) -> Self {
        Self {
            categories,
            selected,
            colors,
            input: TextEdit::default(),
        }
    }

    /// The trimmed text of the field.
    pub(crate) fn query(&self) -> String {
        self.input.text.trim().to_string()
    }

    /// The categories to show for the field's text: selected ones plus the
    /// unselected matches.
    pub(crate) fn visible(&self) -> Vec<(String, bool)> {
        visible_categories(&self.categories, &self.selected, &self.query())
    }

    /// Whether the typed text would create a category.
    pub(crate) fn creates(&self) -> bool {
        creates_category(&self.categories, &self.query())
    }

    /// A category's color hue: its stored one, or the hue of its name when it
    /// has none yet.
    pub(crate) fn hue(&self, name: &str) -> u32 {
        self.colors
            .iter()
            .find(|(category, _)| category.eq_ignore_ascii_case(name))
            .map_or_else(
                || genesis_core::db::default_category_hue(name),
                |(_, hue)| *hue,
            )
    }

    /// Toggle a category, creating it when the name is new. Picking a chip
    /// clears the text field so the full list is shown again.
    fn toggle(&mut self, category: &str) {
        match self
            .selected
            .iter()
            .position(|name| name.eq_ignore_ascii_case(category))
        {
            Some(index) => {
                self.selected.remove(index);
            }
            None => {
                if !self
                    .categories
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(category))
                {
                    self.categories.push(category.to_string());
                    self.categories.sort_by_key(|known| known.to_lowercase());
                }
                self.selected.push(category.to_string());
                self.input.replace_text("");
            }
        }
    }

    /// Enter in the field: add the best match for the typed text, or the text
    /// itself as a new category. Returns false when the dialog should save
    /// instead (an empty field).
    fn accept_typed(&mut self) -> bool {
        let query = self.query();
        if query.is_empty() {
            return false;
        }
        let selected_already = self
            .selected
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&query));
        if selected_already {
            // Already applied: just clear the field and stay open, instead of
            // closing the dialog as if Enter meant save.
            self.input.replace_text("");
            return true;
        }
        let best = visible_categories(&self.categories, &self.selected, &query)
            .into_iter()
            .find(|(_, is_selected)| !is_selected)
            .map(|(category, _)| category)
            .unwrap_or(query);
        self.toggle(&best);
        true
    }

    /// The categories to save: the toggled ones plus the typed names.
    fn categories_to_save(&self) -> Vec<String> {
        merge_categories(&self.selected, &self.input.text)
    }
}

/// The Rune application state: one value behind every Genesis screen.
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
    /// The light/dark choice, previewed in Settings and saved on Save.
    pub(crate) theme_preference: ThemePreference,
    /// Every installed family, plus the configured one, for the font picker.
    pub(crate) font_families: Vec<String>,
    pub(crate) sync_running: bool,
    pub(crate) dialog: Option<Dialog>,
    /// The application icon, decoded once for the About card.
    pub(crate) app_icon: Option<Pixels>,
    /// Window width in points, from the root layout report.
    pub(crate) window_width: f32,
    /// Window height in points, from the root layout report.
    pub(crate) window_height: f32,
    /// Version display and the in-app update flow shown in About.
    pub(crate) update: UpdateController,
    /// Whether updates are checked and installed in the background.
    pub(crate) auto_update: bool,
    /// The toast currently shown, if any.
    pub(crate) toast: Option<Toast>,
    /// A document named on the command line, imported on the first frame.
    initial_pdf: Option<PathBuf>,
    /// Counts document opens; stale worker results carry an older number.
    generation: u64,
    /// Set by updates that change what the view draws; `poll` drains it.
    dirty: bool,
    status_sequence: u64,
    toast_sequence: u64,
    /// Counts model connection tests; stale results carry an older number.
    llm_test_sequence: u64,
    /// Counts explanation requests; stale stream chunks carry an older number.
    explain_sequence: u64,
}

impl GenesisApp {
    /// Build the app from its services, a handle for background workers, and
    /// an optional document named on the command line.
    #[must_use]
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
        let (mut library_view, thumbnail_events) = LibraryView::start(library.clone());
        library_view.set_layout(crate::library_view::LibraryLayout::load(&prefs));
        let (renderer, render_events) = PdfRenderer::start();
        Self::spawn_render_pump(handle.clone(), render_events);
        Self::spawn_library_pump(handle.clone(), library_events);
        Self::spawn_thumbnail_pump(handle.clone(), thumbnail_events);

        let bucket_config = BucketConfig::load(&prefs).unwrap_or_default();
        let font = FontConfig::load(&prefs).unwrap_or_default();
        let theme_preference = ThemePreference::load(&prefs);
        theme_preference.apply();
        let font_families = available_font_families(&font.family);
        let auto_update = crate::update::load_auto_update(&prefs);
        let update = UpdateController::new(build);

        let mut app = Self {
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
            theme_preference,
            font_families,
            sync_running: false,
            dialog: None,
            app_icon: crate::assets::app_icon(),
            window_width: 1120.0,
            window_height: 780.0,
            update,
            auto_update,
            toast: None,
            initial_pdf,
            generation: 0,
            dirty: false,
            status_sequence: 0,
            toast_sequence: 0,
            llm_test_sequence: 0,
            explain_sequence: 0,
        };
        app.refresh_library_page_size();
        app.schedule_auto_sync();
        if app.auto_update {
            app.schedule_update_check(Duration::from_secs(2));
        }
        app
    }

    /// The interface scale: every design length multiplies by it.
    pub(crate) fn text_scale(&self) -> f32 {
        self.font.scale()
    }

    /// How rasterized pages tone for the active theme.
    pub(crate) fn page_tone(&self) -> PageTone {
        match crate::theme::mode() {
            crate::theme::Mode::Light => PageTone::Natural,
            crate::theme::Mode::Dark => PageTone::Recolor {
                background: [0x1c, 0x1a, 0x17],
                ink: [0xeb, 0xe5, 0xd8],
            },
        }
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
    // Toasts
    // ------------------------------------------------------------------

    /// Show a toast in the bottom-right corner, replacing the previous one. A
    /// toast without an action hides itself after a few seconds; one with an
    /// action stays until the user acts or dismisses it.
    pub(crate) fn show_toast(
        &mut self,
        message: impl Into<String>,
        kind: StatusKind,
        action: Option<ToastAction>,
    ) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            action,
        });
        self.toast_sequence += 1;
        if action.is_some() {
            return;
        }
        let sequence = self.toast_sequence;
        let handle = self.handle.clone();
        let timeout = if kind == StatusKind::Error { 10 } else { 6 };
        let _ = rune::task::spawn_after(
            "genesis-toast-timeout",
            Duration::from_secs(timeout),
            move || {
                handle.update(move |app, tx| {
                    if app.toast_sequence == sequence {
                        app.toast = None;
                        tx.request_poll();
                    }
                });
            },
        );
    }

    /// Hide the current toast.
    pub(crate) fn dismiss_toast(&mut self, tx: &mut Tx) {
        self.toast = None;
        self.toast_sequence += 1;
        tx.request_poll();
    }

    /// Continue the update flow from a toast button.
    pub(crate) fn handle_toast_action(&mut self, action: ToastAction, tx: &mut Tx) {
        match action {
            ToastAction::Install => self.install_update(tx),
            ToastAction::Restart => self.restart_after_update(tx),
        }
    }

    /// Mirror the update controller's state into a toast.
    pub(crate) fn toast_for_update(&mut self, tx: &mut Tx) {
        use crate::update::UpdateStatus;
        match &self.update.status {
            UpdateStatus::Available(info) => {
                let version = info.version.clone();
                self.show_toast(
                    format!("Version {version} is available."),
                    StatusKind::Info,
                    Some(ToastAction::Install),
                );
            }
            UpdateStatus::Updating(version) => {
                let version = version.clone();
                self.show_toast(format!("Updating to {version}…"), StatusKind::Info, None);
            }
            UpdateStatus::Ready { version, .. } => {
                let version = version.clone();
                self.show_toast(
                    format!("Version {version} is installed. Restart to use it."),
                    StatusKind::Success,
                    Some(ToastAction::Restart),
                );
            }
            UpdateStatus::Error(error) => {
                let error = error.clone();
                self.show_toast(error, StatusKind::Error, None);
            }
            UpdateStatus::Idle | UpdateStatus::Checking | UpdateStatus::UpToDate => {}
        }
        tx.request_poll();
    }

    /// Check for updates in the background every hour while auto-update is on.
    pub(crate) fn schedule_update_check(&self, delay: Duration) {
        let handle = self.handle.clone();
        let _ = rune::task::spawn_after("genesis-update-timer", delay, move || {
            handle.update(|app, tx| {
                if !app.auto_update {
                    return;
                }
                app.check_for_updates(tx);
                app.schedule_update_check(Duration::from_secs(60 * 60));
            });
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

    /// Apply a category filter to the library (or clear it with `None`).
    pub(crate) fn filter_library_category(&mut self, category: Option<String>, tx: &mut Tx) {
        self.library_view.set_category_filter(category);
        self.reload_library();
        tx.request_poll();
    }

    /// Replace a document's categories with the picker's choice.
    pub(crate) fn categorize_document_now(
        &mut self,
        document: &Document,
        categories: &[String],
        tx: &mut Tx,
    ) {
        match self.library.set_categories(&document.id, categories) {
            Ok(saved) => {
                self.reload_library();
                if saved.is_empty() {
                    self.set_status("Categories cleared.", StatusKind::Success, tx);
                } else {
                    self.set_status(
                        format!("Categories: {}", saved.join(", ")),
                        StatusKind::Success,
                        tx,
                    );
                }
            }
            Err(error) => self.set_status(
                format!("Could not update categories: {error}"),
                StatusKind::Error,
                tx,
            ),
        }
    }

    /// Rename a category in every document, keeping a filter on it in sync.
    pub(crate) fn rename_category_now(&mut self, old: &str, input: &str, tx: &mut Tx) {
        match self.library.rename_category(old, input) {
            Ok(renamed) => {
                if self
                    .library_view
                    .category()
                    .is_some_and(|category| category.eq_ignore_ascii_case(old))
                {
                    self.library_view
                        .set_category_filter(Some(renamed.clone()));
                }
                self.reload_library();
                self.set_status(
                    format!("Category renamed to “{renamed}”."),
                    StatusKind::Success,
                    tx,
                );
            }
            Err(error) => self.set_status(
                format!("Could not rename the category: {error}"),
                StatusKind::Error,
                tx,
            ),
        }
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

    /// Show a document's PDF in the platform file manager.
    pub(crate) fn show_document_on_disk(&mut self, document_id: &str) {
        let document = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
            .map(|entry| entry.document.clone());
        let Some(document) = document else {
            return;
        };
        let path = reveal_path(&document, &self.bucket_config);
        if let Err(error) = reveal_in_file_manager(&path) {
            self.status = Some(Status {
                text: format!("Could not show {}: {error}", path.display()),
                kind: StatusKind::Error,
            });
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
        let highlights = self.library.highlights(&document.id).unwrap_or_default();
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
            links: Arc::new(Vec::new()),
            layer: None,
            sidebar_tab: SidebarTab::Contents,
            show_sidebar: false,
            sidebar_width: SIDEBAR_WIDTH,
            find: None,
            selection: None,
            explain: None,
            highlights,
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
        let scale = self.text_scale();
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let width = reader.requested_width;
        if width == 0 || reader.layout.tile_count() == 0 {
            return;
        }
        let offset = reader.scroll.borrow().offset.max(0.0);
        let viewport_height = if reader.viewport[1] > 1.0 {
            reader.viewport[1]
        } else {
            reader.display_height.min(800.0)
        };
        let top_padding = reader_top_padding(scale);
        let (first, last) = tile_range_for(
            &reader.layout,
            reader.display_height,
            offset,
            viewport_height,
            top_padding,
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
        let tone = self.page_tone();
        self.renderer
            .viewport(&doc_id, page, width, first, last, tone);
        for index in requests {
            self.renderer
                .render(&doc_id, generation, page, width, index, tone);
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
                links,
                elapsed_ms,
                tone,
            } => {
                let matches = self.reader.as_ref().is_some_and(|reader| {
                    reader.document.id == doc_id
                        && reader.generation == generation
                        && reader.page == page
                        && reader.requested_width == width
                        && tone == self.page_tone()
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
                    reader.links = links;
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
        self.refresh_library_page_size();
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

    /// Track the window height for overlays that size themselves from it.
    pub(crate) fn set_window_height(&mut self, height: f32) {
        if (self.window_height - height).abs() >= 0.5 {
            self.window_height = height;
            self.refresh_library_page_size();
        }
    }

    /// Size a library page to the window: a fixed list page, or as many
    /// gallery cards as fit.
    pub(crate) fn refresh_library_page_size(&mut self) {
        use crate::library_view::{LibraryLayout, PAGE_SIZE};
        let size = match self.library_view.layout() {
            LibraryLayout::List => PAGE_SIZE,
            LibraryLayout::Gallery => {
                crate::views::library::gallery_page_size(self.window_width, self.window_height)
            }
        };
        self.library_view.set_page_size(size);
    }

    /// Switch the library between the list and the cover gallery.
    pub(crate) fn set_library_layout(
        &mut self,
        layout: crate::library_view::LibraryLayout,
        tx: &mut Tx,
    ) {
        if self.library_view.layout() == layout {
            return;
        }
        self.library_view.set_layout(layout);
        let _ = layout.save(&self.prefs);
        self.refresh_library_page_size();
        tx.request_poll();
    }

    /// Open the actions menu of one library document.
    pub(crate) fn open_document_menu(&mut self, document_id: &str, tx: &mut Tx) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        let belongs_here = !self.bucket_config.has_target()
            || document
                .bucket
                .as_deref()
                .is_none_or(|bucket| bucket == self.bucket_config.scope_id());
        let mut menu = rune::PopupMenu::new();
        // Categories are local metadata, so any document can be categorized
        // from here, also one shared from another bucket.
        menu = menu.item(rune::PopupItem::new("categorize", "Categorize…"));
        if belongs_here {
            menu = menu.item(rune::PopupItem::new("rename", "Rename File"));
        }
        menu = menu.item(rune::PopupItem::new("reveal", "Show file on this device"));
        if belongs_here {
            menu = menu.item(rune::PopupItem::new("remove", "Remove from library"));
        }
        let anchor = format!("menu-{document_id}");
        tx.popup_menu(
            menu,
            anchor,
            move |app: &mut GenesisApp, picked: Option<&str>, tx: &mut Tx| {
                match picked {
                    Some("categorize") => app.confirm_categorize_document(&document.id),
                    Some("rename") => app.confirm_rename_document(&document.id),
                    Some("reveal") => app.show_document_on_disk(&document.id),
                    Some("remove") => app.confirm_remove_document(&document.id),
                    _ => {}
                }
                tx.request_poll();
            },
        );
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
            reader.selection = None;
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
            reader.links = Arc::new(Vec::new());
            reader.layer = None;
            reader.selection = None;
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

    /// Follow a link clicked on a page: open external URLs in the browser and
    /// jump to pages inside the document.
    pub(crate) fn activate_link(&mut self, target: genesis_pdf::links::LinkTarget, tx: &mut Tx) {
        // Link overlays sit above the page, but its window-level handlers
        // still fire; ignore clicks while the settings modal covers the
        // reader, as selection does.
        if self.settings.is_some() {
            return;
        }
        match target {
            genesis_pdf::links::LinkTarget::Uri(uri) => {
                if !is_safe_uri(&uri) {
                    self.set_status(
                        format!("This link cannot be opened: {uri}"),
                        StatusKind::Error,
                        tx,
                    );
                    return;
                }
                if let Err(error) = open_url_in_browser(&uri) {
                    self.set_status(
                        format!("Could not open {uri}: {error}"),
                        StatusKind::Error,
                        tx,
                    );
                }
            }
            genesis_pdf::links::LinkTarget::Page(page) => self.jump_to_page(page, tx),
        }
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
        // Leaving Settings without saving drops any font or theme preview.
        self.close_settings(tx);
        let from_reader = self.view == View::Reader;
        self.persist_progress();
        self.view = View::Library;
        self.reader = None;
        // Drop any queued page rasterization for the document being closed.
        self.renderer.viewport("", 0, 0, 1, 0, PageTone::Natural);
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

    pub(crate) fn open_settings_tab(&mut self, tab: SettingsTab, tx: &mut Tx) {
        // Forget the page's last status: it belongs to the screen underneath.
        self.status = None;
        self.bucket_config = BucketConfig::load(&self.prefs).unwrap_or_default();
        self.font = FontConfig::load(&self.prefs).unwrap_or_default();
        self.theme_preference = ThemePreference::load(&self.prefs);
        self.theme_preference.apply();
        let config = self.bucket_config.clone();
        let llm = genesis_core::llm::LlmConfig::load(&self.prefs).unwrap_or_default();
        let number = |value: Option<f32>| {
            TextEdit::new(value.map(|value| value.to_string()).unwrap_or_default())
        };
        let whole = |value: Option<u32>| {
            TextEdit::new(value.map(|value| value.to_string()).unwrap_or_default())
        };
        self.settings = Some(SettingsState {
            tab,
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
            theme_preference: self.theme_preference,
            llm_endpoint: TextEdit::new(llm.endpoint),
            llm_model: TextEdit::new(llm.model),
            llm_api_key: TextEdit::new(llm.api_key),
            llm_api_key_revealed: false,
            llm_enable_thinking: llm.reasoning_settings.enabled,
            llm_reasoning_effort: llm.reasoning_settings.effort,
            llm_temperature: number(llm.advanced_settings.temperature),
            llm_top_p: number(llm.advanced_settings.top_p),
            llm_top_k: whole(llm.advanced_settings.top_k),
            llm_presence_penalty: number(llm.advanced_settings.presence_penalty),
            llm_repetition_penalty: number(llm.advanced_settings.repetition_penalty),
            llm_testing: false,
            llm_test_id: 0,
            auto_update: crate::update::load_auto_update(&self.prefs),
        });
        tx.focus("settings-close", false);
        tx.request_poll();
    }

    /// Open Settings on Appearance.
    pub(crate) fn open_settings(&mut self, tx: &mut Tx) {
        self.open_settings_tab(SettingsTab::Appearance, tx);
    }

    /// Close the settings modal without saving, dropping font and theme previews.
    pub(crate) fn close_settings(&mut self, tx: &mut Tx) {
        if self.settings.is_none() {
            return;
        }
        let saved_font = FontConfig::load(&self.prefs).unwrap_or_default();
        if saved_font != self.font {
            self.font = saved_font;
        }
        let saved_theme = ThemePreference::load(&self.prefs);
        if saved_theme != self.theme_preference {
            self.theme_preference = saved_theme;
            saved_theme.apply();
        }
        self.settings = None;
        tx.request_poll();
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

    /// Read the assistant form into a config. Sampling fields are free text,
    /// so this can fail: an empty field omits the parameter, anything else
    /// must parse and fall in range. The error is ready to show as a status.
    pub(crate) fn collect_llm_config(&self) -> Result<genesis_core::llm::LlmConfig, String> {
        use genesis_core::llm::{LlmConfig, ModelAdvancedSettings, ModelReasoningSettings};
        let Some(settings) = self.settings.as_ref() else {
            return Ok(LlmConfig::default());
        };
        Ok(LlmConfig {
            endpoint: settings.llm_endpoint.text.trim().to_string(),
            model: settings.llm_model.text.trim().to_string(),
            api_key: settings.llm_api_key.text.trim().to_string(),
            reasoning_settings: ModelReasoningSettings {
                enabled: settings.llm_enable_thinking,
                effort: settings.llm_reasoning_effort,
            },
            advanced_settings: ModelAdvancedSettings {
                temperature: parse_sampling(
                    &settings.llm_temperature.text,
                    "Temperature",
                    0.0,
                    2.0,
                )?,
                top_p: parse_sampling(&settings.llm_top_p.text, "Top p", 0.0, 1.0)?,
                top_k: parse_top_k(&settings.llm_top_k.text)?,
                presence_penalty: parse_sampling(
                    &settings.llm_presence_penalty.text,
                    "Presence penalty",
                    -2.0,
                    2.0,
                )?,
                repetition_penalty: parse_sampling(
                    &settings.llm_repetition_penalty.text,
                    "Repetition penalty",
                    0.0,
                    2.0,
                )?,
            },
        })
    }

    pub(crate) fn save_settings(&mut self, tx: &mut Tx) {
        let config = self.collect_bucket_config();
        // Validate the sampling fields before anything is persisted, so a
        // typo keeps the modal open instead of saving a half-edited form.
        let llm = match self.collect_llm_config() {
            Ok(llm) => llm,
            Err(message) => {
                self.set_status(message, StatusKind::Error, tx);
                return;
            }
        };
        let Some((font_family, theme_preference, auto_update)) = self
            .settings
            .as_ref()
            .map(|s| (s.font_family.clone(), s.theme_preference, s.auto_update))
        else {
            return;
        };
        self.font.family = font_family;
        self.theme_preference = theme_preference;
        let result = config
            .save(&self.prefs)
            .and_then(|()| self.font.save(&self.prefs))
            .and_then(|()| theme_preference.save(&self.prefs))
            .and_then(|()| llm.save(&self.prefs))
            .and_then(|()| crate::update::save_auto_update(&self.prefs, auto_update));
        match result {
            Ok(()) => {
                self.bucket_config = BucketConfig::from_preferences(&self.prefs).unwrap_or(config);
                self.font = FontConfig::load(&self.prefs).unwrap_or_default();
                self.theme_preference = ThemePreference::load(&self.prefs);
                let was_auto = self.auto_update;
                self.auto_update = auto_update;
                if auto_update && !was_auto {
                    self.schedule_update_check(Duration::from_secs(2));
                }
                self.library.configure(self.bucket_config.clone());
                self.reload_library();
                self.settings = None;
                self.set_status("Settings saved.", StatusKind::Success, tx);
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
            if self.settings.is_none() {
                self.open_settings_tab(SettingsTab::Sync, tx);
            } else if let Some(settings) = self.settings.as_mut() {
                settings.tab = SettingsTab::Sync;
            }
            self.set_status(message, StatusKind::Error, tx);
            return;
        }
        self.bucket_config = config.clone();
        let _ = config.save(&self.prefs);
        self.library.configure(config);
        self.reload_library();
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

    /// Ask the model server which models it hosts, as a connection test.
    pub(crate) fn test_llm_connection(&mut self, tx: &mut Tx) {
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.llm_testing)
        {
            return;
        }
        let config = match self.collect_llm_config() {
            Ok(config) => config,
            Err(message) => {
                self.set_status(message, StatusKind::Error, tx);
                return;
            }
        };
        if config.endpoint.trim().is_empty() {
            self.set_status(
                "Could not reach the LLM server: the endpoint is not set",
                StatusKind::Error,
                tx,
            );
            return;
        }
        let model = config.model.trim().to_string();
        self.llm_test_sequence += 1;
        let test_id = self.llm_test_sequence;
        if let Some(settings) = self.settings.as_mut() {
            settings.llm_testing = true;
            settings.llm_test_id = test_id;
        }
        self.set_status("Testing the LLM server connection…", StatusKind::Info, tx);
        let handle = self.handle.clone();
        let _ = rune::task::spawn("genesis-llm-test", move || {
            let result =
                genesis_core::llm::list_models(&config).map_err(|error| format!("{error:#}"));
            handle.update(move |app, tx| app.handle_llm_tested(test_id, &model, result, tx));
        });
    }

    /// Apply a connection test's result if it is still the newest one.
    fn handle_llm_tested(
        &mut self,
        test_id: u64,
        model: &str,
        result: Result<Vec<String>, String>,
        tx: &mut Tx,
    ) {
        let accepted = self.settings.as_mut().is_some_and(|settings| {
            let current = settings.llm_testing && settings.llm_test_id == test_id;
            if current {
                settings.llm_testing = false;
            }
            current
        });
        if !accepted {
            return;
        }
        match result {
            Ok(models) => {
                if !model.is_empty() && !lists_model(&models, model) {
                    self.set_status(
                        format!("Connected, but the server does not list “{model}”."),
                        StatusKind::Error,
                        tx,
                    );
                } else {
                    self.set_status(
                        format!(
                            "LLM server connected · {} model(s) available.",
                            models.len()
                        ),
                        StatusKind::Success,
                        tx,
                    );
                }
            }
            Err(error) => self.set_status(
                format!("Could not reach the LLM server: {error}"),
                StatusKind::Error,
                tx,
            ),
        }
        tx.request_poll();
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
    // Selection and explanation
    // ------------------------------------------------------------------

    /// Track the page's text selection, for the copy/explain popup.
    pub(crate) fn selection_changed(&mut self, change: &SelectionChange, tx: &mut Tx) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        let next = change.selection().and_then(|selection| {
            let range = selection.texts().first().map(|text| text.range())?;
            if range.is_empty() {
                return None;
            }
            let head_byte = if selection.backward() {
                range.start
            } else {
                range.end.saturating_sub(1)
            };
            let layer = reader.layer.as_ref()?;
            let head = layer.glyph_at(head_byte)?;
            let anchor = reader.text.get(head)?.rect;
            Some(SelectionState {
                range,
                anchor,
                dragging: change.dragging(),
            })
        });
        let changed = match (&reader.selection, &next) {
            (None, None) => false,
            (Some(old), Some(new)) => old.range != new.range || old.dragging != new.dragging,
            _ => true,
        };
        reader.selection = next;
        if changed {
            tx.request_poll();
        }
    }

    /// Copy the selected text to the clipboard.
    pub(crate) fn copy_selection(&mut self, tx: &mut Tx) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let Some(selection) = reader.selection.as_ref() else {
            return;
        };
        let Some(layer) = reader.layer.as_ref() else {
            return;
        };
        let text = layer
            .positioned
            .text()
            .get(selection.range.clone())
            .unwrap_or_default()
            .to_string();
        if text.is_empty() {
            return;
        }
        let count = text.chars().count();
        tx.copy(text);
        self.set_status(
            format!("Copied {count} characters"),
            StatusKind::Success,
            tx,
        );
    }

    /// Send the selected passage to the model and show the answer in a card.
    pub(crate) fn explain_selection(&mut self, tx: &mut Tx) {
        let Some((text, passage_offset, anchor, page, page_text)) =
            self.reader.as_ref().and_then(|reader| {
                let selection = reader.selection.as_ref()?;
                let layer = reader.layer.as_ref()?;
                let (start, end) = layer.glyphs_in(selection.range.clone())?;
                let flow = TextFlow::new(&reader.text);
                let (text, passage_offset) = flow.text_with_offset(start, end);
                if text.trim().is_empty() {
                    return None;
                }
                let page_text = if reader.text.is_empty() {
                    String::new()
                } else {
                    flow.text(0, reader.text.len() - 1)
                };
                Some((
                    text,
                    passage_offset,
                    selection.anchor,
                    reader.page,
                    page_text,
                ))
            })
        else {
            return;
        };
        self.start_explanation(text, passage_offset, anchor, page, page_text, tx);
    }

    /// Ask the model again for the passage already in the card.
    pub(crate) fn retry_explanation(&mut self, tx: &mut Tx) {
        let Some((text, passage_offset, anchor, page, page_text)) =
            self.reader.as_ref().and_then(|reader| {
                let explain = reader.explain.as_ref()?;
                let page_text = if reader.text.is_empty() {
                    String::new()
                } else {
                    TextFlow::new(&reader.text).text(0, reader.text.len() - 1)
                };
                Some((
                    explain.text.clone(),
                    explain.passage_offset,
                    explain.anchor,
                    explain.page,
                    page_text,
                ))
            })
        else {
            return;
        };
        self.start_explanation(text, passage_offset, anchor, page, page_text, tx);
    }

    fn start_explanation(
        &mut self,
        text: String,
        passage_offset: usize,
        anchor: PageRect,
        page: u32,
        page_text: String,
        tx: &mut Tx,
    ) {
        let config = LlmConfig::load(&self.prefs).unwrap_or_default();
        if !config.is_configured() {
            self.set_status(
                "Set a model in Settings to explain selections.",
                StatusKind::Error,
                tx,
            );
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
                passage_offset,
                anchor,
                page,
                request_id,
                status: ExplainStatus::Loading,
            });
            // The explanation card replaces the selection popup.
            reader.selection = None;
        }
        self.spawn_explanation(
            request_id,
            config,
            document_title,
            text,
            passage_offset,
            page_text,
        );
        tx.request_poll();
    }

    /// Run one streaming explanation on a task thread, coalescing deltas so
    /// the card is not re-rendered for every token.
    fn spawn_explanation(
        &mut self,
        request_id: u64,
        config: LlmConfig,
        document_title: String,
        passage: String,
        passage_offset: usize,
        page_text: String,
    ) {
        let handle = self.handle.clone();
        let _ = rune::task::spawn("genesis-explain", move || {
            let mut pending = String::new();
            let mut last_flush: Option<Instant> = None;
            let result = genesis_core::llm::explain_streaming(
                &config,
                genesis_core::llm::ExplainRequest {
                    document_title: &document_title,
                    passage: &passage,
                    passage_offset,
                    page_text: &page_text,
                },
                &mut |delta| {
                    pending.push_str(delta);
                    let due =
                        last_flush.is_none_or(|last| last.elapsed() >= Duration::from_millis(50));
                    if due {
                        last_flush = Some(Instant::now());
                        let text = std::mem::take(&mut pending);
                        handle.update(move |app, tx| app.handle_llm_delta(request_id, text, tx));
                    }
                },
            )
            .map_err(|error| format!("{error:#}"));
            if !pending.is_empty() {
                handle.update(move |app, tx| app.handle_llm_delta(request_id, pending, tx));
            }
            handle.update(move |app, tx| app.handle_llm_done(request_id, result, tx));
        });
    }

    fn handle_llm_delta(&mut self, request_id: u64, text: String, tx: &mut Tx) {
        let Some(explain) = self
            .reader
            .as_mut()
            .and_then(|reader| reader.explain.as_mut())
            .filter(|explain| explain.request_id == request_id)
        else {
            return;
        };
        match &mut explain.status {
            ExplainStatus::Done(answer) => answer.push_str(&text),
            status @ ExplainStatus::Loading => *status = ExplainStatus::Done(text),
            ExplainStatus::Error(_) => return,
        }
        tx.request_poll();
    }

    fn handle_llm_done(&mut self, request_id: u64, result: Result<String, String>, tx: &mut Tx) {
        let Some(explain) = self
            .reader
            .as_mut()
            .and_then(|reader| reader.explain.as_mut())
            .filter(|explain| explain.request_id == request_id)
        else {
            return;
        };
        explain.status = match result {
            Ok(answer) => ExplainStatus::Done(answer),
            Err(error) => ExplainStatus::Error(error),
        };
        tx.request_poll();
    }

    /// Drop the explanation card.
    pub(crate) fn clear_explanation(&mut self, tx: &mut Tx) {
        if let Some(reader) = self.reader.as_mut() {
            reader.explain = None;
        }
        tx.request_poll();
    }

    /// Apply `color` to the selected passage, or remove the highlight when
    /// that color already covers the whole selection.
    pub(crate) fn toggle_highlight(&mut self, color: HighlightColor, tx: &mut Tx) {
        let Some((document_id, page, start, end, glyphs)) =
            self.reader.as_ref().and_then(|reader| {
                let selection = reader.selection.as_ref()?;
                let (start, end) = {
                    let layer = reader.layer.as_ref()?;
                    layer.glyphs_in(selection.range.clone())?
                };
                let text = TextFlow::new(&reader.text).text(start, end);
                if text.trim().is_empty() {
                    return None;
                }
                Some((
                    reader.document.id.clone(),
                    reader.page,
                    start,
                    end,
                    reader.text.clone(),
                ))
            })
        else {
            return;
        };
        let outcome = self.library.toggle_highlight(
            &document_id,
            page,
            start,
            end,
            color,
            move |start, end| TextFlow::new(&glyphs).text(start, end),
        );
        match outcome {
            Ok(change) => {
                self.reload_highlights();
                if let Some(reader) = self.reader.as_mut() {
                    reader.selection = None;
                }
                let (message, kind) = match change {
                    HighlightChange::Added(_) => {
                        ("Highlighted the selection.", StatusKind::Success)
                    }
                    HighlightChange::Removed(_) => ("Highlight removed.", StatusKind::Info),
                };
                self.set_status(message, kind, tx);
            }
            Err(error) => self.set_status(
                format!("Could not update the highlight: {error}"),
                StatusKind::Error,
                tx,
            ),
        }
    }

    /// Re-read the open document's highlights after a change.
    pub(crate) fn reload_highlights(&mut self) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.highlights = self
            .library
            .highlights(&reader.document.id)
            .unwrap_or_default();
    }

    /// Colors that already cover the whole selection, for ringed swatches.
    pub(crate) fn selection_cover_colors(&self) -> Vec<HighlightColor> {
        let Some(reader) = self.reader.as_ref() else {
            return Vec::new();
        };
        let Some(selection) = reader.selection.as_ref() else {
            return Vec::new();
        };
        let Some(layer) = reader.layer.as_ref() else {
            return Vec::new();
        };
        let Some((start, end)) = layer.glyphs_in(selection.range.clone()) else {
            return Vec::new();
        };
        HighlightColor::ALL
            .into_iter()
            .filter(|color| {
                let ranges: Vec<(usize, usize)> = reader
                    .highlights
                    .iter()
                    .filter(|highlight| highlight.page == reader.page && highlight.color == *color)
                    .map(|highlight| (highlight.start, highlight.end))
                    .collect();
                ranges_cover(&ranges, start, end)
            })
            .collect()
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

    /// Ask for a document's categories and save them when confirmed.
    pub(crate) fn confirm_categorize_document(&mut self, document_id: &str) {
        let Some(entry) = self
            .library_view
            .rows()
            .iter()
            .find(|entry| entry.document.id == document_id)
        else {
            return;
        };
        let document = entry.document.clone();
        let categories = self.library_view.categories();
        let colors = self.library.category_colors().unwrap_or_default();
        let selected = entry.categories.clone();
        self.dialog = Some(Dialog::Categorize {
            document,
            picker: Box::new(CategorizePicker::new(categories, selected, colors)),
        });
    }

    /// Ask for a category's new name and apply it to every document.
    pub(crate) fn confirm_rename_category(&mut self, category: &str) {
        self.dialog = Some(Dialog::RenameCategory {
            category: category.to_string(),
            input: Box::new(TextEdit::new(category)),
        });
    }

    /// Toggle a category chip in the Categorize dialog.
    pub(crate) fn toggle_category(&mut self, category: &str) {
        if let Some(Dialog::Categorize { picker, .. }) = self.dialog.as_mut() {
            picker.toggle(category);
        }
    }

    /// Enter in the Categorize field: take the best suggestion, or save when
    /// the field is empty.
    pub(crate) fn accept_category_typed(&mut self, tx: &mut Tx) {
        let Some(Dialog::Categorize { document, picker }) = self.dialog.as_mut() else {
            return;
        };
        if picker.accept_typed() {
            return;
        }
        let document = document.clone();
        let categories = picker.categories_to_save();
        self.categorize_document_now(&document, &categories, tx);
        self.close_dialog();
    }

    /// Save the Categorize card.
    pub(crate) fn submit_categorize(&mut self, tx: &mut Tx) {
        let Some(Dialog::Categorize { document, picker }) = self.dialog.as_ref() else {
            return;
        };
        let document = document.clone();
        let categories = picker.categories_to_save();
        self.categorize_document_now(&document, &categories, tx);
        self.close_dialog();
    }

    /// Save the rename-category card's field.
    pub(crate) fn submit_rename_category(&mut self, tx: &mut Tx) {
        let Some(Dialog::RenameCategory { category, input }) = self.dialog.as_ref() else {
            return;
        };
        let category = category.clone();
        let value = input.text.clone();
        self.rename_category_now(&category, &value, tx);
        self.close_dialog();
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
                let tone = self.page_tone();
                self.renderer
                    .viewport(&doc_id, page, width, first, last, tone);
                for index in requests {
                    self.renderer
                        .render(&doc_id, generation, page, width, index, tone);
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

    /// Capture-phase keys, heard before focused controls: the reader's copy and
    /// explain shortcuts, which the selectable page would otherwise type into.
    pub(crate) fn on_key_capture(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.dialog.is_some() || self.settings.is_some() || self.view != View::Reader {
            return false;
        }
        // The find field is a real text field; leave its keys alone.
        let find_open = self
            .reader
            .as_ref()
            .is_some_and(|reader| reader.find.is_some());
        match &event.key {
            Key::Command('c') if !find_open => {
                self.copy_selection(tx);
                true
            }
            Key::Command('e') => {
                self.explain_selection(tx);
                true
            }
            Key::Text(ch) if ch == "e" && !find_open => {
                self.explain_selection(tx);
                true
            }
            _ => false,
        }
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
                if self.settings.is_some() {
                    self.close_settings(tx);
                } else {
                    self.open_settings(tx);
                }
                true
            }
            Key::Command('q') => {
                tx.quit();
                true
            }
            Key::Escape => {
                if self.settings.is_some() {
                    self.close_settings(tx);
                    true
                } else if self.view != View::Library {
                    self.back_to_library(tx);
                    true
                } else {
                    false
                }
            }
            _key => {
                if self.settings.is_some() {
                    // The modal owns input; only global shortcuts above act.
                    return false;
                }
                match self.view {
                    View::Reader => self.reader_key(event, tx),
                    _ => false,
                }
            }
        }
    }

    fn reader_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let shift = event.mods.shift;
        match &event.key {
            Key::Command('f') => {
                self.open_find(tx);
                true
            }
            Key::Command('c') => {
                self.copy_selection(tx);
                true
            }
            Key::Command('e') => {
                self.explain_selection(tx);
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
                "j" | "l" => {
                    self.change_page(1, tx);
                    true
                }
                " " => {
                    self.change_page(if shift { -1 } else { 1 }, tx);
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
                "f" => {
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
                "e" => {
                    self.explain_selection(tx);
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

/// Global key handler installed on the `AppSpec`.
pub fn on_key(app: &mut GenesisApp, event: &KeyEvent, tx: &mut Tx) -> bool {
    app.on_key(event, tx)
}

/// Capture-phase key handler installed on the `App`.
pub fn on_key_capture(app: &mut GenesisApp, event: &KeyEvent, tx: &mut Tx) -> bool {
    app.on_key_capture(event, tx)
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
    top_padding: f32,
) -> (u32, u32) {
    let tile_count = layout.tile_count();
    if tile_count == 0 {
        return (0, 0);
    }
    let total = display_height.max(1.0);
    // The page column sits below the toolbar, find bar, and scroll padding.
    let top = (offset - top_padding).max(0.0);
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

/// The file to reveal: the object inside the mounted bucket when it is there,
/// otherwise the library's local copy.
fn reveal_path(document: &Document, config: &BucketConfig) -> PathBuf {
    if config.is_mounted()
        && let Some(key) = document.remote_key.as_deref()
    {
        let mounted = std::path::Path::new(config.mount_path.trim()).join(key);
        if mounted.is_file() {
            return mounted;
        }
    }
    PathBuf::from(&document.local_path)
}

/// Reveal a file in the platform file manager.
fn reveal_in_file_manager(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        // xdg-open has no "select this file" mode; open its folder instead.
        let folder = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open").arg(folder).spawn()?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "showing files is not supported on this platform",
        ));
    }
    Ok(())
}

/// Parse a sampling field: empty omits the parameter, otherwise the value
/// must be a finite number in `min..=max`.
fn parse_sampling(raw: &str, name: &str, min: f32, max: f32) -> Result<Option<f32>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match raw.parse::<f32>() {
        Ok(value) if value.is_finite() && (min..=max).contains(&value) => Ok(Some(value)),
        _ => Err(format!(
            "“{name}” must be a number between {min} and {max}, or empty: got “{raw}”"
        )),
    }
}

/// Parse the top-k field: empty omits it, otherwise a whole number.
fn parse_top_k(raw: &str) -> Result<Option<u32>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse::<u32>()
        .map(Some)
        .map_err(|_| format!("“Top k” must be a whole number, or empty: got “{raw}”"))
}

/// Whether the server's `models` list contains the configured `model`.
///
/// Servers such as Ollama advertise tag-qualified IDs (`llama3.2:latest`)
/// while accepting the bare name as shorthand for the default tag.
fn lists_model(models: &[String], model: &str) -> bool {
    let model = model.trim();
    models.iter().any(|id| {
        id == model
            || id
                .strip_prefix(model)
                .is_some_and(|suffix| suffix.starts_with(':'))
    })
}

/// URI schemes a PDF link may open. Anything else (a `file:` path, a custom
/// handler) is not something a document should be able to launch.
const SAFE_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

/// Whether a PDF link's URI may be handed to the system, and is well formed
/// enough to do so.
///
/// [`ureq::http::Uri`] is the HTTP-shaped parser, so it validates http(s)
/// addresses but cannot classify opaque ones (`mailto:` parses as an authority
/// with no scheme); the scheme is split off by hand and the parser confirms
/// the rest.
fn is_safe_uri(uri: &str) -> bool {
    let scheme = uri
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    scheme
        .as_deref()
        .is_some_and(|scheme| SAFE_SCHEMES.contains(&scheme))
        && uri.parse::<ureq::http::Uri>().is_ok()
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

/// The categories to show for `query`: every selected category, plus the
/// unselected ones matching the query (all of them while it is empty), each
/// with whether it is selected.
fn visible_categories(
    categories: &[String],
    selected: &[String],
    query: &str,
) -> Vec<(String, bool)> {
    let query = query.trim().to_lowercase();
    categories
        .iter()
        .filter_map(|category| {
            let is_selected = selected
                .iter()
                .any(|name| name.eq_ignore_ascii_case(category));
            let matches = query.is_empty() || category.to_lowercase().contains(&query);
            (is_selected || matches).then(|| (category.clone(), is_selected))
        })
        .collect()
}

/// Whether the typed text would create a category: something was typed and no
/// existing name equals it (names compare case-insensitively).
fn creates_category(categories: &[String], query: &str) -> bool {
    let query = query.trim();
    !query.is_empty()
        && !categories
            .iter()
            .any(|name| name.eq_ignore_ascii_case(query))
}

/// Combine toggled categories with the comma-separated typed names, trimming
/// and skipping empty pieces. Duplicates are left to the library, which
/// normalizes case-insensitive repeats when it stores them.
fn merge_categories(selected: &[String], typed: &str) -> Vec<String> {
    let mut categories = selected.to_vec();
    categories.extend(
        typed
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string),
    );
    categories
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
        assert_eq!(tile_range_for(&layout, 1000.0, 0.0, 200.0, 36.0), (0, 1));
        // Halfway down, tiles 5 and 6 are visible.
        assert_eq!(tile_range_for(&layout, 1000.0, 536.0, 200.0, 36.0), (5, 6));
        // Beyond the end, fall back to the first tiles.
        assert_eq!(tile_range_for(&layout, 1000.0, 5000.0, 200.0, 36.0), (0, 1));
        assert_eq!(
            tile_range_for(&PageLayout::new(3200, 1.32), 1000.0, 0.0, 200.0, 36.0),
            (0, 0)
        );
    }

    #[test]
    fn reveal_prefers_the_mounted_object() {
        use super::reveal_path;
        use genesis_core::{config::BucketConfig, db::Document};

        let document = |remote_key: Option<&str>| Document {
            id: "doc".into(),
            title: "Book".into(),
            file_name: "book.pdf".into(),
            local_path: "/library/doc.pdf".into(),
            size_bytes: 3,
            page_count: Some(1),
            remote_key: remote_key.map(str::to_string),
            bucket: None,
            created_at: 0,
            updated_at: 0,
            last_opened_at: None,
        };
        let dir = std::env::temp_dir().join(format!("genesis-reveal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("book.pdf"), b"pdf").unwrap();

        let mounted = BucketConfig {
            mount: true,
            mount_path: dir.display().to_string(),
            ..Default::default()
        };
        assert_eq!(
            reveal_path(&document(Some("book.pdf")), &mounted),
            dir.join("book.pdf")
        );
        assert_eq!(
            reveal_path(&document(Some("missing.pdf")), &mounted),
            std::path::PathBuf::from("/library/doc.pdf")
        );
        assert_eq!(
            reveal_path(&document(Some("pdfs/book.pdf")), &BucketConfig::default()),
            std::path::PathBuf::from("/library/doc.pdf")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sampling_fields_accept_empty_or_in_range_values() {
        use super::{lists_model, parse_sampling, parse_top_k};
        assert_eq!(parse_sampling(" ", "Temperature", 0.0, 2.0), Ok(None));
        assert_eq!(
            parse_sampling("0.7", "Temperature", 0.0, 2.0),
            Ok(Some(0.7))
        );
        assert!(parse_sampling("2.5", "Temperature", 0.0, 2.0).is_err());
        assert!(parse_sampling("nope", "Temperature", 0.0, 2.0).is_err());
        assert_eq!(parse_top_k("20"), Ok(Some(20)));
        assert_eq!(parse_top_k(""), Ok(None));
        assert!(parse_top_k("1.5").is_err());

        let models = vec!["llama3.2:latest".to_string(), "qwen2.5:7b".to_string()];
        assert!(lists_model(&models, "llama3.2"));
        assert!(lists_model(&models, "llama3.2:latest"));
        assert!(!lists_model(&models, "llama3.3"));
        assert!(!lists_model(&models, "llama3.2:7b"));
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn typed_names_join_the_toggled_categories() {
        use super::merge_categories;
        let selected = names(&["Physics"]);
        assert_eq!(
            merge_categories(&selected, " Research , , Books "),
            names(&["Physics", "Research", "Books"])
        );
        assert_eq!(
            merge_categories(&[], "   "),
            Vec::<String>::new(),
            "empty pieces are dropped"
        );
    }

    #[test]
    fn typing_filters_to_matches_but_keeps_selected_chips() {
        use super::visible_categories;
        let categories = names(&["Physics", "Research", "Statistics"]);
        assert_eq!(
            visible_categories(&categories, &[], ""),
            vec![
                ("Physics".to_string(), false),
                ("Research".to_string(), false),
                ("Statistics".to_string(), false)
            ]
        );

        let selected = names(&["Statistics"]);
        assert_eq!(
            visible_categories(&categories, &selected, "res"),
            vec![
                ("Research".to_string(), false),
                ("Statistics".to_string(), true)
            ],
            "the selected chip stays visible while its name does not match"
        );
    }

    #[test]
    fn a_new_name_offers_to_be_created() {
        use super::creates_category;
        let categories = names(&["Physics"]);
        assert!(!creates_category(&categories, ""));
        assert!(!creates_category(&categories, "  "));
        assert!(
            !creates_category(&categories, "physics"),
            "matches ignore case"
        );
        assert!(creates_category(&categories, "Machine Learning"));
    }

    #[test]
    fn only_web_and_mail_links_may_launch() {
        use super::is_safe_uri;
        assert!(is_safe_uri("https://example.com/a?b=1"));
        assert!(is_safe_uri("HTTP://example.com"));
        assert!(is_safe_uri("mailto:reader@example.com"));
        assert!(!is_safe_uri("file:///etc/passwd"));
        assert!(!is_safe_uri("javascript:alert(1)"));
        assert!(!is_safe_uri("example.com/no-scheme"));
        // Malformed URLs are rejected even with an allowed scheme.
        assert!(!is_safe_uri("https://exa mple.com"));
    }
}
