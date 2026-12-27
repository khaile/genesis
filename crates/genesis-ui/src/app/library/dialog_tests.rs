//! Regression tests for the Categorize dialog's keyboard flow (CR-D-56).
//!
//! Enter in the auto-focused input adds the typed text as a chip and leaves
//! the dialog open; only the explicit Save control persists the chips and
//! closes the dialog. Escape still cancels without saving.

use std::path::PathBuf;

use genesis_core::{
    config::BucketConfig,
    db::Db,
    library::{Library, LibraryPaths},
    preferences::Preferences,
};
use gpui_kit::{
    AppContext as _, Entity, TestAppContext, VisualTestContext,
    component::{Root, WindowExt as _},
    px, size,
    test::TestWindowExt as _,
};

use crate::app::{AppServices, BuildInfo, GenesisApp};

/// A scratch directory tree for one test, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("genesis-categorize-{}-{name}", std::process::id()));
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

/// Build the real `GenesisApp` inside a Base `Root` (so dialog layers render)
/// over an in-memory database holding one imported document.
fn open_app(
    cx: &mut TestAppContext,
    scratch: &Scratch,
) -> (Entity<GenesisApp>, Library, VisualTestContext, String) {
    // Importing the document queues a cover thumbnail; the thumbnail worker
    // runs on its own thread, so let its wake-up reach the test executor.
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        // Dialog entrance and exit motion would otherwise need test-clock time
        // to settle before each frame.
        cx.set_reduce_motion(true);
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
    let pdf = scratch.root.join("physics.pdf");
    std::fs::write(&pdf, tiny_pdf("physics")).unwrap();
    let document = library.import_file(&pdf).unwrap();
    let (_open_tx, open_rx) = tokio::sync::mpsc::unbounded_channel();

    let mut app_slot = None;
    let (_, vcx) = cx.add_window_view(|window, cx| {
        let app = cx.new(|cx| {
            GenesisApp::new(
                AppServices {
                    library: library.clone(),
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
        app_slot = Some(app.clone());
        Root::new(app, window, cx)
    });
    let app = app_slot.unwrap();
    let mut vcx = vcx.clone();
    vcx.simulate_resize(size(px(1000.), px(800.)));
    vcx.update(|window, cx| window.render_frame(cx));
    (app, library, vcx, document.id)
}

/// Open the Categorize dialog for `document_id` the way the library's
/// Categorize menu item does, then paint it.
fn open_categorize_dialog(
    app: &Entity<GenesisApp>,
    document_id: &str,
    vcx: &mut VisualTestContext,
) {
    let document_id = document_id.to_string();
    vcx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.confirm_categorize_document(document_id, window, cx);
        });
    });
    vcx.run_until_parked();
    // One frame mounts the dialog layer; the second paints the settled
    // (reduced-motion) surface.
    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    });
}

fn dialog_is_open(vcx: &mut VisualTestContext) -> bool {
    vcx.update(|window, cx| window.has_active_dialog(cx))
}

fn focused_input_value(vcx: &mut VisualTestContext) -> Option<String> {
    vcx.update(|window, cx| {
        window
            .focused_input(cx)
            .map(|input| input.value(cx).to_string())
    })
}

fn saved_categories(library: &Library, document_id: &str) -> Vec<String> {
    let mut categories = library
        .entries()
        .unwrap()
        .into_iter()
        .find(|entry| entry.document.id == document_id)
        .expect("the imported document stays in the library")
        .categories;
    categories.sort();
    categories
}

fn type_and_enter(vcx: &mut VisualTestContext, text: &str) {
    vcx.update(|window, cx| {
        window.input(text, cx);
        window.press("enter", cx);
    });
}

/// CR-D-56: Enter completes a chip without triggering the dialog's Confirm
/// shortcut. The dialog stays open for further chips, and only the Save
/// control saves them all and closes it.
#[gpui_kit::test]
fn enter_adds_chips_without_confirming_the_categorize_dialog(cx: &mut TestAppContext) {
    let scratch = Scratch::new("enter-adds-chips");
    let (app, library, mut vcx, document_id) = open_app(cx, &scratch);
    open_categorize_dialog(&app, &document_id, &mut vcx);

    assert!(dialog_is_open(&mut vcx), "the categorize dialog opens");
    assert_eq!(
        focused_input_value(&mut vcx).as_deref(),
        Some(""),
        "the input is auto-focused and empty"
    );

    // Enter on an empty or whitespace-only field adds no chip and keeps the
    // dialog open.
    vcx.update(|window, cx| window.press("enter", cx));
    assert!(
        dialog_is_open(&mut vcx),
        "Enter on an empty input keeps the dialog open"
    );
    vcx.update(|window, cx| {
        window.input("   ", cx);
        window.press("enter", cx);
    });
    assert!(
        dialog_is_open(&mut vcx),
        "Enter on a whitespace input keeps the dialog open"
    );
    assert_eq!(
        saved_categories(&library, &document_id),
        Vec::<String>::new()
    );

    // "Physics" + Enter commits a chip, clears the field, and leaves the
    // dialog open for the next entry.
    type_and_enter(&mut vcx, "Physics");
    assert_eq!(
        focused_input_value(&mut vcx).as_deref(),
        Some(""),
        "Enter clears the field after adding the chip"
    );
    assert!(
        dialog_is_open(&mut vcx),
        "Enter adds the chip without confirming the dialog"
    );

    // The next name behaves the same way: a second chip, still no confirm.
    type_and_enter(&mut vcx, "Research");
    assert_eq!(focused_input_value(&mut vcx).as_deref(), Some(""));
    assert!(
        dialog_is_open(&mut vcx),
        "the second Enter keeps the dialog open too"
    );
    assert_eq!(
        saved_categories(&library, &document_id),
        Vec::<String>::new(),
        "nothing is persisted until the dialog is confirmed"
    );

    // Re-entering an already selected name still does not confirm and does
    // not add a duplicate chip.
    type_and_enter(&mut vcx, "Physics");
    assert!(
        dialog_is_open(&mut vcx),
        "a duplicate entry keeps the dialog open"
    );
    assert_eq!(focused_input_value(&mut vcx).as_deref(), Some(""));

    // Confirming through the Save control saves every chip and closes.
    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.within("dialog").click("categorize-save", cx);
    });
    vcx.run_until_parked();
    assert!(!dialog_is_open(&mut vcx), "Save closes the dialog");
    assert_eq!(
        saved_categories(&library, &document_id),
        vec!["Physics".to_string(), "Research".to_string()]
    );
}

/// Escape still cancels the dialog: a chip added with Enter is discarded and
/// the dialog closes without saving.
#[gpui_kit::test]
fn escape_still_cancels_the_categorize_dialog_without_saving(cx: &mut TestAppContext) {
    let scratch = Scratch::new("escape-cancels");
    let (app, library, mut vcx, document_id) = open_app(cx, &scratch);
    open_categorize_dialog(&app, &document_id, &mut vcx);

    type_and_enter(&mut vcx, "Physics");
    assert!(dialog_is_open(&mut vcx), "the chip was added");

    vcx.update(|window, cx| window.press("escape", cx));
    vcx.run_until_parked();
    vcx.update(|window, cx| window.render_frame(cx));
    assert!(!dialog_is_open(&mut vcx), "Escape closes the dialog");
    assert_eq!(
        saved_categories(&library, &document_id),
        Vec::<String>::new(),
        "cancelling does not save the chip"
    );
}
