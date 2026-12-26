//! Regression tests for CR-D-29: a mid-stream failure must keep the text
//! already streamed on screen, and a retry must replace it cleanly.

use std::{collections::HashSet, path::PathBuf, sync::Arc};

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryPaths},
    llm::LlmConfig,
    preferences::Preferences,
};
use genesis_pdf::{
    page_layout::{DEFAULT_ASPECT, PageLayout},
    pdf::PageTone,
    text_layer::PageRect,
};
use gpui_kit::{Entity, ScrollHandle, TestAppContext, VisualTestContext};

use super::{ExplainStatus, LlmEvent, lists_model};
use crate::app::{
    AppServices, BuildInfo, ExplainState, GenesisApp, PageSize, ReaderState, SidebarTab,
};

#[test]
fn a_bare_model_name_matches_ollama_tagged_ids() {
    let models = vec!["llama3.2:latest".to_string(), "qwen2.5:7b".to_string()];
    assert!(lists_model(&models, "llama3.2"));
    assert!(lists_model(&models, "llama3.2:latest"));
    assert!(lists_model(&models, "qwen2.5:7b"));
    assert!(!lists_model(&models, "llama3.3"));
    assert!(!lists_model(&models, "qwen2"));
    assert!(!lists_model(&models, "llama3.2:7b"));
}

#[test]
fn a_failed_stream_keeps_the_text_already_streamed() {
    let mut status = ExplainStatus::Loading;
    assert!(status.push_delta("The passage argues that ".to_string()));
    assert!(status.push_delta("power corrupts.".to_string()));
    assert_eq!(
        status,
        ExplainStatus::Done("The passage argues that power corrupts.".to_string())
    );

    status.fail("could not read the model's reply: connection reset".to_string());
    assert_eq!(
        status,
        ExplainStatus::Incomplete {
            answer: "The passage argues that power corrupts.".to_string(),
            error: "could not read the model's reply: connection reset".to_string(),
        }
    );

    // Late chunks from the dead stream cannot mutate the settled state.
    assert!(!status.push_delta(" more".to_string()));
    assert_eq!(
        status,
        ExplainStatus::Incomplete {
            answer: "The passage argues that power corrupts.".to_string(),
            error: "could not read the model's reply: connection reset".to_string(),
        }
    );
}

#[test]
fn a_failure_without_any_text_stays_a_plain_error() {
    let mut loading = ExplainStatus::Loading;
    loading.fail("the stream stalled".to_string());
    assert_eq!(
        loading,
        ExplainStatus::Error("the stream stalled".to_string())
    );

    // Whitespace alone is not worth keeping on screen as an answer.
    let mut blank = ExplainStatus::Done("\n  ".to_string());
    blank.fail("the stream stalled".to_string());
    assert_eq!(
        blank,
        ExplainStatus::Error("the stream stalled".to_string())
    );
}

