//! The root view and shared application state.

mod actions;
mod library;
mod llm;
mod reader;
mod settings;

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyWindowHandle, App, Context, Entity, FocusHandle, KeyBinding, Menu, MenuItem, RenderImage,
    ScrollHandle, SharedString, Subscription, SystemMenuType, Window, actions,
    component::{
        GlobalState,
        input::{InputEvent, InputState},
        menu::AppMenuBar,
        searchable_list::SearchableVec,
        select::SelectState,
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::{
    appearance::ThemePreference,
    fonts::FontConfig,
    i18n::{Locale, LocaleConfig},
    library_view::{LibraryLayout, LibraryView},
    speech::{Speech, SpeechEvents},
    theme,
    update::{CheckNotice, UpdateAction, UpdateController, UpdateEvent, load_auto_update},
};
use genesis_core::{
    config::BucketConfig,
    db::{Bookmark, Document, Highlight, HighlightColor},
    library::{Library, LibraryEvents},
    llm::ReasoningEffort,
    preferences::Preferences,
};
use genesis_pdf::{
    links::PageLink,
    page_layout::PageLayout,
    pdf::{PageTone, PdfEvents, PdfRenderer, SearchMatch},
    text_layer::{PageRect, TextGlyph},
    thumbnails::ThumbnailEvents,
    toc::TocEntry,
};
use llm::{LlmEvents, LlmWorker};

/// How often an enabled auto-update looks for a newer release.
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

actions!(
    genesis,
    [
        /// Go to the next reader page.
        NextPage,
        /// Go to the previous reader page.
        PrevPage,
        /// Go to the first reader page.
        FirstPage,
        /// Go to the last reader page.
        LastPage,
        /// Scroll the reader page content up.
        ScrollUp,
        /// Scroll the reader page content down.
        ScrollDown,
        /// Zoom the reader page in.
        ZoomIn,
        /// Zoom the reader page out.
        ZoomOut,
        /// Reset reader zoom to fit the width.
        ZoomReset,
        /// Return to the library view.
        BackToLibrary,
        /// Open Settings.
        OpenSettings,
        /// Show the About dialog.
        About,
        /// Check for updates and show the About dialog.
        CheckForUpdates,
        /// Open the PDF file picker.
        OpenFile,
        /// Sync the configured bucket now.
        SyncNow,
        /// Toggle a bookmark on the current page.
        ToggleBookmark,
        /// Toggle the bookmarks sidebar panel.
        ToggleBookmarksPanel,
        /// Toggle the contents sidebar panel.
        ToggleContentsPanel,
        /// Copy the current text selection.
        CopySelection,
        /// Undo the last annotation or bookmark change.
        Undo,
        /// Explain the current text selection with the local model.
        ExplainSelection,
        /// Open the find bar.
        Find,
        /// Toggle full-screen mode.
        ToggleFullscreen,
        /// Quit the application.
        Quit
    ]
);

/// Key context for the reader's single-key shortcuts. `Input` is excluded so
/// typing in the find bar (for example "c" or space) edits the query instead
/// of triggering reader actions.
pub(crate) const READER_CONTEXT: &str = "Reader && !Input";

/// Key bindings for the whole app. The text inputs register their own.
#[must_use]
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
        KeyBinding::new("left", PrevPage, Some(READER_CONTEXT)),
        KeyBinding::new("right", NextPage, Some(READER_CONTEXT)),
        KeyBinding::new("up", ScrollUp, Some(READER_CONTEXT)),
        KeyBinding::new("down", ScrollDown, Some(READER_CONTEXT)),
        KeyBinding::new("k", PrevPage, Some(READER_CONTEXT)),
        KeyBinding::new("j", NextPage, Some(READER_CONTEXT)),
        KeyBinding::new("space", NextPage, Some(READER_CONTEXT)),
        KeyBinding::new("shift-space", PrevPage, Some(READER_CONTEXT)),
        KeyBinding::new("home", FirstPage, Some(READER_CONTEXT)),
        KeyBinding::new("end", LastPage, Some(READER_CONTEXT)),
        KeyBinding::new("+", ZoomIn, Some(READER_CONTEXT)),
        KeyBinding::new("=", ZoomIn, Some(READER_CONTEXT)),
        KeyBinding::new("-", ZoomOut, Some(READER_CONTEXT)),
        KeyBinding::new("f", ZoomReset, Some(READER_CONTEXT)),
        KeyBinding::new("b", ToggleBookmark, Some(READER_CONTEXT)),
        KeyBinding::new("m", ToggleBookmarksPanel, Some(READER_CONTEXT)),
        KeyBinding::new("c", ToggleContentsPanel, Some(READER_CONTEXT)),
        KeyBinding::new("cmd-c", CopySelection, Some(READER_CONTEXT)),
        KeyBinding::new("ctrl-c", CopySelection, Some(READER_CONTEXT)),
        KeyBinding::new("cmd-z", Undo, Some(READER_CONTEXT)),
        KeyBinding::new("ctrl-z", Undo, Some(READER_CONTEXT)),
        KeyBinding::new("e", ExplainSelection, Some(READER_CONTEXT)),
        KeyBinding::new("cmd-f", Find, Some(READER_CONTEXT)),
        KeyBinding::new("ctrl-f", Find, Some(READER_CONTEXT)),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        KeyBinding::new("f11", ToggleFullscreen, None),
    ]);
    bindings
}

