//! The root view and shared application state.

mod actions;
mod library;
mod reader;
mod settings;

use std::{
    collections::HashSet,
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
    div,
    prelude::*,
    px,
};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::{fonts::FontConfig, library_view::LibraryView, theme, update::UpdateController};
use genesis_core::{
    config::BucketConfig,
    db::{Bookmark, Document},
    library::{Library, LibraryEvent, LibraryEvents},
    preferences::Preferences,
};
use genesis_pdf::{
    page_layout::{DEFAULT_ASPECT, PageLayout},
    pdf::{MAX_RENDER_WIDTH, PdfEvents, PdfRenderer, RenderOutcome, SearchMatch},
    text_flow::TextFlow,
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

/// Clamp a dragged sidebar edge at window x-coordinate `x` to sensible bounds.
fn clamp_sidebar_width(x: f32, viewport: f32) -> f32 {
    let max = (viewport - READER_PADDING - READER_MIN_WIDTH).max(SIDEBAR_MIN_WIDTH);
    x.clamp(SIDEBAR_MIN_WIDTH, max)
}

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
        CheckForUpdates,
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

/// Key context for the reader's single-key shortcuts. `Input` is excluded so
/// typing in the find bar (for example "c" or space) edits the query instead
/// of triggering reader actions.
pub(crate) const READER_CONTEXT: &str = "Reader && !Input";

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
        KeyBinding::new("left", PrevPage, Some(READER_CONTEXT)),
        KeyBinding::new("right", NextPage, Some(READER_CONTEXT)),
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
        KeyBinding::new("cmd-f", Find, Some(READER_CONTEXT)),
        KeyBinding::new("ctrl-f", Find, Some(READER_CONTEXT)),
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
    pub mount_path: Entity<InputState>,
    pub access_key: Entity<InputState>,
    pub secret_key: Entity<InputState>,
    pub auto_sync: bool,
    /// Sync through the mounted folder instead of the S3 API.
    pub use_mount: bool,
    pub font_family: Entity<SelectState<SearchableVec<SharedString>>>,
    /// Keeps the font-family select wired to the app while Settings is open.
    pub _font_family_subscription: Subscription,
}

pub struct GenesisApp {
    pub(crate) library: Library,
    prefs: Preferences,
    /// Version display and in-place update flow shown in About.
    pub(crate) update: Entity<UpdateController>,
    pub(crate) renderer: PdfRenderer,
    /// Search, paging, and covers for the library screen.
    pub(crate) library_view: LibraryView,
    pub(crate) library_search: Entity<InputState>,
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
    focus_handle: FocusHandle,
    generation: u64,
    status_sequence: u64,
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

impl GenesisApp {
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
        let (library_view, thumbnail_events) = LibraryView::start(library.clone());
        let library_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search titles…"));
        cx.subscribe(&library_search, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.library_view.set_query(input.read(cx).value().as_ref());
                cx.notify();
            }
        })
        .detach();
        let bucket_config = BucketConfig::load(&prefs).unwrap_or_default();
        let font = FontConfig::load(&prefs).unwrap_or_default();
        let font_families = available_font_families(cx, &font.family);
        let update = cx.new(|_| UpdateController::new(build));
        let (renderer, render_events) = PdfRenderer::start();

        Self::spawn_render_pump(render_events, window, cx);
        Self::spawn_library_pump(library_events, window, cx);
        Self::spawn_thumbnail_pump(thumbnail_events, window, cx);
        Self::spawn_open_url_pump(open_urls, window, cx);

        cx.observe_window_bounds(window, |this, window, cx| {
            this.handle_resize(window, cx);
        })
        .detach();

        let mut app = Self {
            library,
            prefs,
            update,
            renderer,
            library_view,
            library_search,
            view: View::Library,
            reader: None,
            settings: None,
            status: None,
            bucket_config,
            font,
            font_families,
            sync_running: false,
            focus_handle: cx.focus_handle(),
            generation: 0,
            status_sequence: 0,
        };
        if let Some(path) = initial_pdf {
            app.import_paths(vec![path], window, cx);
        }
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
            .on_action(cx.listener(Self::handle_check_for_updates))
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
    use super::{
        READER_CONTEXT, READER_PADDING, SIDEBAR_MIN_WIDTH, clamp_sidebar_width, file_url_to_path,
    };
    use gpui_kit::{KeyBindingContextPredicate, KeyContext};
    use std::path::PathBuf;

    #[test]
    fn reader_shortcuts_yield_to_a_focused_text_input() {
        let predicate = KeyBindingContextPredicate::parse(READER_CONTEXT).unwrap();
        let reader = KeyContext::parse("Reader").unwrap();
        let input = KeyContext::parse("Input").unwrap();
        assert!(predicate.eval(std::slice::from_ref(&reader)));
        assert!(!predicate.eval(&[reader, input]));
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
