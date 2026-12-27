//! Library screen and document import flow.

use super::{GenesisApp, Status, StatusKind, ToastAction, View};
use crate::library_view::LibraryLayout;
use genesis_core::config::BucketConfig;
use genesis_core::db::Document;
use genesis_core::library::LibraryEvent;
use gpui_kit::{Context, ExternalPaths, Window};
use std::path::PathBuf;

use rust_i18n::t;

/// Where the user was when an import was started. Its completion only takes
/// over the view while the user is still exactly here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportOrigin {
    view: View,
    document_id: Option<String>,
}

impl GenesisApp {
    /// Snapshot the view and active document an import starts from.
    pub(crate) fn import_origin(&self) -> ImportOrigin {
        ImportOrigin {
            view: self.view,
            document_id: self
                .reader
                .as_ref()
                .map(|reader| reader.document.id.clone()),
        }
    }

    /// Whether an import started at `origin` may open its document itself
    /// when it finishes. That is only safe while the user is still on the
    /// same view and document with no modal (such as Settings) open; if they
    /// moved on, completion must leave the view and any dialog alone and
    /// offer the document instead.
    pub(crate) fn may_open_on_import_completion(&self, origin: &ImportOrigin) -> bool {
        self.settings.is_none() && self.import_origin() == *origin
    }

    /// Complete an import that started at `origin`: open the new document in
    /// the reader when the user is still where they started it, otherwise
    /// keep the current view (and any open dialog, e.g. Settings with unsaved
    /// edits) untouched and show a toast that opens the document in one click.
    pub(crate) fn finish_import(
        &mut self,
        origin: &ImportOrigin,
        document: Document,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_library();
        if self.may_open_on_import_completion(origin) {
            self.open_document(document, window, cx);
            return;
        }
        // CR-D-48: a slow import finishing in the background must not steal
        // the reader or dismiss a modal (dropping unsaved Settings edits).
        self.show_toast(
            t!("toast.import_ready", title = document.title.clone()).into_owned(),
            StatusKind::Success,
            Some(ToastAction::OpenDocument(document)),
            cx,
        );
    }
}

impl GenesisApp {
    pub(crate) fn reload_library(&mut self) {
        self.library_view.reload();
    }

    /// Persist the library layout choice.
    pub(crate) fn save_library_layout(&self, layout: LibraryLayout) {
        if let Err(error) = layout.save(&self.prefs) {
            tracing::warn!(%error, "could not save the library layout");
        }
    }