/// The page underneath any modal. Settings is an overlay (`settings`
/// present), not a view, so opening it never replaces the page being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Library,
    Reader,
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

/// An action button shown on a toast.
#[derive(Clone, Debug)]
pub(crate) enum ToastAction {
    /// Continue the update flow.
    Update(UpdateAction),
    /// Open an imported document the user did not wait for.
    OpenDocument(Document),
}

/// A transient message shown in the bottom-right corner of the window.
#[derive(Clone, Debug)]
pub(crate) struct Toast {
    /// Text to show.
    pub message: SharedString,
    /// Tone of the message.
    pub kind: StatusKind,
    /// An optional button that continues the update flow or opens a document
    /// that finished importing. Toasts with an action stay until the user
    /// acts or dismisses them.
    pub action: Option<ToastAction>,
}

/// In-document find: query, results, and which match is active.
pub(crate) struct FindState {
    pub input: Entity<InputState>,
    pub query: String,
    pub matches: Vec<SearchMatch>,
    pub current: Option<usize>,
    /// Id of the current search, from the app-wide sequence; older worker
    /// results are ignored.
    pub search_id: u64,
    pub searching: bool,
}

/// Size of the rendered page on screen, in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PageSize {
    pub width: f32,
    pub height: f32,
}

/// One reader change that can be undone, with the state from before it.
pub(crate) enum UndoStep {
    /// Annotations before a highlight or underline change, and the color the
    /// underline button was using.
    Highlights {
        highlights: Vec<Highlight>,
        last_color: HighlightColor,
    },
    /// Bookmarks before a bookmark change.
    Bookmarks(Vec<Bookmark>),
}

