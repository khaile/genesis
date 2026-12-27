//! Regression tests for CR-D-48: a slow import finishing in the background
//! must not steal the current view or dismiss an open modal (such as Settings
//! with unsaved edits).
//!
//! Policy locked in here: when an import completes, the new document is opened
//! automatically only if the user is still on the exact view and document they
//! started the import from and no modal is open. Otherwise the view and any
//! open modal stay untouched, and a toast offers the document in one click.

use std::path::PathBuf;

use genesis_core::{
    config::BucketConfig,
    db::{Db, Document},
    library::{Library, LibraryPaths},
    preferences::Preferences,
};
use gpui_kit::{Entity, ExternalPaths, TestAppContext, VisualTestContext};
use tokio::sync::mpsc::UnboundedSender;

use super::ImportOrigin;
use crate::app::{AppServices, BuildInfo, GenesisApp, SettingsTab, StatusKind, ToastAction, View};

/// A scratch directory tree for one test, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("genesis-import-{}-{name}", std::process::id()));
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

/// The real app in a headless test window plus the handles a CR-D-48 test
/// needs to act as the user and to deliver OS "Open With" URLs.
struct TestApp {
    app: Entity<GenesisApp>,
    prefs: Preferences,
    vcx: VisualTestContext,
    open_tx: UnboundedSender<String>,
}

/// Build the real `GenesisApp` in a headless test window over an in-memory
/// database.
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
    let (open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();
    let (app, vcx) = cx.add_window_view(|window, cx| {
        GenesisApp::new(
            AppServices {
                library,
                prefs: prefs.clone(),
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
    TestApp {
        app,
        prefs,
        vcx,
        open_tx,
    }
}

/// A minimal one-page PDF; `label` makes each file's bytes (and content id)
/// unique.
fn tiny_pdf(label: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
    }
    let xref_offset = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out.extend_from_slice(label.as_bytes());
    out
}

fn write_pdf(scratch: &Scratch, file_name: &str, label: &str) -> PathBuf {
    let path = scratch.root.join(file_name);
    std::fs::write(&path, tiny_pdf(label)).unwrap();
    path
}

/// Put a PDF into the library and return its row (the state an import yields
/// when it finishes).
fn import_document(t: &mut TestApp, scratch: &Scratch, file_name: &str, label: &str) -> Document {
    let path = write_pdf(scratch, file_name, label);
    t.app
        .update(&mut t.vcx, |app, _| app.library.import_file(&path).unwrap())
}

/// Show `document` in the reader, as a click in the library would.
fn open_document(t: &mut TestApp, document: &Document) {
    let document = document.clone();
    t.vcx.update(|window, cx| {
        t.app
            .update(cx, |app, cx| app.open_document(document, window, cx));
    });
    t.vcx.run_until_parked();
}

/// Snapshot where the user is when they start an import (the state the
/// completion gate compares against).
fn import_origin(t: &mut TestApp) -> ImportOrigin {
    t.app.update(&mut t.vcx, |app, _| app.import_origin())
}

/// Deliver an import's result to the UI, as the background task does when the
/// import finishes.
fn finish_import(t: &mut TestApp, origin: &ImportOrigin, document: &Document) {
    let origin = origin.clone();
    let document = document.clone();
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| {
            app.finish_import(&origin, document, window, cx)
        });
    });
    t.vcx.run_until_parked();
}

fn reader_document_id(t: &mut TestApp) -> Option<String> {
    t.app.update(&mut t.vcx, |app, _| {
        app.reader.as_ref().map(|reader| reader.document.id.clone())
    })
}

/// Open Settings on the Sync tab and leave unsaved bucket and LLM edits in
/// the form, as in the CR-D-48 reproduction.
fn open_settings_and_edit_drafts(t: &mut TestApp, bucket: &str, endpoint: &str) {
    let bucket = bucket.to_string();
    let endpoint = endpoint.to_string();
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Sync, window, cx);
            let settings = app.settings.as_mut().expect("Settings opens");
            settings.bucket.update(cx, |input, cx| {
                input.set_value(bucket.clone(), window, cx);
            });
            settings.namespace.update(cx, |input, cx| {
                input.set_value("unsaved-namespace".to_string(), window, cx);
            });
            settings.llm_endpoint.update(cx, |input, cx| {
                input.set_value(endpoint.clone(), window, cx);
            });
            settings.llm_model.update(cx, |input, cx| {
                input.set_value("unsaved-model".to_string(), window, cx);
            });
            settings.auto_sync = true;
        });
    });
}