    pub(crate) fn change_library_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.library_view.change_page(delta) {
            cx.notify();
        }
    }

    /// Apply a category filter to the library (or clear it with `None`).
    pub(crate) fn filter_library_category(
        &mut self,
        category: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.library_view.set_category_filter(category);
        cx.notify();
    }

    /// Remove a document's database row, local PDF and cached cover.
    pub(crate) fn remove_document_now(&mut self, document: &Document, cx: &mut Context<Self>) {
        match self.library.remove(&document.id) {
            Ok(summary) => {
                self.reload_library();
                if summary.warnings.is_empty() {
                    self.set_status(
                        t!("status.removed", title = summary.title),
                        StatusKind::Success,
                        cx,
                    );
                } else {
                    self.set_status(
                        t!(
                            "status.removed_warnings",
                            title = summary.title,
                            warnings = summary.warnings.join("; ")
                        ),
                        StatusKind::Error,
                        cx,
                    );
                }
            }
            Err(error) => self.set_status(
                t!(
                    "status.remove_failed",
                    title = document.title,
                    error = error.to_string()
                ),
                StatusKind::Error,
                cx,
            ),
        }
    }

    /// Show a document's PDF in the platform file manager.
    pub(crate) fn show_document_on_disk(&mut self, document_id: &str, cx: &mut Context<Self>) {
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
            self.set_status(
                t!(
                    "status.show_failed",
                    path = path.display().to_string(),
                    error = error.to_string()
                ),
                StatusKind::Error,
                cx,
            );
        }
    }

    /// Rename a document locally and, when it is synced, in the bucket as well.
    /// The library commits the local rename and the bucket move together, so a
    /// failed request is retried by the next sync instead of being lost.
    pub(crate) fn rename_document_now(
        &mut self,
        document: &Document,
        input: &str,
        cx: &mut Context<Self>,
    ) {
        match self.library.rename(&document.id, input) {
            Ok(renamed) => {
                self.reload_library();
                self.set_status(
                    t!("status.renamed", title = renamed.title),
                    StatusKind::Success,
                    cx,
                );
            }
            Err(error) => self.set_status(
                t!(
                    "status.rename_failed",
                    title = document.title,
                    error = error.to_string()
                ),
                StatusKind::Error,
                cx,
            ),
        }
    }

    /// Replace a document's categories with the picker's choice.
    pub(crate) fn categorize_document_now(
        &mut self,
        document: &Document,
        categories: &[String],
        cx: &mut Context<Self>,
    ) {
        match self.library.set_categories(&document.id, categories) {
            Ok(saved) => {
                self.reload_library();
                if saved.is_empty() {
                    self.set_status(t!("status.categories_cleared"), StatusKind::Success, cx);
                } else {
                    self.set_status(
                        t!("status.categorized", categories = saved.join(", ")),
                        StatusKind::Success,
                        cx,
                    );
                }
            }
            Err(error) => self.set_status(
                t!("status.categorize_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            ),
        }
    }

    /// Rename a category in every document, keeping a filter on it in sync.
    pub(crate) fn rename_category_now(&mut self, old: &str, input: &str, cx: &mut Context<Self>) {
        match self.library.rename_category(old, input) {
            Ok(renamed) => {
                if self
                    .library_view
                    .category()
                    .is_some_and(|category| category.eq_ignore_ascii_case(old))
                {
                    self.library_view.set_category_filter(Some(renamed.clone()));
                }
                self.reload_library();
                self.set_status(
                    t!("status.category_renamed", category = renamed),
                    StatusKind::Success,
                    cx,
                );
            }
            Err(error) => self.set_status(
                t!("status.category_rename_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            ),
        }
    }

    pub(super) fn handle_library_event(&mut self, event: LibraryEvent, cx: &mut Context<Self>) {
        match event {
            LibraryEvent::Status(message) => {
                self.set_status(self.message_text(&message), StatusKind::Info, cx);
            }
            LibraryEvent::Problem(message) => {
                self.set_status(self.message_text(&message), StatusKind::Error, cx);
            }
            LibraryEvent::Tested(message) => {
                self.set_status(self.message_text(&message), StatusKind::Success, cx);
            }
            LibraryEvent::Progress { done, total, label } => {
                self.status_sequence += 1;
                self.status = Some(Status {
                    text: t!(
                        "status.progress",
                        label = self.message_text(&label),
                        done = done,
                        total = total
                    )
                    .into(),
                    kind: StatusKind::Info,
                });
                cx.notify();
            }
            LibraryEvent::Changed => {
                self.reload_library();
                cx.notify();
            }
            LibraryEvent::Finished(summary) => {
                self.sync_running = false;
                self.reload_library();
                let transfer = summary.transfer_summary();
                let message = if transfer.is_empty() {
                    t!(
                        "status.sync_finished",
                        downloaded = summary.downloaded,
                        uploaded = summary.uploaded,
                        skipped = summary.skipped,
                        failed = summary.failed
                    )
                    .into_owned()
                } else {
                    t!(
                        "status.sync_finished_transfer",
                        downloaded = summary.downloaded,
                        uploaded = summary.uploaded,
                        skipped = summary.skipped,
                        failed = summary.failed,
                        transfer = transfer
                    )
                    .into_owned()
                };
                self.set_status(
                    message,
                    if summary.failed > 0 {
                        StatusKind::Error
                    } else {
                        StatusKind::Success
                    },
                    cx,
                );
            }
            LibraryEvent::Failed(message) => {
                self.sync_running = false;
                self.set_status(self.message_text(&message), StatusKind::Error, cx);
            }
        }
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
            let paths: Option<Vec<PathBuf>> = picked.map(|files| {
                files
                    .into_iter()
                    .map(|file| file.path().to_path_buf())
                    .collect()
            });
            let _ = this.update_in(cx, |app, window, cx| {
                app.import_picked_paths(paths, window, cx);
            });
        })
        .detach();
    }

    /// Continue a finished ⌘O picker: import the chosen PDFs, or do nothing
    /// when the picker was cancelled. Split out of [`Self::pick_pdf`] so the
    /// post-pick import path can be exercised without a native dialog.
    pub(crate) fn import_picked_paths(
        &mut self,
        picked: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(paths) = picked {
            self.import_paths(paths, window, cx);
        }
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
            self.set_status(t!("status.drop_pdf_hint"), StatusKind::Info, cx);
            return;
        }
        // Where the user is now: completion may only open the new document
        // if they are still here (and no modal is open) when it finishes.
        let origin = self.import_origin();
        for path in pdfs {
            let library = self.library.clone();
            let origin = origin.clone();
            let display_name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { library.import_file(&path) })
                    .await;
                let _ = this.update_in(cx, |app, window, cx| match result {
                    Ok(document) => app.finish_import(&origin, document, window, cx),
                    Err(error) => {
                        app.set_status(
                            t!(
                                "status.import_failed",
                                name = display_name,
                                error = format!("{error:#}")
                            ),
                            StatusKind::Error,
                            cx,
                        );
                    }
                });
            })
            .detach();
        }
    }
}

