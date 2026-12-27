//! Regression tests for CR-D-47: closing and reopening the find bar must not
//! restart search ids, or a chunk still in flight from the closed session is
//! accepted into the reopened session's results.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryPaths},
    preferences::Preferences,
};
use genesis_pdf::{
    page_layout::{DEFAULT_ASPECT, PageLayout},
    pdf::{PageTone, SearchMatch},
};
use gpui_kit::{Entity, ScrollHandle, TestAppContext, VisualTestContext};

use crate::app::{AppServices, BuildInfo, GenesisApp, PageSize, ReaderState, SidebarTab, View};

/// A scratch directory tree for one test, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("genesis-find-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("library")).unwrap();
        std::fs::create_dir_all(root.join("covers")).unwrap();
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Build the real `GenesisApp` in a headless test window over an in-memory
/// database, like the other reader regression suites.
fn open_app(cx: &mut TestAppContext, scratch: &Scratch) -> (Entity<GenesisApp>, VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        crate::i18n::init_for_tests();
        crate::theme::init(cx);
    });

    let db = Db::open_in_memory().unwrap();
    let prefs = Preferences::new(db.clone());
    let (library, library_events) = Library::open(
        db,
        LibraryPaths::new(scratch.root.join("library"), scratch.root.join("covers")),
        BucketConfig::default(),
    )
    .unwrap();
    let (_open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();
    let (app, vcx) = cx.add_window_view(|window, cx| {
        GenesisApp::new(
            AppServices {
                library,
                prefs,
                library_events,
                build: BuildInfo {
                    version: "test",
                    commit: "test",
                },
            },
            None,
            open_rx,
            window,
            cx,
        )
    });
    let vcx = vcx.clone();
    vcx.run_until_parked();
    (app, vcx)
}

/// A reader on a three-page document, with the find bar closed.
fn reader_state() -> ReaderState {
    ReaderState {
        document: Document {
            id: "doc".into(),
            title: "Book".into(),
            file_name: "book.pdf".into(),
            local_path: "/library/doc.pdf".into(),
            size_bytes: 3,
            page_count: Some(3),
            remote_key: None,
            bucket: None,
            created_at: 0,
            updated_at: 0,
            last_opened_at: None,
        },
        page: 0,
        page_count: 3,
        zoom: 1.0,
        generation: 7,
        tiles: Vec::new(),
        tone: PageTone::Natural,
        layout: PageLayout::default(),
        requested_tiles: HashSet::new(),
        aspects: Vec::new(),
        page_aspect: DEFAULT_ASPECT,
        display: PageSize::default(),
        requested_width: 0,
        requested_logical_width: 0.0,
        loading: false,
        error: None,
        bookmarks: Vec::new(),
        highlights: Vec::new(),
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
        last_color: Default::default(),
        undo: Vec::new(),
        explain: None,
        sidebar_tab: SidebarTab::Contents,
        show_sidebar: false,
        sidebar_width: 288.0,
        find: None,
    }
}

fn show_find_bar(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext) {
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| app.open_find(window, cx));
    });
}

/// Stand in for typing `query` into the find bar: put the text in the input
/// widget and run the change handler the widget's subscription calls.
fn type_query(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext, query: &str) {
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let input = app
                .reader
                .as_ref()
                .and_then(|reader| reader.find.as_ref())
                .expect("the find bar is open")
                .input
                .clone();
            input.update(cx, |input, cx| {
                input.set_value(query.to_string(), window, cx);
            });
            app.on_find_query_changed(cx);
        });
    });
}

/// `(document id, generation, search id)` of the current find session.
fn find_session(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext) -> (String, u64, u64) {
    app.update(vcx, |app, _| {
        let reader = app.reader.as_ref().expect("the reader is open");
        let find = reader.find.as_ref().expect("the find bar is open");
        (
            reader.document.id.clone(),
            reader.generation,
            find.search_id,
        )
    })
}

fn find_query(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext) -> String {
    app.update(vcx, |app, _| {
        app.reader
            .as_ref()
            .and_then(|reader| reader.find.as_ref())
            .map(|find| find.query.clone())
            .expect("the find bar is open")
    })
}

fn find_matches(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext) -> Vec<SearchMatch> {
    app.update(vcx, |app, _| {
        app.reader
            .as_ref()
            .and_then(|reader| reader.find.as_ref())
            .map(|find| find.matches.clone())
            .expect("the find bar is open")
    })
}

/// CR-D-47: close the find bar before the worker's chunk lands, reopen it,
/// retype the same query, and deliver the old chunk. It must be dropped, not
/// appended to the reopened session's results.
#[gpui_kit::test]
fn a_reopened_find_bar_rejects_a_stale_chunk_from_the_closed_session(cx: &mut TestAppContext) {
    // The renderer worker answers search requests from its own thread.
    cx.executor().allow_parking();
    let scratch = Scratch::new("stale-chunk");
    let (app, mut vcx) = open_app(cx, &scratch);
    app.update(&mut vcx, |app, _| {
        app.view = View::Reader;
        app.reader = Some(reader_state());
    });

    // First session: open find and type `needle`.
    show_find_bar(&app, &mut vcx);
    type_query(&app, &mut vcx, "needle");
    let (doc_id, generation, first_id) = find_session(&app, &mut vcx);
    assert_ne!(first_id, 0, "typing a query starts a search");
    assert_eq!(find_query(&app, &mut vcx), "needle");

    // Close find before the worker's chunk has been handled.
    app.update(&mut vcx, |app, cx| app.close_find(cx));
    app.update(&mut vcx, |app, _| {
        assert!(app.reader.as_ref().unwrap().find.is_none())
    });

    // Reopen find (fresh FindState) and type the same query again.
    show_find_bar(&app, &mut vcx);
    type_query(&app, &mut vcx, "needle");
    let (reopened_doc_id, reopened_generation, second_id) = find_session(&app, &mut vcx);
    assert_eq!(reopened_doc_id, doc_id);
    assert_eq!(reopened_generation, generation);
    assert_eq!(find_query(&app, &mut vcx), "needle");
    assert_ne!(
        second_id, first_id,
        "a reopened find bar must not reuse the closed session's search id"
    );

    // The old chunk arrives: document, generation and query all still match;
    // only its search id belongs to the closed session.
    let stale = SearchMatch {
        page: 0,
        start: 0,
        end: 6,
    };
    let jumped = app.update(&mut vcx, |app, _| {
        app.apply_search_result(
            doc_id.clone(),
            generation,
            first_id,
            "needle".to_string(),
            vec![stale],
            None,
        )
    });
    assert_eq!(
        jumped, None,
        "a chunk from the closed find session must not jump the reader"
    );
    assert_eq!(
        find_matches(&app, &mut vcx),
        Vec::new(),
        "a chunk from the closed find session must not enter the reopened results"
    );

    // The reopened session's own chunk is still accepted.
    let fresh = SearchMatch {
        page: 2,
        start: 4,
        end: 10,
    };
    let jumped = app.update(&mut vcx, |app, _| {
        app.apply_search_result(
            doc_id.clone(),
            generation,
            second_id,
            "needle".to_string(),
            vec![fresh.clone()],
            None,
        )
    });
    assert_eq!(
        jumped,
        Some(2),
        "the current session's match jumps to its page"
    );
    assert_eq!(find_matches(&app, &mut vcx), vec![fresh]);
}