/// The modal is still open and still holds every draft value typed into it.
fn assert_settings_kept_unsaved_drafts(t: &mut TestApp, bucket: &str, endpoint: &str) {
    let bucket = bucket.to_string();
    let endpoint = endpoint.to_string();
    t.vcx.update(|_window, cx| {
        t.app.update(cx, |app, cx| {
            let settings = app
                .settings
                .as_ref()
                .expect("CR-D-48: import completion closed Settings");
            assert_eq!(settings.tab, SettingsTab::Sync);
            assert_eq!(
                settings.bucket.read(cx).value().to_string(),
                bucket,
                "CR-D-48: import completion reset the unsaved bucket draft"
            );
            assert_eq!(
                settings.namespace.read(cx).value().to_string(),
                "unsaved-namespace",
                "CR-D-48: import completion reset the unsaved namespace draft"
            );
            assert_eq!(
                settings.llm_endpoint.read(cx).value().to_string(),
                endpoint,
                "CR-D-48: import completion reset the unsaved LLM endpoint draft"
            );
            assert_eq!(
                settings.llm_model.read(cx).value().to_string(),
                "unsaved-model",
                "CR-D-48: import completion reset the unsaved LLM model draft"
            );
            assert!(
                settings.auto_sync,
                "CR-D-48: import completion reset an unsaved toggle"
            );
        });
    });
}

/// The background import left a success toast whose action opens `file_name`.
/// Returns the document's id and the action, so the test can also verify the
/// one-click route.
fn assert_import_ready_toast(t: &mut TestApp, file_name: &str) -> (String, ToastAction) {
    let file_name = file_name.to_string();
    t.app.update(&mut t.vcx, |app, _| {
        let toast = app
            .toast
            .as_ref()
            .expect("CR-D-48: a background import must offer the finished document in a toast");
        assert_eq!(toast.kind, StatusKind::Success);
        match toast.action.as_ref() {
            Some(ToastAction::OpenDocument(document)) => {
                assert_eq!(document.file_name, file_name);
                (document.id.clone(), toast.action.clone().unwrap())
            }
            other => panic!("expected a ToastAction::OpenDocument, got {other:?}"),
        }
    })
}

/// Activate the toast's action button.
fn activate_toast_action(t: &mut TestApp, action: ToastAction) {
    t.vcx.update(|window, cx| {
        t.app
            .update(cx, |app, cx| app.handle_toast_action(action, window, cx));
    });
    t.vcx.run_until_parked();
}

/// CR-D-48: the completion gate allows auto-open only while the user is still
/// on the exact view and document the import started from and no modal is
/// open. This is the store-level rule every entry point funnels through.
#[gpui_kit::test]
fn cr_d_48_completion_gate_only_allows_the_originating_view(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-gate");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "gate-a");
    let doc_c = import_document(&mut t, &scratch, "c.pdf", "gate-c");

    // An import started on the library, then an import started while reading A.
    let library_origin = import_origin(&mut t);
    open_document(&mut t, &doc_a);
    let reader_origin = import_origin(&mut t);

    let may_open = |t: &mut TestApp, origin: &ImportOrigin| {
        let origin = origin.clone();
        t.app.update(&mut t.vcx, |app, _| {
            app.may_open_on_import_completion(&origin)
        })
    };

    // Reading A is no longer the library where the first import started...
    assert!(
        !may_open(&mut t, &library_origin),
        "CR-D-48: completion from the library must not open over the reader"
    );
    // ...but it is still the state the second import started from.
    assert!(may_open(&mut t, &reader_origin));

    // Navigating to a different document closes the gate.
    open_document(&mut t, &doc_c);
    assert!(
        !may_open(&mut t, &reader_origin),
        "CR-D-48: completion must not steal the reader after navigating to C"
    );

    // Returning to A restores the exact initiating state.
    open_document(&mut t, &doc_a);
    assert!(may_open(&mut t, &reader_origin));

    // Any open modal (Settings) closes the gate even on the same document.
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| {
            app.open_settings_tab(SettingsTab::Appearance, window, cx);
        });
    });
    assert!(
        !may_open(&mut t, &reader_origin),
        "CR-D-48: completion must not dismiss Settings"
    );
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| app.close_settings(window, cx));
    });
    assert!(may_open(&mut t, &reader_origin));

    // Back on the library: matches the library origin, not the reader origin.
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| app.back_to_library(window, cx));
    });
    assert!(may_open(&mut t, &library_origin));
    assert!(
        !may_open(&mut t, &reader_origin),
        "CR-D-48: completion must not reopen the reader after leaving it"
    );
}