/// The file to reveal: the object inside the mounted bucket when it is there,
/// otherwise the library's local copy.
fn reveal_path(document: &Document, config: &BucketConfig) -> std::path::PathBuf {
    if config.is_mounted()
        && let Some(key) = document.remote_key.as_deref()
    {
        let mounted = std::path::Path::new(config.mount_path.trim()).join(key);
        if mounted.is_file() {
            return mounted;
        }
    }
    std::path::PathBuf::from(&document.local_path)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AppServices, BuildInfo, SettingsTab};
    use genesis_core::db::Db;
    use genesis_core::library::{Library, LibraryPaths};
    use genesis_core::preferences::Preferences;
    use gpui_kit::{Entity, TestAppContext, VisualTestContext};

    fn document(remote_key: Option<&str>) -> Document {
        Document {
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
        }
    }

    #[test]
    fn reveal_prefers_the_mounted_object() {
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
        // Not in the mount: fall back to the library copy.
        assert_eq!(
            reveal_path(&document(Some("missing.pdf")), &mounted),
            std::path::PathBuf::from("/library/doc.pdf")
        );
        // S3 mode has no local bucket file.
        assert_eq!(
            reveal_path(&document(Some("pdfs/book.pdf")), &BucketConfig::default()),
            std::path::PathBuf::from("/library/doc.pdf")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A scratch directory tree for one import test, removed on drop.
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

    /// A minimal one-page PDF; `label` makes each file's bytes unique.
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

    /// Build the real `GenesisApp` in a headless test window over an in-memory
    /// database.
    fn open_app(
        cx: &mut TestAppContext,
        scratch: &Scratch,
    ) -> (Entity<GenesisApp>, VisualTestContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            crate::i18n::init_for_tests();
            crate::theme::init(cx);
        });

        let db = Db::open_in_memory().unwrap();
        let prefs = Preferences::new(db.clone());
        let config = BucketConfig::load(&prefs).unwrap_or_default();
        let (library, library_events) = Library::open(
            db,
            LibraryPaths::new(scratch.root.join("library"), scratch.root.join("covers")),
            config,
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

    /// Write a fresh PDF and import it into the library, as a finished
    /// background import would have.
    fn import_pdf(
        app: &Entity<GenesisApp>,
        vcx: &mut VisualTestContext,
        scratch: &Scratch,
        label: &str,
    ) -> Document {
        let path = scratch.root.join(format!("{label}.pdf"));
        std::fs::write(&path, tiny_pdf(label)).unwrap();
        app.update(vcx, |app, _| app.library.import_file(&path).unwrap())
    }

    fn open_in_reader(app: &Entity<GenesisApp>, vcx: &mut VisualTestContext, document: Document) {
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| app.open_document(document, window, cx));
        });
        vcx.run_until_parked();
    }

    /// CR-D-48: an import that finishes while Settings is open with unsaved
    /// edits must neither close the modal (dropping the edits) nor replace
    /// the document in the reader. It offers the new document in a toast
    /// whose action opens it.
    #[gpui_kit::test]
    fn a_finished_import_leaves_settings_and_the_reader_alone(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let scratch = Scratch::new("import-settings");
        let (app, mut vcx) = open_app(cx, &scratch);

        // Document A is open in the reader.
        let doc_a = import_pdf(&app, &mut vcx, &scratch, "a");
        open_in_reader(&app, &mut vcx, doc_a.clone());

        // Importing B starts from the reader...
        let origin = app.update(&mut vcx, |app, _| app.import_origin());

        // ...but the user opens Settings and edits bucket and LLM fields
        // while it runs.
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.open_settings_tab(SettingsTab::Sync, window, cx);
                let settings = app.settings.as_ref().expect("Settings is open");
                settings.bucket.update(cx, |input, cx| {
                    input.set_value("edited-bucket".to_string(), window, cx);
                });
                settings.llm_model.update(cx, |input, cx| {
                    input.set_value("edited-model".to_string(), window, cx);
                });
            });
        });

        // B finishes importing in the background.
        let doc_b = import_pdf(&app, &mut vcx, &scratch, "b");
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.finish_import(&origin, doc_b.clone(), window, cx);
            });
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert!(app.settings.is_some(), "import completion closed Settings");
            assert_eq!(
                app.reader
                    .as_ref()
                    .expect("reader is still open")
                    .document
                    .id,
                doc_a.id,
                "import completion replaced the document in the reader"
            );
            let action = app
                .toast
                .as_ref()
                .and_then(|toast| toast.action.as_ref())
                .expect("a toast offers the imported document");
            let ToastAction::OpenDocument(offered) = action else {
                panic!("the toast action should open the imported document");
            };
            assert_eq!(offered.id, doc_b.id);
        });
        vcx.update(|_window, cx| {
            app.update(cx, |app, cx| {
                let settings = app.settings.as_ref().expect("Settings is open");
                assert_eq!(
                    settings.bucket.read(cx).value().to_string(),
                    "edited-bucket",
                    "the unsaved bucket edit was lost"
                );
                assert_eq!(
                    settings.llm_model.read(cx).value().to_string(),
                    "edited-model",
                    "the unsaved LLM edit was lost"
                );
            });
        });

        // One action on the toast opens document B.
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let action = app
                    .toast
                    .as_ref()
                    .and_then(|toast| toast.action.clone())
                    .expect("toast action");
                app.handle_toast_action(action, window, cx);
            });
        });
        vcx.run_until_parked();
        app.update(&mut vcx, |app, _| {
            assert_eq!(
                app.reader.as_ref().expect("reader opened B").document.id,
                doc_b.id
            );
            assert!(app.toast.is_none(), "acting on the toast dismisses it");
        });
    }

    /// CR-D-48: the normal case still auto-opens the imported document when
    /// the user waits on the view the import started from.
    #[gpui_kit::test]
    fn a_finished_import_still_opens_when_the_user_waited(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let scratch = Scratch::new("import-wait");
        let (app, mut vcx) = open_app(cx, &scratch);

        let doc_a = import_pdf(&app, &mut vcx, &scratch, "a");
        open_in_reader(&app, &mut vcx, doc_a);

        // The import starts and finishes while the user keeps reading A.
        let origin = app.update(&mut vcx, |app, _| app.import_origin());
        let doc_b = import_pdf(&app, &mut vcx, &scratch, "b");
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.finish_import(&origin, doc_b.clone(), window, cx);
            });
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(
                app.reader.as_ref().expect("reader").document.id,
                doc_b.id,
                "waiting on the initiating view should keep the auto-open"
            );
            assert_eq!(app.view, View::Reader);
            assert!(app.toast.is_none());
        });
    }

    /// CR-D-48: moving to another document while the import runs leaves the
    /// reader where the user went and offers the finished import in a toast.
    #[gpui_kit::test]
    fn a_finished_import_does_not_steal_another_document(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let scratch = Scratch::new("import-other-doc");
        let (app, mut vcx) = open_app(cx, &scratch);

        let doc_a = import_pdf(&app, &mut vcx, &scratch, "a");
        open_in_reader(&app, &mut vcx, doc_a);

        // The import of B starts while reading A...
        let origin = app.update(&mut vcx, |app, _| app.import_origin());

        // ...and the user opens document C in the meantime.
        let doc_c = import_pdf(&app, &mut vcx, &scratch, "c");
        open_in_reader(&app, &mut vcx, doc_c.clone());

        let doc_b = import_pdf(&app, &mut vcx, &scratch, "b");
        vcx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.finish_import(&origin, doc_b.clone(), window, cx);
            });
        });
        vcx.run_until_parked();

        app.update(&mut vcx, |app, _| {
            assert_eq!(
                app.reader.as_ref().expect("reader").document.id,
                doc_c.id,
                "the reader moved off the document the user was reading"
            );
            let action = app
                .toast
                .as_ref()
                .and_then(|toast| toast.action.as_ref())
                .expect("a toast offers the imported document");
            let ToastAction::OpenDocument(offered) = action else {
                panic!("the toast action should open the imported document");
            };
            assert_eq!(offered.id, doc_b.id);
        });
    }
}

#[cfg(test)]
mod dialog_tests;

/// Import-completion gating across the store state and every global entry
/// point (⌘O picker, drag-and-drop, OS "Open With"). Regression suite for
/// CR-D-48: a slow import finishing in the background must not steal the
/// current view or dismiss an open modal.
#[cfg(test)]
mod import_completion_tests;