pub(crate) struct ReaderState {
    pub document: Document,
    pub page: u32,
    pub page_count: u32,
    pub zoom: f32,
    pub generation: u64,
    /// Rendered tiles, indexed by tile number; `None` is a placeholder.
    pub tiles: Vec<Option<Arc<RenderImage>>>,
    /// Tone the current tiles were rasterized in, so a theme switch can tell
    /// they are stale.
    pub tone: PageTone,
    /// Geometry of the current page at the requested render width.
    pub layout: PageLayout,
    pub requested_tiles: HashSet<u32>,
    /// Height / width of every page, learned when the document loads.
    pub aspects: Vec<f32>,
    pub page_aspect: f32,
    pub display: PageSize,
    pub requested_width: u32,
    pub requested_logical_width: f32,
    pub loading: bool,
    pub error: Option<String>,
    pub bookmarks: Vec<Bookmark>,
    /// Every highlight of the open document, across all pages.
    pub highlights: Vec<Highlight>,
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
    /// Clickable link regions of the current page.
    pub links: Arc<Vec<PageLink>>,
    pub selection: Option<Selection>,
    pub selecting: bool,
    /// Color of the last annotation applied; the underline button uses it.
    pub last_color: HighlightColor,
    /// Annotation and bookmark states from before each change, oldest first,
    /// for undo.
    pub undo: Vec<UndoStep>,
    /// The last "explain this passage" request, shown in the sidebar.
    pub explain: Option<ExplainState>,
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

/// A passage sent to the local model, with the state of its answer.
#[derive(Clone)]
pub(crate) struct ExplainState {
    /// The selected passage, kept so the card can quote it and retry.
    pub text: String,
    /// Page the passage was selected on; the card only shows on that page.
    pub page: u32,
    /// Character offset of the passage in its page's text, used to choose
    /// the selected occurrence when the passage repeats on the page.
    pub passage_offset: usize,
    /// Glyph rectangle of the selection head in page fractions, used to
    /// place the card next to the passage.
    pub anchor: PageRect,
    /// Sequence number of this request; older answers are ignored.
    pub request_id: u64,
    pub status: ExplainStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExplainStatus {
    /// Waiting for the model.
    Loading,
    /// The model's explanation.
    Done(String),
    /// The stream failed after some text had arrived: the partial answer
    /// stays on screen, marked as incomplete, alongside what went wrong.
    Incomplete { answer: String, error: String },
    /// What went wrong, ready to show.
    Error(String),
}

impl ExplainStatus {
    /// Apply one streamed chunk. Returns whether the display changed; chunks
    /// arriving after an answer settled are stale and ignored.
    pub(crate) fn push_delta(&mut self, text: String) -> bool {
        match self {
            ExplainStatus::Loading => {
                *self = ExplainStatus::Done(text);
                true
            }
            ExplainStatus::Done(answer) => {
                answer.push_str(&text);
                true
            }
            ExplainStatus::Incomplete { .. } | ExplainStatus::Error(_) => false,
        }
    }

    /// The answer text, when the explanation has produced any. Shared by the
    /// card's copy and speak controls.
    pub(crate) fn answer(&self) -> Option<&str> {
        match self {
            ExplainStatus::Done(answer) | ExplainStatus::Incomplete { answer, .. }
                if !answer.trim().is_empty() =>
            {
                Some(answer)
            }
            _ => None,
        }
    }