/// CR-D-48: the reported reproduction. Reading A, the user starts importing B,
/// then opens Settings and edits bucket/LLM fields. When B finishes, Settings
/// must stay open with every draft value intact and the reader must still
/// show A. B is offered in a toast that opens it in one click.
#[gpui_kit::test]
fn cr_d_48_import_completing_while_settings_is_open_keeps_modal_drafts_and_reader(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-settings-open");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "settings-a");
    open_document(&mut t, &doc_a);
    let doc_b = import_document(&mut t, &scratch, "b.pdf", "settings-b");
    let saved_before = BucketConfig::from_preferences(&t.prefs).unwrap();

    // The import of B starts while the user is reading A.
    let origin = import_origin(&mut t);

    // While it runs, the user opens Settings and edits bucket and LLM fields
    // without saving.
    open_settings_and_edit_drafts(&mut t, "draft-bucket", "http://draft.invalid/v1");

    // The import of B finishes in the background.
    finish_import(&mut t, &origin, &doc_b);

    // Settings stayed open with every draft value, and unsaved edits were not
    // silently persisted or applied.
    assert_settings_kept_unsaved_drafts(&mut t, "draft-bucket", "http://draft.invalid/v1");
    assert_eq!(
        BucketConfig::from_preferences(&t.prefs).unwrap(),
        saved_before,
        "CR-D-48: import completion persisted the unsaved Settings form"
    );

    // The reader still shows A, the original document.
    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_a.id.clone()),
        "CR-D-48: import completion replaced the document being read"
    );
    t.app.update(&mut t.vcx, |app, _| {
        assert_eq!(app.view, View::Reader);
    });

    // B is offered in a toast; activating its action opens B.
    let (imported_id, action) = assert_import_ready_toast(&mut t, "b.pdf");
    assert_eq!(imported_id, doc_b.id);
    activate_toast_action(&mut t, action);
    assert_eq!(reader_document_id(&mut t), Some(doc_b.id));
    t.app.update(&mut t.vcx, |app, _| {
        assert!(
            app.toast.is_none(),
            "the toast closes once the document opens"
        );
    });
}

/// CR-D-48: if the user navigates to another document while an import runs,
/// its completion must leave the reader on the document the user chose.
#[gpui_kit::test]
fn cr_d_48_import_completing_after_navigating_away_keeps_the_current_document(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-navigated");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "nav-a");
    let doc_c = import_document(&mut t, &scratch, "c.pdf", "nav-c");
    open_document(&mut t, &doc_a);
    let doc_b = import_document(&mut t, &scratch, "b.pdf", "nav-b");

    // Import of B starts while reading A.
    let origin = import_origin(&mut t);

    // The user moves to C before B finishes.
    open_document(&mut t, &doc_c);

    // B finishes in the background.
    finish_import(&mut t, &origin, &doc_b);

    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_c.id.clone()),
        "CR-D-48: import completion moved the user off their current document"
    );
    t.app.update(&mut t.vcx, |app, _| {
        assert!(app.settings.is_none());
        assert_eq!(app.view, View::Reader);
    });

    let (imported_id, action) = assert_import_ready_toast(&mut t, "b.pdf");
    assert_eq!(imported_id, doc_b.id);

    // The one-click route still reaches B when the user asks for it.
    activate_toast_action(&mut t, action);
    assert_eq!(reader_document_id(&mut t), Some(doc_b.id));
}

/// CR-D-48: documented policy for the common case — the user waits on the
/// initiating reader view with no modal open, so the existing auto-open
/// behavior is retained.
#[gpui_kit::test]
fn cr_d_48_import_completing_on_the_initiating_reader_view_still_opens_the_document(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-waits-reader");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "waits-reader-a");
    open_document(&mut t, &doc_a);
    let doc_b = import_document(&mut t, &scratch, "b.pdf", "waits-reader-b");

    let origin = import_origin(&mut t);
    finish_import(&mut t, &origin, &doc_b);

    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_b.id.clone()),
        "the user waited on the initiating reader view: B should open"
    );
    t.app.update(&mut t.vcx, |app, _| {
        assert_eq!(app.view, View::Reader);
        assert!(
            app.toast.is_none(),
            "an auto-opened import does not need a ready-to-open toast"
        );
    });
}

/// CR-D-48: documented policy for the common case — the user waits on the
/// initiating library view with no modal open, so the existing auto-open
/// behavior is retained.
#[gpui_kit::test]
fn cr_d_48_import_completing_on_the_initiating_library_view_still_opens_the_document(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-waits-library");
    let mut t = open_app(cx, &scratch);
    let doc_b = import_document(&mut t, &scratch, "b.pdf", "waits-library-b");
    t.app.update(&mut t.vcx, |app, _| {
        assert_eq!(app.view, View::Library);
    });

    let origin = import_origin(&mut t);
    finish_import(&mut t, &origin, &doc_b);

    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_b.id.clone()),
        "the user waited on the initiating library view: B should open"
    );
    t.app.update(&mut t.vcx, |app, _| {
        assert_eq!(app.view, View::Reader);
    });
}

