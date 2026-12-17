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
                format!("Could not show {}: {error}", path.display()),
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
                let mut message = format!(
                    "Sync finished · {} downloaded · {} uploaded · \
                     {} up to date · {} failed",
                    summary.downloaded, summary.uploaded, summary.skipped, summary.failed
                );
                let transfer = summary.transfer_summary();
                if !transfer.is_empty() {
                    message.push_str(" · ");
                    message.push_str(&transfer);
                }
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
}
