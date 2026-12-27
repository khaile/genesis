//! Regression tests for CR-D-55: searching a document that failed to open
//! must not leave the find bar stuck on "Searching…".
//!
//! The PDF worker answers a search for a document it never loaded with a
//! failure; the find state has to settle that request so the bar shows the
//! result instead of a spinner that never ends.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryPaths},
    preferences::Preferences,
};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};

use crate::app::{AppServices, BuildInfo, GenesisApp};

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

/// The real app in a headless test window over an in-memory database.
struct TestApp {
    app: Entity<GenesisApp>,
    vcx: VisualTestContext,
}

fn open_app(cx: &mut TestAppContext, scratch: &Scratch) -> TestApp {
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
    TestApp { app, vcx }
}

/// A document row pointing at bytes that are not a PDF. Opening it fails in
/// the worker while the reader keeps its state on the error page.
fn broken_document(path: &Path, bytes: &[u8]) -> Document {
    Document {
        id: "doc-cr-d-55".to_string(),
        title: "Broken".to_string(),
        file_name: "broken.pdf".to_string(),
        local_path: path.to_string_lossy().into_owned(),
        size_bytes: bytes.len() as u64,
        page_count: None,
        remote_key: None,
        bucket: None,
        created_at: 0,
        updated_at: 0,
        last_opened_at: None,
    }
}

/// Let the foreground executor run and the PDF worker thread make progress
/// until `done` holds for the app state.
fn pump_until(
    vcx: &mut VisualTestContext,
    app: &Entity<GenesisApp>,
    mut done: impl FnMut(&GenesisApp) -> bool,
) -> bool {
    for _ in 0..200 {
        vcx.run_until_parked();
        if app.update(vcx, |app, _| done(app)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    app.update(vcx, |app, _| done(app))
}

/// CR-D-55: after a corrupt PDF fails to open, searching from the find bar
/// leaves `find.searching` true forever. The worker answers the search with
/// `Failed("document is not open")`; handling that must settle the find state
/// so the bar stops showing "Searching…", without disturbing the load error
/// shown on the error page.
#[gpui_kit::test]
fn cr_d_55_failed_search_clears_the_searching_indicator(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-55-failed-search");
    let bytes = b"this is not a PDF file";
    let path = scratch.root.join("broken.pdf");
    std::fs::write(&path, bytes).unwrap();
    let document = broken_document(&path, bytes);

    let mut t = open_app(cx, &scratch);
    t.vcx.update(|window, cx| {
        t.app
            .update(cx, |app, cx| app.open_document(document, window, cx));
    });

    assert!(
        pump_until(&mut t.vcx, &t.app, |app| {
            app.reader
                .as_ref()
                .is_some_and(|reader| reader.error.is_some())
        }),
        "the corrupt PDF never reported a failure"
    );
    let load_error = t.app.update(&mut t.vcx, |app, _| {
        app.reader.as_ref().and_then(|reader| reader.error.clone())
    });

    // ⌘F still opens the find bar on the error page.
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| app.open_find(window, cx));
    });
    let input = t.app.update(&mut t.vcx, |app, _| {
        app.reader
            .as_ref()
            .unwrap()
            .find
            .as_ref()
            .unwrap()
            .input
            .clone()
    });

    // Type a query through the same Change event a keystroke emits.
    t.vcx.update(|window, cx| {
        input.update(cx, |input, cx| input.replace_all("needle", window, cx));
    });
    t.app.update(&mut t.vcx, |app, _| {
        let find = app.reader.as_ref().unwrap().find.as_ref().unwrap();
        assert_eq!(find.query, "needle");
        assert!(find.searching, "typing a query must start a search");
    });

    // The worker has no loaded document, so it answers the Search command
    // with a failure. Handling that failure must settle the indicator.
    assert!(
        pump_until(&mut t.vcx, &t.app, |app| {
            app.reader
                .as_ref()
                .and_then(|reader| reader.find.as_ref())
                .is_some_and(|find| !find.searching)
        }),
        "CR-D-55: find.searching stayed true after the search failed; the find bar shows \"Searching…\" forever"
    );

    t.app.update(&mut t.vcx, |app, _| {
        let reader = app.reader.as_ref().expect("failed open keeps the reader");
        assert_eq!(
            reader.error, load_error,
            "a failed search must not replace the document's load error"
        );
        let find = reader.find.as_ref().expect("the find bar stays open");
        assert!(!find.searching);
        assert!(find.matches.is_empty(), "a failed search has no matches");
        assert_eq!(find.current, None);
    });
}
