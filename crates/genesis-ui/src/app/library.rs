//! Library screen and document import flow.

use super::*;

impl GenesisApp {
    pub(crate) fn reload_library(&mut self) {
        self.library_view.reload();
    }

    pub(crate) fn change_library_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.library_view.change_page(delta) {
            cx.notify();
        }
    }

    /// Remove a document's database row, local PDF and cached cover.
    pub(crate) fn remove_document_now(&mut self, document: &Document, cx: &mut Context<Self>) {
        match self.library.remove(&document.id) {
            Ok(summary) => {
                self.reload_library();
                if summary.warnings.is_empty() {
                    self.set_status(
                        format!("Removed “{}” from the library.", summary.title),
                        StatusKind::Success,
                        cx,
                    );
                } else {
                    self.set_status(
                        format!(
                            "Removed “{}” from the library, but {}.",
                            summary.title,
                            summary.warnings.join("; ")
                        ),
                        StatusKind::Error,
                        cx,
                    );
                }
            }
            Err(error) => self.set_status(
                format!("Could not remove “{}”: {error}", document.title),
                StatusKind::Error,
                cx,
            ),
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
                    format!("Renamed to “{}”.", renamed.title),
                    StatusKind::Success,
                    cx,
                );
            }
            Err(error) => self.set_status(
                format!("Could not rename “{}”: {error}", document.title),
                StatusKind::Error,
                cx,
            ),
        }
    }

    pub(super) fn handle_library_event(&mut self, event: LibraryEvent, cx: &mut Context<Self>) {
        match event {
            LibraryEvent::Status(message) => {
                self.set_status(message, StatusKind::Info, cx);
            }
            LibraryEvent::Problem(message) => {
                self.set_status(message, StatusKind::Error, cx);
            }
            LibraryEvent::Progress { done, total, label } => {
                self.status_sequence += 1;
                self.status = Some(Status {
                    text: format!("{label} · {done}/{total}").into(),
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
                    cx,
                );
            }
            LibraryEvent::Failed(message) => {
                self.sync_running = false;
                self.set_status(message, StatusKind::Error, cx);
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
            let Some(files) = picked else {
                return;
            };
            let paths: Vec<PathBuf> = files
                .into_iter()
                .map(|file| file.path().to_path_buf())
                .collect();
            let _ = this.update_in(cx, |app, window, cx| app.import_paths(paths, window, cx));
        })
        .detach();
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
            self.set_status("Drop a PDF file to add it.", StatusKind::Info, cx);
            return;
        }
        for path in pdfs {
            let library = self.library.clone();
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
                    Ok(document) => {
                        app.reload_library();
                        app.open_document(document, window, cx);
                    }
                    Err(error) => {
                        app.set_status(
                            format!("Could not import {display_name}: {error:#}"),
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
