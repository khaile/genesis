//! Regression tests for the explanation worker: CR-D-29 (a mid-stream failure
//! must keep the text already streamed on screen, and a retry must replace it
//! cleanly) and CR-D-28 (dismissing or superseding an explanation cancels
//! its request so the single explain worker is free at once).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{collections::HashSet, path::PathBuf, sync::Arc};

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryPaths},
    llm::{CancelToken, LlmConfig},
    preferences::Preferences,
};
use genesis_pdf::{
    page_layout::{DEFAULT_ASPECT, PageLayout},
    pdf::PageTone,
    text_layer::PageRect,
};
use gpui_kit::{Entity, ScrollHandle, TestAppContext, VisualTestContext};

use super::{
    ExplainJob, ExplainStatus, LlmEvent, LlmEvents, LlmWorker, lists_model, start_latest_worker,
};
use crate::app::{
    AppServices, BuildInfo, ExplainState, GenesisApp, PageSize, ReaderState, SidebarTab, StatusKind,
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

#[test]
fn only_explanations_with_answer_text_offer_copy_and_speak() {
    assert_eq!(ExplainStatus::Loading.answer(), None);
    assert_eq!(ExplainStatus::Error("failed".to_string()).answer(), None);
    assert_eq!(ExplainStatus::Done(" \n ".to_string()).answer(), None);
    assert_eq!(
        ExplainStatus::Done("An answer.".to_string()).answer(),
        Some("An answer.")
    );
    assert_eq!(
        ExplainStatus::Incomplete {
            answer: "A partial answer.".to_string(),
            error: "stream stopped".to_string(),
        }
        .answer(),
        Some("A partial answer.")
    );
}

#[gpui_kit::test]
fn copying_the_explanation_copies_a_complete_or_partial_answer(cx: &mut TestAppContext) {
    let scratch = Scratch::new("copy-answer");
    let (app, mut vcx) = open_app(cx, &scratch, llm_config());

    for (status, expected) in [
        (
            ExplainStatus::Done("Trace validation checks conformance.".to_string()),
            "Trace validation checks conformance.",
        ),
        (
            ExplainStatus::Incomplete {
                answer: "A partial answer.".to_string(),
                error: "stream stopped".to_string(),
            },
            "A partial answer.",
        ),
    ] {
        vcx.update(|_, cx| {
            app.update(cx, |app, _| {
                app.reader = Some(reader_with_explain(explain_state(9, status.clone())));
            });
        });
        vcx.update(|_, cx| {
            app.update(cx, |app, cx| app.copy_explanation(cx));
        });
        let copied = vcx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert_eq!(copied, expected);
        let status = app.read_with(&vcx, |app, _| {
            app.status
                .as_ref()
                .map(|status| (status.kind, status.text.to_string()))
        });
        assert_eq!(
            status,
            Some((
                StatusKind::Success,
                format!("Copied {} characters", expected.chars().count())
            ))
        );
    }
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
    llm_config_at("http://127.0.0.1:9/v1")
}

fn llm_config_at(endpoint: &str) -> LlmConfig {
    LlmConfig {
        endpoint: endpoint.to_string(),
        model: "test-model".to_string(),
        ..LlmConfig::default()
    }
}

fn explain_job(request_id: u64, endpoint: &str) -> ExplainJob {
    ExplainJob {
        request_id,
        cancel: CancelToken::new(),
        config: llm_config_at(endpoint),
        document_title: "Book".to_string(),
        passage: format!("passage {request_id}"),
        passage_offset: 0,
        page_text: "passage".to_string(),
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

/// A local SSE server that streams `chunks[i]` tokens, `gap` apart, for the
/// i-th request — slow enough that a test can act while an answer is still
/// streaming. It yields on `started` each time a request reaches the server.
struct SlowSseServer {
    endpoint: String,
    started: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl SlowSseServer {
    fn start(chunks: &[usize], gap: Duration) -> Self {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (started_tx, started) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let chunks = chunks.to_vec();
        let handle = std::thread::spawn(move || {
            for count in chunks {
                let (mut stream, _) = listener.accept().unwrap();
                // Drain the whole request, body included: closing the socket
                // with unread request bytes resets the connection and can
                // discard the response the client has not read yet.
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    let read = stream.read(&mut buf).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..read]);
                    let text = String::from_utf8_lossy(&request);
                    let Some(headers_end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text[..headers_end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= headers_end + 4 + length {
                        break;
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
                let _ = started_tx.send(());
                for i in 0..count {
                    if server_stop.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(gap);
                    let piece = format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"t{i} \"}}}}]}}\n\n"
                    );
                    if stream.write_all(piece.as_bytes()).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
                let _ = stream.write_all(b"data: [DONE]\n\n");
                let _ = stream.flush();
            }
        });
        Self {
            endpoint: format!("http://{address}/v1"),
            started,
            stop,
            handle,
        }
    }

    /// Wait until the next request reaches the server.
    fn wait_for_request(&self) {
        self.started
            .recv_timeout(Duration::from_secs(10))
            .expect("a request should reach the server");
    }

    fn finish(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.started.try_recv();
        self.handle.join().unwrap();
    }
}

/// Wait for the next worker event matching `matches`, skipping the rest.
fn wait_for_event(events: &mut LlmEvents, mut matches: impl FnMut(&LlmEvent) -> bool) -> LlmEvent {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        while let Ok(event) = events.rx.try_recv() {
            if matches(&event) {
                return event;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the expected worker event did not arrive in time"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// CR-D-28: dismissing the explanation card must cancel the request streaming
/// for it, so the request ends at once instead of running out the answer.
#[test]
fn dismissing_an_explanation_cancels_its_stream() {
    let gap = Duration::from_millis(100);
    // One request that would stream for ~10 s if left alone.
    let server = SlowSseServer::start(&[100], gap);
    let (worker, mut events) = LlmWorker::start();

    let job = explain_job(1, &server.endpoint);
    let cancel = job.cancel.clone();
    worker.explain(job);
    server.wait_for_request();
    wait_for_event(&mut events, |event| {
        matches!(event, LlmEvent::ExplainDelta { request_id: 1, .. })
    });

    let dismissed_at = Instant::now();
    worker.cancel_explanation();

    let event = wait_for_event(&mut events, |event| {
        matches!(event, LlmEvent::Explained { request_id: 1, .. })
    });
    let elapsed = dismissed_at.elapsed();

    let LlmEvent::Explained { result, .. } = event else {
        unreachable!("the filter matched an Explained event");
    };
    let error = result.expect_err("a dismissed explanation should not finish as an answer");
    assert!(error.contains("cancelled"), "error was: {error}");
    assert!(cancel.is_cancelled());
    assert!(
        elapsed < Duration::from_secs(2),
        "dismissing took {elapsed:?} to stop the ~10 s stream"
    );
    drop(worker);
    server.finish();
}

/// CR-D-28: selecting another passage while an answer streams cancels the old
/// request, so the new explanation starts at once instead of waiting out the
/// old stream on the single explain worker.
#[test]
fn selecting_another_passage_cancels_the_streaming_explanation() {
    let gap = Duration::from_millis(100);
    // The first request would stream for ~10 s; the second answers at once.
    let server = SlowSseServer::start(&[100, 1], gap);
    let (worker, mut events) = LlmWorker::start();

    let first = explain_job(1, &server.endpoint);
    let first_cancel = first.cancel.clone();
    worker.explain(first);
    server.wait_for_request();
    wait_for_event(&mut events, |event| {
        matches!(event, LlmEvent::ExplainDelta { request_id: 1, .. })
    });

    let selected_at = Instant::now();
    worker.explain(explain_job(2, &server.endpoint));

    // The worker runs one job at a time: job 2 can only stream promptly if
    // job 1 was cancelled rather than left to finish its ~10 s answer.
    wait_for_event(&mut events, |event| {
        matches!(event, LlmEvent::ExplainDelta { request_id: 2, .. })
    });
    let elapsed = selected_at.elapsed();

    assert!(first_cancel.is_cancelled());
    assert!(
        elapsed < Duration::from_secs(2),
        "the next explanation waited {elapsed:?} for the old stream"
    );
    let answer = wait_for_event(&mut events, |event| {
        matches!(event, LlmEvent::Explained { request_id: 2, .. })
    });
    let LlmEvent::Explained { result, .. } = answer else {
        unreachable!("the filter matched an Explained event");
    };
    assert!(
        result.is_ok(),
        "the new explanation should finish: {result:?}"
    );
    drop(worker);
    server.finish();
}

/// A job dismissed while it was queued behind a running one must not start:
/// nobody shows its answer, so streaming it would only keep the worker busy.
#[test]
fn a_job_dismissed_while_queued_is_never_started() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (started_tx, started_rx) = mpsc::channel::<u64>();
    let (ran_tx, ran_rx) = mpsc::channel::<u64>();
    let tx = start_latest_worker(
        "test-latest-worker",
        |job: &(u64, Arc<AtomicBool>)| job.1.load(Ordering::SeqCst),
        move |job: (u64, Arc<AtomicBool>)| {
            started_tx.send(job.0).unwrap();
            if job.0 == 1 {
                release_rx.recv().unwrap();
            }
            ran_tx.send(job.0).unwrap();
        },
    );

    tx.send((1, Arc::new(AtomicBool::new(false)))).unwrap();
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        1,
        "the first job should start"
    );

    // Queue job 2 and dismiss it while job 1 still holds the worker.
    let dismissed = Arc::new(AtomicBool::new(false));
    tx.send((2, dismissed.clone())).unwrap();
    dismissed.store(true, Ordering::SeqCst);

    // Job 1 finishes: the worker must skip job 2 instead of streaming it.
    release_tx.send(()).unwrap();
    assert_eq!(ran_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
    assert!(
        started_rx.recv_timeout(Duration::from_millis(250)).is_err(),
        "a dismissed queued job should never start"
    );
}

/// CR-D-28: dismissing the card through the app drops it and cancels the
/// request the worker holds for it.
#[gpui_kit::test]
fn dismissing_the_card_cancels_the_request_it_started(cx: &mut TestAppContext) {
    // The worker really runs the job (against a closed port); let its wake-up
    // reach the test executor.
    cx.executor().allow_parking();
    let scratch = Scratch::new("dismiss-card");
    let (app, mut vcx) = open_app(cx, &scratch, llm_config());
    vcx.update(|_, cx| {
        app.update(cx, |app, _| {
            app.reader = Some(reader_with_explain(explain_state(
                7,
                ExplainStatus::Loading,
            )));
        });
    });

    let cancel = CancelToken::new();
    vcx.update(|_, cx| {
        app.update(cx, |app, _| {
            let mut job = explain_job(7, "http://127.0.0.1:9/v1");
            job.cancel = cancel.clone();
            app.llm.explain(job);
        });
    });
    assert!(!cancel.is_cancelled());

    vcx.update(|_, cx| {
        app.update(cx, |app, cx| app.clear_explanation(cx));
    });

    assert_eq!(explain_status(&app, &mut vcx), None);
    assert!(
        cancel.is_cancelled(),
        "dismissing the card should cancel its request"
    );
}