    /// Settle after a failed stream. Text that already arrived is kept so a
    /// mid-stream failure does not throw away the part the user has read;
    /// a failure before any text arrived stays a plain error.
    pub(crate) fn fail(&mut self, error: String) {
        let status = std::mem::replace(self, ExplainStatus::Loading);
        *self = match status {
            ExplainStatus::Done(answer) if !answer.trim().is_empty() => {
                ExplainStatus::Incomplete { answer, error }
            }
            ExplainStatus::Incomplete { answer, .. } => ExplainStatus::Incomplete { answer, error },
            _ => ExplainStatus::Error(error),
        };
    }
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

/// Which category of Settings is shown in the content pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    /// Interface font and theme.
    #[default]
    Appearance,
    /// The AI assistant connection.
    Assistant,
    /// Storage bucket and sync.
    Sync,
    /// Application updates.
    Updates,
}

/// Whether (and how much) the AI assistant's model thinks before answering,
/// as form state. Applied on save.
pub(crate) struct ModelReasoningSettings {
    /// Let a reasoning model think before answering.
    pub enabled: bool,
    /// How much to reason when enabled.
    pub effort: ReasoningEffort,
}

/// The AI assistant's sampling parameters, as form state: text fields where
/// empty omits the parameter. Parsed into an `LlmConfig` on save.
pub(crate) struct ModelAdvancedSettings {
    /// Sampling temperature as text; empty omits it.
    pub temperature: Entity<InputState>,
    /// Nucleus sampling as text; empty omits it.
    pub top_p: Entity<InputState>,
    /// Top-k sampling as text; empty omits it.
    pub top_k: Entity<InputState>,
    /// Presence penalty as text; empty omits it.
    pub presence_penalty: Entity<InputState>,
    /// Repetition penalty as text; empty omits it.
    pub repetition_penalty: Entity<InputState>,
}

pub(crate) struct SettingsState {
    pub namespace: Entity<InputState>,
    /// Which category of Settings is shown.
    pub tab: SettingsTab,
    pub bucket: Entity<InputState>,
    pub prefix: Entity<InputState>,
    pub mount_path: Entity<InputState>,
    pub access_key: Entity<InputState>,
    pub secret_key: Entity<InputState>,
    pub auto_sync: bool,
    /// Sync through the mounted folder instead of the S3 API.
    pub use_mount: bool,
    /// The interface font edited in this form. Kept apart from
    /// [`GenesisApp::font`], which is what the running UI has applied, so a
    /// failed save can put the applied font back without losing the edit.
    pub font: FontConfig,
    pub font_family: Entity<SelectState<SearchableVec<SharedString>>>,
    /// Keeps the font-family select wired to the app while Settings is open.
    pub _font_family_subscription: Subscription,
    /// Light, dark, or follow the system (edited here, applied on save).
    pub theme_preference: ThemePreference,
    /// Local model server endpoint (OpenAI-compatible base URL).
    pub llm_endpoint: Entity<InputState>,
    /// Model name the local server knows.
    pub llm_model: Entity<InputState>,
    /// Optional bearer token for the local server.
    pub llm_api_key: Entity<InputState>,
    /// Whether/how much the model thinks before answering (applied on save).
    pub llm_reasoning_settings: ModelReasoningSettings,
    /// Sampling parameters as text fields (applied on save).
    pub llm_advanced_settings: ModelAdvancedSettings,
    /// A local model connection test is running.
    pub llm_testing: bool,
    /// Sequence number of the running connection test; 0 when none.
    pub llm_test_id: u64,
    /// Update automatically (edited here, applied on save).
    pub auto_update: bool,
}

/// The settings the running app applies, read from the persisted store.
///
/// [`GenesisApp::new`] loads through this at startup, and
/// `GenesisApp::reload_persisted_settings` loads through it after a failed
/// save and when Settings closes, so the running app has exactly the values
/// the next launch would read.
pub(crate) struct AppliedSettings {
    /// Bucket connection, with environment overrides applied at runtime.
    pub(crate) bucket_config: BucketConfig,
    /// Applied interface font.
    pub(crate) font: FontConfig,
    /// Applied theme choice.
    pub(crate) theme_preference: ThemePreference,
    /// Whether automatic updates are enabled.
    pub(crate) auto_update: bool,
}

impl AppliedSettings {
    /// Read the applied settings from the store the same way a launch does.
    pub(crate) fn load(prefs: &Preferences) -> Self {
        Self {
            bucket_config: BucketConfig::load(prefs).unwrap_or_default(),
            font: FontConfig::load(prefs).unwrap_or_default(),
            theme_preference: ThemePreference::load(prefs),
            auto_update: load_auto_update(prefs),
        }
    }
}

/// Root view and all shared application state.
pub struct GenesisApp {
    pub(crate) library: Library,
    prefs: Preferences,
    /// Version display and in-place update flow shown in About.
    pub(crate) update: Entity<UpdateController>,
    pub(crate) renderer: PdfRenderer,
    pub(crate) llm: LlmWorker,
    /// The OS speech utterance playing an explanation, if any.
    pub(crate) speech: Speech,
    /// Search, paging, and covers for the library screen.
    pub(crate) library_view: LibraryView,
    pub(crate) library_search: Entity<InputState>,
    pub(crate) view: View,
    pub(crate) reader: Option<ReaderState>,
    pub(crate) settings: Option<SettingsState>,
    pub(crate) status: Option<Status>,
    /// The toast currently shown, if any.
    pub(crate) toast: Option<Toast>,
    pub(crate) bucket_config: BucketConfig,
    /// The interface font currently applied (possibly a Settings preview).
    pub(crate) font: FontConfig,
    /// The theme choice currently applied (possibly a Settings preview).
    pub(crate) theme_preference: ThemePreference,
    /// Every installed family, plus the configured one, for the font picker.
    pub(crate) font_families: Vec<SharedString>,
    /// Whether to check for, download and install updates automatically (see
    /// [`load_auto_update`]).
    pub(crate) auto_update: bool,
    /// The open About window, focused instead of opening another.
    pub(crate) about_window: Option<AnyWindowHandle>,
    /// The in-window menu bar, where the platform has no global one (Linux).
    pub(crate) menu_bar: Option<Entity<AppMenuBar>>,
    pub(crate) sync_running: bool,
    focus_handle: FocusHandle,
    generation: u64,
    /// Bumped per explain request so late answers are dropped.
    explain_sequence: u64,
    /// Bumped per find request so chunks from a closed find bar are dropped.
    find_sequence: u64,
    /// Bumped per connection test so late answers are dropped.
    llm_test_sequence: u64,
    status_sequence: u64,
    toast_sequence: u64,
}

/// Version and revision of the running build, supplied by the binary.
#[derive(Clone, Debug)]
pub struct BuildInfo {
    /// Release version string.
    pub version: &'static str,
    /// Short commit hash the binary was built from.
    pub commit: &'static str,
}

/// Everything the composition root hands to a new app window.
pub struct AppServices {
    /// Document library handle.
    pub library: Library,
    /// Durable preferences handle.
    pub prefs: Preferences,
    /// Stream of library worker events.
    pub library_events: LibraryEvents,
    /// Build identity for the About dialog.
    pub build: BuildInfo,
}

impl GenesisApp {
    /// Build the app from its services, opening `initial_pdf` when given.
    pub fn new(
        services: AppServices,
        initial_pdf: Option<PathBuf>,
        open_urls: UnboundedReceiver<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let AppServices {
            library,
            prefs,
            library_events,
            build,
        } = services;
        let locale = LocaleConfig::load(&prefs).unwrap_or_default().locale;
        crate::i18n::apply(locale);
        let (mut library_view, thumbnail_events) = LibraryView::start(library.clone());
        library_view.set_layout(LibraryLayout::load(&prefs));
        let library_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("library.search_placeholder")));
        cx.subscribe(&library_search, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.library_view.set_query(input.read(cx).value().as_ref());
                cx.notify();
            }
        })
        .detach();
        let AppliedSettings {
            bucket_config,
            font,
            theme_preference,
            auto_update,
        } = AppliedSettings::load(&prefs);
        theme::set_mode(theme_preference.mode(window.appearance()), cx);
        let font_families = available_font_families(cx, &font.family);
        let update = cx.new(|_| UpdateController::new(build));
        // Outside macOS the platform keeps the menus to itself, so the
        // window draws them: hand them to the menu bar component.
        let menu_bar = (!cfg!(target_os = "macos")).then(|| {
            if let Some(menus) = cx.get_menus() {
                GlobalState::global_mut(cx).set_app_menus(menus);
            }
            AppMenuBar::new(cx)
        });
        // The toast's progress bar follows the controller's status.
        cx.observe(&update, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&update, |this, _, event: &UpdateEvent, cx| match event {
            UpdateEvent::Toast {
                message,
                kind,
                action,
            } => {
                this.show_toast(message.clone(), *kind, action.map(ToastAction::Update), cx);
            }
        })
        .detach();
        let (renderer, render_events) =
            PdfRenderer::start_for_library(library.library_dir().to_path_buf());
        let (llm, llm_events) = LlmWorker::start();
        let (speech, speech_events) = Speech::start();

        Self::spawn_render_pump(render_events, window, cx);
        Self::spawn_library_pump(library_events, window, cx);
        Self::spawn_thumbnail_pump(thumbnail_events, window, cx);
        Self::spawn_open_url_pump(open_urls, window, cx);
        Self::spawn_llm_pump(llm_events, window, cx);
        Self::spawn_speech_pump(speech_events, window, cx);

        cx.observe_window_bounds(window, |this, window, cx| {
            this.handle_resize(window, cx);
        })
        .detach();

        // While the choice is "System", follow the OS switching appearance.
        cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme_preference == ThemePreference::System {
                theme::set_mode(ThemePreference::System.mode(window.appearance()), cx);
                this.apply_font(cx);
                this.refresh_page_tone(window, cx);
            }
        })
        .detach();

        let mut app = Self {
            library,
            prefs,
            update,
            renderer,
            llm,
            speech,
            library_view,
            library_search,
            view: View::Library,
            reader: None,
            settings: None,
            status: None,
            toast: None,
            bucket_config,
            font,
            theme_preference,
            font_families,
            auto_update,
            about_window: None,
            menu_bar,
            sync_running: false,
            focus_handle: cx.focus_handle(),
            generation: 0,
            explain_sequence: 0,
            find_sequence: 0,
            llm_test_sequence: 0,
            status_sequence: 0,
            toast_sequence: 0,
        };
        if let Some(path) = initial_pdf {
            app.import_paths(vec![path], window, cx);
        }
        if app.bucket_config.auto_sync && app.bucket_config.validate().is_ok() {
            app.start_sync_effective(window, cx);
        }
        app.spawn_auto_sync(window, cx);
        app.spawn_auto_update_check(window, cx);
        // Focus the root so the window's key bindings work from launch,
        // before anything has been clicked.
        app.focus_handle.focus(window, cx);
        app
    }

    /// Check for updates at launch and then once per hour, for as long as
    /// auto-update is on. The loop keeps running while the setting is off (it
    /// just skips the check), so toggling it in Settings needs no restart.
    fn spawn_auto_update_check(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let updated = this.update_in(cx, |app, _window, cx| {
                    if app.auto_update {
                        app.update
                            .update(cx, |update, cx| update.check(CheckNotice::Silent, true, cx));
                    }
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor().timer(UPDATE_CHECK_INTERVAL).await;
            }
        })
        .detach();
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
                        app.start_sync_effective(window, cx);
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

    fn spawn_library_pump(mut events: LibraryEvents, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated =
                    this.update_in(cx, |app, _window, cx| app.handle_library_event(event, cx));
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_llm_pump(mut events: LlmEvents, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated =
                    this.update_in(cx, |app, _window, cx| app.handle_llm_event(event, cx));
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn spawn_speech_pump(mut events: SpeechEvents, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated =
                    this.update_in(cx, |app, _window, cx| app.handle_speech_event(event, cx));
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
                    if app.library_view.accept_cover(thumbnail) {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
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

    /// Show a toast in the bottom-right corner, replacing the previous one. A
    /// toast without an action hides itself after a few seconds; one with an
    /// action stays until the user acts on it or dismisses it.
    pub(crate) fn show_toast(
        &mut self,
        message: impl Into<SharedString>,
        kind: StatusKind,
        action: Option<ToastAction>,
        cx: &mut Context<Self>,
    ) {
        let actionable = action.is_some();
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            action,
        });
        self.toast_sequence += 1;
        if actionable {
            cx.notify();
            return;
        }
        let sequence = self.toast_sequence;
        let timeout = if kind == StatusKind::Error { 12 } else { 6 };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(timeout))
                .await;
            let _ = this.update(cx, |app, cx| {
                // An update in progress keeps its toast: the install will
                // replace it with the result.
                if app.toast_sequence == sequence && !app.update.read(cx).is_updating() {
                    app.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Hide the current toast and cancel its pending timeout.
    pub(crate) fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        self.toast = None;
        self.toast_sequence += 1;
        cx.notify();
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
        };

        // While the settings modal is open its context replaces the page's,
        // so reader shortcuts (page turns, explain, …) stay inert behind it
        // and Escape closes the modal instead of leaving the document.
        let key_context = if self.settings.is_some() {
            "Settings"
        } else {
            match self.view {
                View::Library => "Library",
                View::Reader => "Reader",
            }
        };

        let settings_overlay = self
            .settings
            .is_some()
            .then(|| self.render_settings(window, cx));
        let toast = self.toast_layer(cx);

        div()
            .id("app-root")
            .role(gpui_kit::Role::Application)
            .relative()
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
            .on_action(cx.listener(Self::handle_scroll_up))
            .on_action(cx.listener(Self::handle_scroll_down))
            .on_action(cx.listener(Self::handle_zoom_in))
            .on_action(cx.listener(Self::handle_zoom_out))
            .on_action(cx.listener(Self::handle_zoom_reset))
            .on_action(cx.listener(Self::handle_toggle_bookmark))
            .on_action(cx.listener(Self::handle_toggle_bookmarks_panel))
            .on_action(cx.listener(Self::handle_toggle_contents_panel))
            .on_action(cx.listener(Self::handle_copy_selection))
            .on_action(cx.listener(Self::handle_undo))
            .on_action(cx.listener(Self::handle_explain_selection))
            .on_action(cx.listener(Self::handle_find))
            .on_action(cx.listener(Self::handle_open_file))
            .on_action(cx.listener(Self::handle_open_settings))
            .on_action(cx.listener(Self::handle_about))
            .on_action(cx.listener(Self::handle_check_for_updates))
            .on_action(cx.listener(Self::handle_sync_action))
            .on_action(cx.listener(Self::handle_back))
            .on_action(cx.listener(Self::handle_toggle_fullscreen))
            .on_action(cx.listener(Self::handle_quit))
            .children(self.menu_bar.as_ref().map(|menu_bar| {
                div()
                    .h(px(32.))
                    .w_full()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::border())
                    .bg(theme::paper())
                    .child(menu_bar.clone())
            }))
            .child(content)
            .children(settings_overlay)
            .children(toast)
    }
}

/// The native menu bar, in `locale`. Menus are built once at startup and
/// rebuilt if the language ever changes at runtime.
#[must_use]
pub fn menus(locale: Locale) -> [Menu; 3] {
    use genesis_core::brand;
    let code = locale.code();
    let about = t!("menu.about", locale = code, brand = brand::DISPLAY_NAME);
    let quit = with_shortcut(
        t!("menu.quit", locale = code, brand = brand::DISPLAY_NAME),
        "⌘Q",
    );
    [
        Menu::new(brand::DISPLAY_NAME).items([
            MenuItem::action(about, About),
            MenuItem::action(t!("menu.check_updates", locale = code), CheckForUpdates),
            MenuItem::separator(),
            MenuItem::os_submenu(t!("menu.services", locale = code), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(
                with_shortcut(t!("menu.settings", locale = code), "⌘,"),
                OpenSettings,
            ),
            MenuItem::separator(),
            MenuItem::action(quit, Quit),
        ]),
        Menu::new(t!("menu.file", locale = code)).items([
            MenuItem::action(
                with_shortcut(t!("menu.open_pdf", locale = code), "⌘O"),
                OpenFile,
            ),
            MenuItem::action(
                with_shortcut(t!("menu.sync_bucket", locale = code), "⌘S"),
                SyncNow,
            ),
        ]),
        Menu::new(t!("menu.view", locale = code)).items([
            MenuItem::action(t!("menu.back_to_library", locale = code), BackToLibrary),
            MenuItem::separator(),
            MenuItem::action(
                with_shortcut(t!("menu.toggle_fullscreen", locale = code), "⌃⌘F"),
                ToggleFullscreen,
            ),
        ]),
    ]
}

/// A menu label with its keyboard shortcut after it, where a native menu
/// would show the equivalent.
fn with_shortcut(label: impl Into<SharedString>, shortcut: &str) -> SharedString {
    format!("{}  {shortcut}", label.into()).into()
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
    use super::{READER_CONTEXT, Selection, file_url_to_path};
    use gpui_kit::{KeyBindingContextPredicate, KeyContext};
    use std::path::PathBuf;

    #[test]
    fn selection_range_is_independent_of_drag_direction() {
        let forward = Selection { anchor: 3, head: 9 };
        let backward = Selection { anchor: 9, head: 3 };
        assert_eq!(forward.range(), (3, 9));
        assert_eq!(backward.range(), (3, 9));
    }

    #[test]
    fn reader_shortcuts_yield_to_a_focused_text_input() {
        let predicate = KeyBindingContextPredicate::parse(READER_CONTEXT).unwrap();
        let reader = KeyContext::parse("Reader").unwrap();
        let input = KeyContext::parse("Input").unwrap();
        assert!(predicate.eval(std::slice::from_ref(&reader)));
        assert!(!predicate.eval(&[reader, input]));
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