/// CR-D-48 entry point: a file dropped onto the window starts through
/// `import_paths`, which snapshots the origin, and its background completion
/// goes through the same gate as every other entry point.
#[gpui_kit::test]
fn cr_d_48_drag_drop_import_completion_uses_the_gate(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-drop");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "drop-a");
    open_document(&mut t, &doc_a);
    let path_b = write_pdf(&scratch, "drop-b.pdf", "drop-b");

    // Dropping B onto the reader while reading A starts the import there.
    t.vcx.update(|window, cx| {
        let paths = ExternalPaths([path_b.clone()].into_iter().collect());
        t.app
            .update(cx, |app, cx| app.handle_file_drop(&paths, window, cx));
    });

    // While the import runs, the user opens Settings and edits fields.
    open_settings_and_edit_drafts(&mut t, "drop-draft-bucket", "http://drop.invalid/v1");

    // The queued background import finishes now.
    t.vcx.run_until_parked();

    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_a.id.clone()),
        "CR-D-48: a drag-drop import completing in the background stole the reader"
    );
    assert_settings_kept_unsaved_drafts(&mut t, "drop-draft-bucket", "http://drop.invalid/v1");
    assert_import_ready_toast(&mut t, "drop-b.pdf");
}

/// CR-D-48 entry point: the ⌘O picker's continuation starts through
/// `import_paths` and its completion goes through the same gate. The native
/// dialog itself is stubbed by handing the picked paths to the continuation.
#[gpui_kit::test]
fn cr_d_48_cmd_o_picker_import_completion_uses_the_gate(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-cmd-o");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "cmd-o-a");
    open_document(&mut t, &doc_a);
    let path_b = write_pdf(&scratch, "picker-b.pdf", "picker-b");

    // The ⌘O picker returned B while the user was reading A.
    t.vcx.update(|window, cx| {
        t.app.update(cx, |app, cx| {
            app.import_picked_paths(Some(vec![path_b.clone()]), window, cx);
        });
    });

    // While the import runs, the user opens Settings and edits fields.
    open_settings_and_edit_drafts(&mut t, "picker-draft-bucket", "http://picker.invalid/v1");

    // The queued background import finishes now.
    t.vcx.run_until_parked();

    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_a.id.clone()),
        "CR-D-48: a ⌘O import completing in the background stole the reader"
    );
    assert_settings_kept_unsaved_drafts(&mut t, "picker-draft-bucket", "http://picker.invalid/v1");
    assert_import_ready_toast(&mut t, "picker-b.pdf");
}

/// CR-D-48 entry point: a file opened through the OS ("Open With") arrives as
/// a `file://` URL and goes through the same import path and gate. With
/// Settings open when it completes, the modal and reader stay untouched.
#[gpui_kit::test]
fn cr_d_48_os_open_with_import_completion_uses_the_gate(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-open-with-gated");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "open-with-a");
    open_document(&mut t, &doc_a);
    let path_b = write_pdf(&scratch, "openwith-b.pdf", "openwith-b");

    // The user moved to Settings before the OS-delivered import completed.
    open_settings_and_edit_drafts(&mut t, "open-draft-bucket", "http://open.invalid/v1");
    t.open_tx
        .send(format!("file://{}", path_b.display()))
        .unwrap();
    t.vcx.run_until_parked();

    assert_eq!(
        reader_document_id(&mut t),
        Some(doc_a.id.clone()),
        "CR-D-48: an OS Open With import completing in the background stole the reader"
    );
    assert_settings_kept_unsaved_drafts(&mut t, "open-draft-bucket", "http://open.invalid/v1");
    assert_import_ready_toast(&mut t, "openwith-b.pdf");
}

/// CR-D-48 entry point: the OS "Open With" path also auto-opens in the common
/// case where the user is still on the initiating reader view with no modal.
#[gpui_kit::test]
fn cr_d_48_os_open_with_import_still_opens_when_the_user_waits(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let scratch = Scratch::new("cr-d-48-open-with-waits");
    let mut t = open_app(cx, &scratch);
    let doc_a = import_document(&mut t, &scratch, "a.pdf", "open-waits-a");
    open_document(&mut t, &doc_a);
    let path_b = write_pdf(&scratch, "openwith-b.pdf", "openwaits-b");

    t.open_tx
        .send(format!("file://{}", path_b.display()))
        .unwrap();
    t.vcx.run_until_parked();

    let reader = t.app.update(&mut t.vcx, |app, _| {
        app.reader
            .as_ref()
            .map(|reader| (app.view, reader.document.file_name.clone()))
    });
    assert_eq!(
        reader,
        Some((View::Reader, "openwith-b.pdf".to_string())),
        "the user waited on the initiating reader view: the OS-opened file should open"
    );
}