/// A scratch directory tree for one test, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("genesis-llm-{}-{name}", std::process::id()));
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
/// database, with `config` stored as the model settings.
fn open_app(
    cx: &mut TestAppContext,
    scratch: &Scratch,
    config: LlmConfig,
) -> (Entity<GenesisApp>, VisualTestContext) {
    // `crate::i18n::init` extends GPUI Component's translation backend and
    // panics if called twice in one process; the settings tests own that
    // one-time init. These tests only need the theme for the app to build.
    cx.update(gpui_kit::init);
    cx.update(crate::theme::init);

    let db = Db::open_in_memory().unwrap();
    let prefs = Preferences::new(db.clone());
    config.save(&prefs).unwrap();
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

fn explain_state(request_id: u64, status: ExplainStatus) -> ExplainState {
    ExplainState {
        text: "the selected passage".to_string(),
        page: 0,
        passage_offset: 0,
        anchor: PageRect::default(),
        request_id,
        status,
    }
}

fn reader_with_explain(explain: ExplainState) -> ReaderState {
    ReaderState {
        document: Document {
            id: "doc".into(),
            title: "Book".into(),
            file_name: "book.pdf".into(),
            local_path: "/library/doc.pdf".into(),
            size_bytes: 3,
            page_count: Some(1),
            remote_key: None,
            bucket: None,
            created_at: 0,
            updated_at: 0,
            last_opened_at: None,
        },
        page: 0,
        page_count: 1,
        zoom: 1.0,
        generation: 0,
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
        explain: Some(explain),
        sidebar_tab: SidebarTab::Contents,
        show_sidebar: false,
        sidebar_width: 288.0,
        find: None,
    }
}

fn llm_config() -> LlmConfig {
    LlmConfig {
        endpoint: "http://127.0.0.1:9/v1".to_string(),
        model: "test-model".to_string(),
        ..LlmConfig::default()
    }
}

fn apply(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext, event: LlmEvent) {
    vcx.update(|_, cx| {
        app.update(cx, |app, cx| app.handle_llm_event(event, cx));
    });
}

fn explain_status(
    app: &Entity<GenesisApp>,
    vcx: &mut VisualTestContext,
) -> Option<(u64, ExplainStatus)> {
    app.update(vcx, |app, _| {
        app.reader
            .as_ref()
            .and_then(|reader| reader.explain.as_ref())
            .map(|explain| (explain.request_id, explain.status.clone()))
    })
}

#[gpui_kit::test]
fn a_mid_stream_error_keeps_the_partial_answer_and_retry_clears_it(cx: &mut TestAppContext) {
    // Retry hands the real worker thread a job; let its wake-up reach the
    // test executor.
    cx.executor().allow_parking();
    let scratch = Scratch::new("mid-stream");
    let (app, mut vcx) = open_app(cx, &scratch, llm_config());
    vcx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.reader = Some(reader_with_explain(explain_state(
                7,
                ExplainStatus::Loading,
            )));
        });
    });

    apply(
        &app,
        &mut vcx,
        LlmEvent::ExplainDelta {
            request_id: 7,
            text: "The passage argues that ".to_string(),
        },
    );
    apply(
        &app,
        &mut vcx,
        LlmEvent::ExplainDelta {
            request_id: 7,
            text: "power corrupts.".to_string(),
        },
    );
    apply(
        &app,
        &mut vcx,
        LlmEvent::Explained {
            request_id: 7,
            result: Err("could not read the model's reply: connection reset".to_string()),
        },
    );

    assert_eq!(
        explain_status(&app, &mut vcx),
        Some((
            7,
            ExplainStatus::Incomplete {
                answer: "The passage argues that power corrupts.".to_string(),
                error: "could not read the model's reply: connection reset".to_string(),
            }
        ))
    );

    // Retry starts a fresh request: the old partial answer is gone and a new
    // request id keeps late events from the interrupted stream out.
    vcx.update(|_, cx| {
        app.update(cx, |app, cx| app.retry_explanation(cx));
    });
    let (request_id, status) = explain_status(&app, &mut vcx).unwrap();
    assert_ne!(request_id, 7);
    assert_eq!(status, ExplainStatus::Loading);
}

#[gpui_kit::test]
fn a_successful_stream_still_shows_only_the_final_answer(cx: &mut TestAppContext) {
    let scratch = Scratch::new("success");
    let (app, mut vcx) = open_app(cx, &scratch, llm_config());
    vcx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.reader = Some(reader_with_explain(explain_state(
                3,
                ExplainStatus::Loading,
            )));
        });
    });

    apply(
        &app,
        &mut vcx,
        LlmEvent::ExplainDelta {
            request_id: 3,
            text: "raw streamed ".to_string(),
        },
    );
    apply(
        &app,
        &mut vcx,
        LlmEvent::Explained {
            request_id: 3,
            result: Ok("The normalized answer.".to_string()),
        },
    );

    assert_eq!(
        explain_status(&app, &mut vcx),
        Some((3, ExplainStatus::Done("The normalized answer.".to_string())))
    );
}
