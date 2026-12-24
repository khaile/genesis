//! The library: document lifecycle, local files, covers, and bucket sync.
//!
//! The app sees one interface. SQLite, the filesystem, the object store, and the
//! sync worker are implementation details behind it.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock, mpsc},
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use tokio::sync::mpsc as async_mpsc;

use crate::{
    config::BucketConfig,
    db::{
        AnnotationStyle, Bookmark, Db, Document, Highlight, HighlightChange, HighlightColor,
        LibraryEntry, ReadingState,
    },
    import::{import_pdf_file, normalize_document_name},
    message::Message,
};

mod object_store;
mod sync;
#[cfg(test)]
mod test_s3;

use object_store::Bucket;

/// Filesystem locations owned by the library.
#[derive(Clone, Debug)]
pub struct LibraryPaths {
    library_dir: PathBuf,
    covers_dir: PathBuf,
}

impl LibraryPaths {
    /// Build from the PDFs directory and the cover-thumbnail directory.
    #[must_use]
    pub fn new(library_dir: PathBuf, covers_dir: PathBuf) -> Self {
        Self {
            library_dir,
            covers_dir,
        }
    }
}

/// Progress and change notifications from the library worker.
#[derive(Clone, Debug)]
pub enum LibraryEvent {
    /// A human-readable progress message, keyed for the UI's locale.
    Status(Message),
    /// A non-fatal problem; the operation may still succeed or be retried.
    Problem(Message),
    /// A connection test succeeded, with a human-readable summary.
    Tested(Message),
    /// One file in a multi-file transfer finished or started.
    Progress {
        /// Files handled so far, including the current one.
        done: usize,
        /// Files in this transfer phase.
        total: usize,
        /// What is happening to the current file.
        label: Message,
    },
    /// The library contents changed; reload entries.
    Changed,
    /// A sync completed; carries its counts.
    Finished(SyncSummary),
    /// A sync could not run at all.
    Failed(Message),
}

/// Counts from one bucket sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncSummary {
    /// Objects downloaded from the bucket.
    pub downloaded: usize,
    /// Objects uploaded to the bucket.
    pub uploaded: usize,
    /// Objects already in sync.
    pub skipped: usize,
    /// Transfers that failed.
    pub failed: usize,
    /// Bytes moved by downloads and uploads.
    pub bytes: u64,
    /// Wall time the sync took.
    pub elapsed: Duration,
}

impl SyncSummary {
    /// Bytes moved and time spent, as `"312 MB in 45.2s (6.9 MB/s)"`. Empty
    /// when nothing was transferred.
    #[must_use]
    pub fn transfer_summary(&self) -> String {
        if self.bytes == 0 || self.elapsed.is_zero() {
            return String::new();
        }
        format!(
            "{} in {} ({}/s)",
            format_bytes(self.bytes),
            format_duration(self.elapsed),
            format_bytes((self.bytes as f64 / self.elapsed.as_secs_f64()) as u64),
        )
    }
}

/// Decimal byte units, matching how people read disk sizes.
const BYTES_PER_KB: f64 = 1000.0;
const SECONDS_PER_MINUTE: f64 = 60.0;
/// Below this many seconds, show one decimal place.
const PRECISE_UNDER_SECONDS: f64 = 10.0;

fn format_bytes(bytes: u64) -> String {
    let bytes = bytes as f64;
    if bytes >= BYTES_PER_KB * BYTES_PER_KB * BYTES_PER_KB {
        format!(
            "{:.1} GB",
            bytes / (BYTES_PER_KB * BYTES_PER_KB * BYTES_PER_KB)
        )
    } else if bytes >= BYTES_PER_KB * BYTES_PER_KB {
        format!("{:.1} MB", bytes / (BYTES_PER_KB * BYTES_PER_KB))
    } else if bytes >= BYTES_PER_KB {
        format!("{:.1} KB", bytes / BYTES_PER_KB)
    } else {
        format!("{bytes:.0} B")
    }
}

fn format_duration(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds >= SECONDS_PER_MINUTE {
        format!(
            "{:.0}m {:.0}s",
            (seconds / SECONDS_PER_MINUTE).floor(),
            seconds % SECONDS_PER_MINUTE
        )
    } else if seconds >= PRECISE_UNDER_SECONDS {
        format!("{seconds:.0}s")
    } else {
        format!("{seconds:.1}s")
    }
}

/// What happened when a document was removed.
#[derive(Clone, Debug)]
pub struct RemovalSummary {
    /// Title of the removed document.
    pub title: String,
    /// Local files that could not be deleted. The library row and bucket
    /// deletion markers are already committed.
    pub warnings: Vec<String>,
}

enum Command {
    Sync,
    Test,
    Rename { document_id: String },
    Delete { scope: String, keys: Vec<String> },
}

type EventSink = async_mpsc::UnboundedSender<LibraryEvent>;

/// State shared by the app handle and the sync worker.
pub(super) struct Core {
    db: Db,
    paths: LibraryPaths,
    bucket: RwLock<Bucket>,
}

impl Core {
    fn bucket(&self) -> Bucket {
        // Poison means a previous holder panicked; fail loudly rather than
        // trusting the possibly inconsistent configuration.
        self.bucket
            .read()
            .expect("bucket lock poisoned by a panicked operation")
            .clone()
    }

    fn set_bucket(&self, bucket: Bucket) {
        *self
            .bucket
            .write()
            .expect("bucket lock poisoned by a panicked operation") = bucket;
    }

    /// One-time assignment of documents and journal entries to the bucket they
    /// belong to, so one library can hold several buckets without mixing them.
    /// Entries that already carry a bucket are left alone.
    fn assign_bucket_scopes(&self, config: &BucketConfig) {
        if !config.has_target() {
            return;
        }
        let mount = config.is_mounted().then(|| {
            (
                config.mount_scope_id(),
                PathBuf::from(config.mount_path.trim()),
            )
        });
        let s3 = (!config.namespace.trim().is_empty() && !config.bucket.trim().is_empty())
            .then(|| config.s3_scope_id());
        let mount_live = mount.as_ref().is_some_and(|(_, root)| {
            std::fs::read_dir(root)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false)
        });
        let prefix = config.normalized_prefix();
        let prefix_slash = format!("{prefix}/");

        let scope_for = |key: Option<&str>| -> Option<String> {
            let Some(key) = key else {
                // A local-only document will be uploaded to the active target.
                return Some(config.scope_id());
            };
            if mount_live
                && let Some((mount_scope, root)) = mount.as_ref()
                && root.join(key).is_file()
            {
                return Some(mount_scope.clone());
            }
            if !mount_live && !prefix.is_empty() && key.starts_with(&prefix_slash) {
                return s3.clone();
            }
            s3.clone()
                .or_else(|| mount.as_ref().map(|(scope, _)| scope.clone()))
        };

        if let Ok(documents) = self.db.documents_without_bucket() {
            for document in documents {
                if let Some(scope) = scope_for(document.remote_key.as_deref()) {
                    let _ = self.db.set_document_bucket(&document.id, &scope);
                }
            }
        }
        for key in self.db.unscoped_sync_keys().unwrap_or_default() {
            if let Some(scope) = scope_for(Some(&key)) {
                let _ = self.db.assign_sync_scope(&key, &scope);
            }
        }
        for key in self.db.unscoped_deleted_keys().unwrap_or_default() {
            if let Some(scope) = scope_for(Some(&key)) {
                let _ = self.db.assign_deleted_scope(&key, &scope);
            }
        }
    }
}

/// Handle used by the app to read and change the library.
#[derive(Clone)]
pub struct Library {
    core: Arc<Core>,
    commands: mpsc::Sender<Command>,
}

/// Event stream produced by the library worker.
pub struct LibraryEvents {
    rx: async_mpsc::UnboundedReceiver<LibraryEvent>,
}

impl Library {
    /// Open the library and start its sync worker.
    pub fn open(
        db: Db,
        paths: LibraryPaths,
        config: BucketConfig,
    ) -> Result<(Self, LibraryEvents)> {
        let core = Arc::new(Core {
            db,
            paths,
            bucket: RwLock::new(Bucket::from_config(config.clone())),
        });
        core.assign_bucket_scopes(&config);
        let (commands, events) = start_worker(core.clone());
        Ok((Self { core, commands }, events))
    }

    /// Point the library at the bucket settings currently in Preferences.
    pub fn configure(&self, config: BucketConfig) {
        self.core.set_bucket(Bucket::from_config(config.clone()));
        self.core.assign_bucket_scopes(&config);
    }

    /// Documents of the active bucket (every document when none is configured).
    ///
    /// Entries whose PDF is gone from both the library and the mount are left
    /// out: there is nothing to open or show a cover for. The rows stay in the
    /// database so a later sync can restore the files.
    pub fn entries(&self) -> Result<Vec<LibraryEntry>> {
        let config = self.core.bucket().config().clone();
        let scope = config.has_target().then(|| config.scope_id());
        let mut entries = self.core.db.list_library(scope.as_deref())?;
        entries.retain(|entry| Path::new(&entry.document.local_path).exists());
        Ok(entries)
    }

    /// Import a PDF file into the library.
    pub fn import_file(&self, path: &Path) -> Result<Document> {
        let config = self.core.bucket().config().clone();
        let scope = config.has_target().then(|| config.scope_id());
        import_pdf_file(
            path,
            &self.core.paths.library_dir,
            &self.core.db,
            scope.as_deref(),
        )
    }

    /// Rename locally and queue the bucket move. The local row and the sync
    /// journal are committed together, so a failed request or a crash is
    /// retried by the next sync.
    pub fn rename(&self, document_id: &str, input: &str) -> Result<Document> {
        let name = normalize_document_name(input);
        if name.is_empty() {
            bail!("A document name cannot be empty.");
        }
        let current = self
            .core
            .db
            .get_document(document_id)?
            .ok_or_else(|| anyhow!("the document is no longer in the library"))?;
        let file_name = format!("{name}.pdf");
        if name == current.title && file_name == current.file_name {
            return Ok(current);
        }

        let desired_key = self.core.bucket().key_for(&file_name);
        self.core.db.rename_document_and_queue(
            document_id,
            &name,
            &file_name,
            Some(&desired_key),
        )?;
        let _ = self.commands.send(Command::Rename {
            document_id: document_id.to_string(),
        });

        self.core
            .db
            .get_document(document_id)?
            .ok_or_else(|| anyhow!("the document disappeared after renaming"))
    }

    /// Remove the row, local PDF, and cover. Bucket deletion markers are
    /// committed with the row removal, so a crash before the request or the
    /// next sync cannot resurrect the document.
    pub fn remove(&self, document_id: &str) -> Result<RemovalSummary> {
        let Some(removed) = self.core.db.remove_document_and_mark_deleted(document_id)? else {
            bail!("the document is no longer in the library");
        };
        let mut warnings = Vec::new();
        remove_if_exists(Path::new(&removed.document.local_path), &mut warnings);
        remove_if_exists(&self.cover_path(document_id), &mut warnings);
        if !removed.keys.is_empty() {
            let _ = self.commands.send(Command::Delete {
                scope: removed.document.bucket.unwrap_or_default(),
                keys: removed.keys,
            });
        }
        Ok(RemovalSummary {
            title: removed.document.title,
            warnings,
        })
    }

    /// Saved reading progress for a document.
    pub fn reading_state(&self, id: &str) -> Result<ReadingState> {
        self.core.db.reading_state(id)
    }

    /// Save a document's reading progress.
    pub fn save_reading_state(&self, id: &str, page: u32, zoom: f32) -> Result<()> {
        self.core.db.save_reading_state(id, page, zoom)
    }

    /// Stamp a document as opened now.
    pub fn touch_opened(&self, id: &str) -> Result<()> {
        self.core.db.touch_opened(id)
    }

    /// A document's bookmarks, ordered by page.
    pub fn bookmarks(&self, document_id: &str) -> Result<Vec<Bookmark>> {
        self.core.db.bookmarks(document_id)
    }

    /// Toggle a page bookmark; returns `true` when added.
    pub fn toggle_bookmark(&self, document_id: &str, page: u32) -> Result<bool> {
        self.core.db.toggle_bookmark(document_id, page)
    }

    /// Remove a page bookmark.
    pub fn remove_bookmark(&self, document_id: &str, page: u32) -> Result<()> {
        self.core.db.remove_bookmark(document_id, page)
    }

    /// A document's highlights, ordered by page and position.
    pub fn highlights(&self, document_id: &str) -> Result<Vec<Highlight>> {
        self.core.db.highlights(document_id)
    }

    /// Add, recolor, or remove an annotation over a glyph range; returns what
    /// happened so the caller can report it. `text_for` supplies the passage
    /// of each range written, including a piece trimmed off an old annotation.
    #[expect(
        clippy::too_many_arguments,
        reason = "a toggle names its target, the glyph range, the look, and how to read the text"
    )]
    pub fn toggle_highlight(
        &self,
        document_id: &str,
        page: u32,
        start: usize,
        end: usize,
        color: HighlightColor,
        style: AnnotationStyle,
        text_for: impl Fn(usize, usize) -> String,
    ) -> Result<HighlightChange> {
        self.core
            .db
            .toggle_highlight(document_id, page, start, end, color, style, text_for)
    }

    /// Replace every annotation of a document with `highlights`, as one step.
    /// Row ids are kept, so this restores exactly the annotations it undoes.
    pub fn replace_highlights(&self, document_id: &str, highlights: &[Highlight]) -> Result<()> {
        self.core.db.replace_highlights(document_id, highlights)
    }

    /// Replace every bookmark of a document with `bookmarks`, as one step.
    pub fn replace_bookmarks(&self, document_id: &str, bookmarks: &[Bookmark]) -> Result<()> {
        self.core.db.replace_bookmarks(document_id, bookmarks)
    }

    /// Every category in the library, sorted case-insensitively.
    pub fn categories(&self) -> Result<Vec<String>> {
        self.core.db.list_categories()
    }

    /// Every stored category color, including names no document uses any
    /// more, so re-created categories keep the color they had.
    pub fn category_colors(&self) -> Result<std::collections::HashMap<String, u32>> {
        self.core.db.category_colors()
    }

    /// Replace a document's categories, returning the stored (normalized)
    /// names. An empty list clears them.
    pub fn set_categories(&self, document_id: &str, categories: &[String]) -> Result<Vec<String>> {
        let normalized = normalize_categories(categories);
        self.core
            .db
            .replace_document_categories(document_id, &normalized)?;
        Ok(normalized)
    }

    /// Rename a category in every document, merging it into an existing one of
    /// the same new name. The category keeps its color. Returns the stored
    /// name.
    pub fn rename_category(&self, old: &str, input: &str) -> Result<String> {
        let new = input.trim();
        if new.is_empty() {
            bail!("A category name cannot be empty.");
        }
        let old = old.trim();
        if old.is_empty() {
            bail!("the category is no longer in the library");
        }
        if !self
            .core
            .db
            .list_categories()?
            .iter()
            .any(|name| name.eq_ignore_ascii_case(old))
        {
            bail!("the category is no longer in the library");
        }
        self.core.db.rename_category(old, new)?;
        Ok(new.to_string())
    }

    /// Remove a category from every document that has it.
    pub fn delete_category(&self, category: &str) -> Result<()> {
        self.core.db.delete_category(category)
    }

    /// Where a document's cached cover thumbnail lives.
    #[must_use]
    pub fn cover_path(&self, document_id: &str) -> PathBuf {
        self.core
            .paths
            .covers_dir
            .join(format!("{document_id}.png"))
    }

    /// Start a bucket sync on the worker.
    pub fn sync(&self) {
        let _ = self.commands.send(Command::Sync);
    }

    /// Test the configured bucket connection on the worker.
    pub fn test_connection(&self) {
        let _ = self.commands.send(Command::Test);
    }

    #[cfg(test)]
    fn open_with_s3_bucket(
        db: Db,
        paths: LibraryPaths,
        store: test_s3::TestS3,
        config: BucketConfig,
    ) -> Self {
        let core = Arc::new(Core {
            db,
            paths,
            bucket: RwLock::new(Bucket::s3_at(config, store.endpoint())),
        });
        // No worker: tests drive `sync_now` directly and inspect the journal.
        let (commands, _events) = mpsc::channel();
        Self { core, commands }
    }

    #[cfg(test)]
    fn open_with_mounted_bucket(db: Db, paths: LibraryPaths, config: BucketConfig) -> Self {
        let core = Arc::new(Core {
            db,
            paths,
            bucket: RwLock::new(Bucket::from_config(config)),
        });
        let (commands, _events) = mpsc::channel();
        Self { core, commands }
    }

    #[cfg(test)]
    pub(crate) fn sync_now(&self) -> Result<SyncSummary> {
        let (events, _events_rx) = async_mpsc::unbounded_channel();
        test_runtime().block_on(sync::sync(&self.core, &events))
    }
}

/// One runtime for every test sync: the S3 client caches its connection pool,
/// so it must not outlive the runtime that created it between calls.
#[cfg(test)]
fn test_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    })
}

impl LibraryEvents {
    /// Wait for the next library event, or `None` when the stream ends.
    pub async fn next(&mut self) -> Option<LibraryEvent> {
        self.rx.recv().await
    }
}

fn start_worker(core: Arc<Core>) -> (mpsc::Sender<Command>, LibraryEvents) {
    let (command_tx, command_rx) = mpsc::channel();
    let (event_tx, event_rx) = async_mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("genesis-library".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to create the library runtime");
            while let Ok(command) = command_rx.recv() {
                runtime.block_on(handle_command(&core, command, &event_tx));
            }
        })
        .expect("failed to spawn the library worker");
    (command_tx, LibraryEvents { rx: event_rx })
}

async fn handle_command(core: &Core, command: Command, events: &EventSink) {
    match command {
        Command::Sync => match sync::sync(core, events).await {
            Ok(summary) => emit(events, LibraryEvent::Finished(summary)),
            Err(error) => {
                tracing::error!(%error, "bucket sync failed");
                emit(
                    events,
                    LibraryEvent::Failed(Message::detail(format!("{error:#}"))),
                );
            }
        },
        Command::Test => {
            if let Err(error) = sync::test_connection(core, events).await {
                emit(
                    events,
                    LibraryEvent::Problem(Message::local(
                        "sync.test_failed",
                        [("error", format!("{error:#}"))],
                    )),
                );
            }
        }
        Command::Rename { document_id } => {
            let bucket = core.bucket();
            let pending = match core.db.pending_rename(&document_id) {
                Ok(pending) => pending,
                Err(error) => {
                    emit(
                        events,
                        LibraryEvent::Problem(Message::local(
                            "sync.rename_pending_failed",
                            [("id", document_id.clone()), ("error", error.to_string())],
                        )),
                    );
                    return;
                }
            };
            let Some((old_key, new_key)) = pending else {
                return;
            };
            if let Err(error) =
                sync::rename_object(&bucket, &core.db, &document_id, &old_key, &new_key, events)
                    .await
            {
                emit(
                    events,
                    LibraryEvent::Problem(Message::local(
                        "sync.rename_bucket_failed",
                        [("key", old_key.clone()), ("error", format!("{error:#}"))],
                    )),
                );
            }
        }
        Command::Delete { scope, keys } => {
            let bucket = core.bucket();
            if bucket.config().scope_id() != scope {
                // The markers stay queued for the next sync of that bucket.
                return;
            }
            for key in keys {
                if let Err(error) = sync::delete_object(&bucket, &core.db, &key, events).await {
                    emit(
                        events,
                        LibraryEvent::Problem(Message::local(
                            "sync.delete_bucket_failed",
                            [("key", key.clone()), ("error", format!("{error:#}"))],
                        )),
                    );
                }
            }
        }
    }
}

fn emit(events: &EventSink, event: LibraryEvent) {
    let _ = events.send(event);
}

/// Trim, drop empty names, and keep one spelling per category (the first).
/// Names are compared with Unicode lowercase here so one document never
/// stores two names that differ only in case; the database's own identity is
/// SQLite's `NOCASE`, which folds ASCII letters only.
fn normalize_categories(categories: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for category in categories {
        let category = category.trim();
        if category.is_empty()
            || kept
                .iter()
                .any(|name| name.to_lowercase() == category.to_lowercase())
        {
            continue;
        }
        kept.push(category.to_string());
    }
    kept
}

fn remove_if_exists(path: &Path, warnings: &mut Vec<String>) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warnings.push(format!("could not delete {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::TempDir;

    fn sample_pdf(label: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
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

    struct Fixture {
        _dir: TempDir,
        library: Library,
        store: test_s3::TestS3,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        let store = test_s3::TestS3::start();
        let config = store.config();
        let library = Library::open_with_s3_bucket(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir, covers_dir),
            store.clone(),
            config,
        );
        Fixture {
            _dir: dir,
            library,
            store,
        }
    }

    fn seed(fixture: &Fixture, key: &str, bytes: Vec<u8>) {
        fixture.store.insert(key, bytes);
    }

    /// Import `bytes` as `a.pdf` and upload it with a sync, so the document's
    /// sync record carries the etag the bucket reported for the upload.
    fn upload_a_pdf(fixture: &Fixture, bytes: &[u8]) -> Document {
        let incoming = fixture._dir.path().join("incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        let input = incoming.join("a.pdf");
        std::fs::write(&input, bytes).unwrap();
        let imported = fixture.library.import_file(&input).unwrap();
        fixture.library.sync_now().unwrap();
        let uploaded = document_by_id(&fixture.library, &imported.id).unwrap();
        assert_eq!(uploaded.remote_key.as_deref(), Some("pdfs/a.pdf"));
        uploaded
    }

    fn entry_count(library: &Library) -> usize {
        library.entries().unwrap().len()
    }

    fn document_by_id(library: &Library, document_id: &str) -> Option<Document> {
        library
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.document.id == document_id)
            .map(|entry| entry.document)
    }

    #[test]
    fn downloads_a_bucket_pdf_and_is_idempotent() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));

        let first = fixture.library.sync_now().unwrap();
        assert_eq!(first.downloaded, 1);
        assert_eq!(entry_count(&fixture.library), 1);
        let document = fixture.library.entries().unwrap()[0].document.clone();
        assert_eq!(document.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert!(Path::new(&document.local_path).exists());

        let second = fixture.library.sync_now().unwrap();
        assert_eq!(second.downloaded, 0);
        assert_eq!(second.skipped, 1);
        assert_eq!(entry_count(&fixture.library), 1);
    }

    #[test]
    fn duplicate_remote_bytes_create_one_document() {
        let fixture = fixture();
        let bytes = sample_pdf("same");
        seed(&fixture, "pdfs/a.pdf", bytes.clone());
        seed(&fixture, "pdfs/b.pdf", bytes);

        fixture.library.sync_now().unwrap();
        assert_eq!(entry_count(&fixture.library), 1);
    }

    #[test]
    fn rename_keeps_the_pending_move_until_the_bucket_is_consistent() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        let renamed = fixture.library.rename(&document.id, "B").unwrap();
        assert_eq!(renamed.title, "B");
        assert_eq!(
            renamed.remote_key.as_deref(),
            Some("pdfs/a.pdf"),
            "the old key stays authoritative until the bucket move finishes"
        );
        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some(("pdfs/a.pdf".to_string(), "pdfs/B.pdf".to_string()))
        );

        fixture.library.sync_now().unwrap();
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
    }

    #[test]
    fn rename_collision_keeps_both_objects() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        seed(&fixture, "pdfs/B.pdf", sample_pdf("other"));
        fixture.library.sync_now().unwrap();
        let document = fixture
            .library
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.document.file_name == "a.pdf")
            .unwrap()
            .document;

        fixture.library.rename(&document.id, "B").unwrap();
        fixture.library.sync_now().unwrap();

        let after = document_by_id(&fixture.library, &document.id).unwrap();
        let expected = format!("pdfs/B-{}.pdf", &document.id[..8]);
        assert_eq!(after.remote_key.as_deref(), Some(expected.as_str()));
        assert!(fixture.store.keys().contains(&"pdfs/B.pdf".to_string()));
        assert!(fixture.store.keys().contains(&expected));
    }

    #[test]
    fn rename_collision_retries_keep_the_disambiguated_copy() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        seed(&fixture, "pdfs/B.pdf", sample_pdf("other"));
        fixture.library.sync_now().unwrap();
        let document = fixture
            .library
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.document.file_name == "a.pdf")
            .unwrap()
            .document;
        let expected = format!("pdfs/B-{}.pdf", &document.id[..8]);

        fixture.library.rename(&document.id, "B").unwrap();
        fixture.library.sync_now().unwrap();
        assert!(fixture.store.keys().contains(&expected));

        fixture.library.sync_now().unwrap();
        assert!(
            fixture.store.keys().contains(&expected),
            "a retry must not delete the copy when its key is also the source"
        );

        fixture.library.sync_now().unwrap();
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(
            after.remote_key.as_deref(),
            Some(expected.as_str()),
            "a retry must not rebind the document to the colliding object's key"
        );
        assert!(fixture.store.keys().contains(&"pdfs/B.pdf".to_string()));
    }

    #[test]
    fn remove_marks_bucket_keys_before_deleting_the_row() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();
        let local_path = PathBuf::from(&document.local_path);

        let removed = fixture.library.remove(&document.id).unwrap();
        assert_eq!(removed.title, document.title);
        assert!(!local_path.exists());
        assert!(document_by_id(&fixture.library, &document.id).is_none());
        assert_eq!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap(),
            vec!["pdfs/a.pdf".to_string()]
        );
        // The worker has not run, so the object is still in the fake bucket.
        assert!(fixture.store.keys().contains(&"pdfs/a.pdf".to_string()));

        fixture.library.sync_now().unwrap();
        assert!(fixture.store.keys().is_empty());
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap()
                .is_empty()
        );
        assert_eq!(entry_count(&fixture.library), 0);
    }

    #[test]
    fn removing_a_document_with_a_pending_rename_marks_both_keys() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        fixture.library.rename(&document.id, "B").unwrap();
        fixture.library.remove(&document.id).unwrap();

        assert_eq!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap(),
            vec!["pdfs/B.pdf".to_string(), "pdfs/a.pdf".to_string()]
        );

        fixture.library.sync_now().unwrap();
        assert!(fixture.store.keys().is_empty());
        assert_eq!(entry_count(&fixture.library), 0);
    }

    /// Removing one owner while another live document still holds the same
    /// `remote_key` must keep both the object and the survivor's binding.
    #[test]
    fn removing_a_document_keeps_an_object_a_live_document_still_shares() {
        let fixture = fixture();
        let scope = "s3:test/books";
        let original_bytes = sample_pdf("a");
        let removed = upload_a_pdf(&fixture, &original_bytes);

        // Build the legacy double binding the guard protects against: the
        // unique index that normally prevents it is dropped for this test.
        let mut survivor = removed.clone();
        survivor.id = "still-owner".to_string();
        survivor.title = "Survivor".to_string();
        survivor.remote_key = None;
        let survivor_path = fixture._dir.path().join("survivor.pdf");
        std::fs::write(&survivor_path, &original_bytes).unwrap();
        survivor.local_path = survivor_path.display().to_string();
        fixture.library.core.db.upsert_document(&survivor).unwrap();
        fixture
            .library
            .core
            .db
            .execute_batch_for_test(&format!(
                "DROP INDEX documents_bucket_remote_key;
                 UPDATE documents SET remote_key = 'pdfs/a.pdf', bucket = '{scope}'
                 WHERE id = 'still-owner';"
            ))
            .unwrap();

        fixture.library.remove(&removed.id).unwrap();
        fixture.library.sync_now().unwrap();

        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/a.pdf".to_string()],
            "the shared object must stay in the bucket"
        );
        let survivor = fixture
            .library
            .core
            .db
            .get_document("still-owner")
            .unwrap()
            .expect("the survivor is still in the library");
        assert_eq!(survivor.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert_eq!(survivor.bucket.as_deref(), Some(scope));
        assert!(Path::new(&survivor.local_path).is_file());
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects(scope)
                .unwrap()
                .is_empty(),
            "the deletion marker must be settled without deleting the object"
        );
        let record = fixture
            .library
            .core
            .db
            .sync_record(scope, "pdfs/a.pdf")
            .unwrap()
            .expect("the sync record survives for the live owner");
        assert_eq!(
            record.local_path.as_deref(),
            Some(survivor.local_path.as_str()),
            "the sync record is repaired to point at the live owner"
        );
        assert_eq!(entry_count(&fixture.library), 1);
    }

    /// A deletion marker queued before another document claimed the key must
    /// not delete the object that document now owns.
    #[test]
    fn deferred_deletion_keeps_an_object_a_newer_document_claimed() {
        let fixture = fixture();
        let scope = "s3:test/books";
        let original_bytes = sample_pdf("a");
        let removed = upload_a_pdf(&fixture, &original_bytes);

        fixture.library.remove(&removed.id).unwrap();
        // The worker has not run yet: the removal marker is still queued.
        assert_eq!(
            fixture.library.core.db.deleted_objects(scope).unwrap(),
            vec!["pdfs/a.pdf".to_string()]
        );

        // A later registration claims the key before the deletion is retried.
        let mut claimed = removed.clone();
        claimed.id = "later-owner".to_string();
        claimed.remote_key = Some("pdfs/a.pdf".to_string());
        let claimed_path = fixture._dir.path().join("claimed.pdf");
        std::fs::write(&claimed_path, &original_bytes).unwrap();
        claimed.local_path = claimed_path.display().to_string();
        fixture.library.core.db.upsert_document(&claimed).unwrap();

        fixture.library.sync_now().unwrap();

        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/a.pdf".to_string()],
            "the queued deletion must not delete the new owner's object"
        );
        let claimed = fixture
            .library
            .core
            .db
            .get_document(&claimed.id)
            .unwrap()
            .expect("the new owner is still in the library");
        assert_eq!(claimed.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects(scope)
                .unwrap()
                .is_empty()
        );
        let record = fixture
            .library
            .core
            .db
            .sync_record(scope, "pdfs/a.pdf")
            .unwrap()
            .expect("the sync record follows the new owner");
        assert_eq!(
            record.local_path.as_deref(),
            Some(claimed.local_path.as_str())
        );
        assert_eq!(entry_count(&fixture.library), 1);
    }

    /// The ordinary case: a single owner's removal still removes the object,
    /// its retry marker, and its sync record.
    #[test]
    fn removing_a_single_owner_deletes_the_object_and_its_sync_record() {
        let fixture = fixture();
        let scope = "s3:test/books";
        let document = upload_a_pdf(&fixture, &sample_pdf("a"));
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record(scope, "pdfs/a.pdf")
                .unwrap()
                .is_some()
        );

        fixture.library.remove(&document.id).unwrap();
        fixture.library.sync_now().unwrap();

        assert!(
            fixture.store.keys().is_empty(),
            "the deleted owner's object must be gone"
        );
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects(scope)
                .unwrap()
                .is_empty()
        );
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record(scope, "pdfs/a.pdf")
                .unwrap()
                .is_none(),
            "the sync record must go with the object"
        );
        assert!(fixture.library.entries().unwrap().is_empty());
    }

    /// A queued deletion must not delete bytes an external writer replaced
    /// after the removed owner recorded them; the next sync keeps them as a
    /// new document instead.
    #[test]
    fn replacing_an_object_after_removal_keeps_it_for_the_next_sync() {
        let fixture = fixture();
        let scope = "s3:test/books";
        let removed = upload_a_pdf(&fixture, &sample_pdf("a"));

        fixture.library.remove(&removed.id).unwrap();
        let replacement = sample_pdf("replacement-bytes");
        assert_ne!(replacement.len(), removed.size_bytes as usize);
        fixture.store.insert("pdfs/a.pdf", replacement.clone());

        fixture.library.sync_now().unwrap();

        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/a.pdf".to_string()],
            "the replaced object must not be deleted for its stale owner"
        );
        let documents: Vec<_> = fixture
            .library
            .core
            .db
            .list_library(Some(scope))
            .unwrap()
            .into_iter()
            .map(|entry| entry.document)
            .collect();
        assert_eq!(
            documents.len(),
            1,
            "the replacement downloads as its own document"
        );
        assert_eq!(documents[0].remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert_eq!(documents[0].size_bytes, replacement.len() as u64);
        assert_ne!(documents[0].id, removed.id);
    }

    #[test]
    fn rename_retries_when_deleting_the_old_object_fails() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        fixture.library.rename(&document.id, "B").unwrap();
        fixture.store.fail_next_delete("pdfs/a.pdf");
        fixture.library.sync_now().unwrap();

        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some(("pdfs/a.pdf".to_string(), "pdfs/B.pdf".to_string())),
            "the journal entry survives a failed source deletion"
        );
        assert!(fixture.store.keys().contains(&"pdfs/a.pdf".to_string()));
        assert!(fixture.store.keys().contains(&"pdfs/B.pdf".to_string()));

        fixture.library.sync_now().unwrap();
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
    }

    #[test]
    fn the_latest_rename_wins() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        fixture.library.rename(&document.id, "B").unwrap();
        fixture.library.rename(&document.id, "C").unwrap();
        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some(("pdfs/a.pdf".to_string(), "pdfs/C.pdf".to_string()))
        );

        fixture.library.sync_now().unwrap();
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/C.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/C.pdf".to_string()]);
    }

    #[test]
    fn removal_survives_a_library_restart() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();
        fixture.library.remove(&document.id).unwrap();

        let restarted = Library::open_with_s3_bucket(
            fixture.library.core.db.clone(),
            fixture.library.core.paths.clone(),
            fixture.store.clone(),
            fixture.library.core.bucket().config().clone(),
        );
        restarted.sync_now().unwrap();

        assert!(fixture.store.keys().is_empty());
        assert_eq!(entry_count(&restarted), 0);
        assert!(
            restarted
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn uploads_with_the_same_name_get_distinct_keys() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let first_dir = dir.path().join("one");
        let second_dir = dir.path().join("two");
        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();
        let first_path = first_dir.join("book.pdf");
        let second_path = second_dir.join("book.pdf");
        std::fs::write(&first_path, sample_pdf("one")).unwrap();
        std::fs::write(&second_path, sample_pdf("two")).unwrap();

        let first = fixture.library.import_file(&first_path).unwrap();
        let second = fixture.library.import_file(&second_path).unwrap();
        fixture.library.sync_now().unwrap();

        let first = document_by_id(&fixture.library, &first.id).unwrap();
        let second = document_by_id(&fixture.library, &second.id).unwrap();
        assert_eq!(first.remote_key.as_deref(), Some("pdfs/book.pdf"));
        assert_eq!(
            second.remote_key.as_deref(),
            Some(format!("pdfs/book-{}.pdf", &second.id[..8]).as_str())
        );
        assert_eq!(fixture.store.keys().len(), 2);
    }

    #[test]
    fn the_library_is_scoped_to_the_active_bucket() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("active.pdf");
        std::fs::write(&path, sample_pdf("active")).unwrap();
        let active = fixture.library.import_file(&path).unwrap();
        assert_eq!(active.bucket.as_deref(), Some("s3:test/books"));

        let mut other = active.clone();
        other.id = "other-bucket-book".into();
        other.title = "Other bucket book".into();
        other.bucket = Some("s3:other/books".into());
        fixture.library.core.db.upsert_document(&other).unwrap();

        let entries = fixture.library.entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].document.id, active.id);
        // Everything is still there for a view that does not scope.
        assert_eq!(fixture.library.core.db.list_library(None).unwrap().len(), 2);
    }

    #[test]
    fn sync_only_uploads_documents_of_the_active_bucket() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foreign.pdf");
        std::fs::write(&path, sample_pdf("foreign")).unwrap();
        let foreign = import_pdf_file(
            &path,
            &fixture.library.core.paths.library_dir,
            &fixture.library.core.db,
            Some("s3:other/books"),
        )
        .unwrap();
        assert!(foreign.remote_key.is_none());

        fixture.library.sync_now().unwrap();

        assert!(fixture.store.keys().is_empty());
        let foreign = fixture
            .library
            .core
            .db
            .get_document(&foreign.id)
            .unwrap()
            .unwrap();
        assert!(foreign.remote_key.is_none());
    }

    #[test]
    fn documents_without_their_file_are_hidden() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        std::fs::write(&path, sample_pdf("a")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();

        std::fs::remove_file(&document.local_path).unwrap();

        assert!(fixture.library.entries().unwrap().is_empty());
        // The row stays so a sync can bring the file back.
        assert_eq!(fixture.library.core.db.list_library(None).unwrap().len(), 1);
    }

    #[test]
    fn syncing_a_mounted_file_opens_it_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        let object = mount.join("book.pdf");
        std::fs::write(&object, sample_pdf("mounted")).unwrap();
        let library = Library::open_with_mounted_bucket(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir.clone(), covers_dir),
            BucketConfig {
                mount: true,
                mount_path: mount.display().to_string(),
                ..Default::default()
            },
        );

        library.sync_now().unwrap();

        let entries = library.entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].document.local_path, object.to_string_lossy());
        // Nothing was copied into the library directory.
        assert_eq!(std::fs::read_dir(&library_dir).unwrap().count(), 0);
    }

    #[test]
    fn a_mounted_rename_retry_recognizes_its_earlier_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        std::fs::write(mount.join("a.pdf"), sample_pdf("a")).unwrap();
        let library = Library::open_with_mounted_bucket(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir, covers_dir),
            BucketConfig {
                mount: true,
                mount_path: mount.display().to_string(),
                ..Default::default()
            },
        );
        library.sync_now().unwrap();
        let document = library.entries().unwrap()[0].document.clone();
        assert_eq!(document.remote_key.as_deref(), Some("a.pdf"));

        // Simulate a crash after the copy succeeded but before the source was
        // deleted: both objects exist under the mount, with different mtimes.
        library
            .core
            .db
            .rename_document_and_queue(&document.id, "B", "B.pdf", Some("B.pdf"))
            .unwrap();
        std::fs::copy(mount.join("a.pdf"), mount.join("B.pdf")).unwrap();
        // Make sure the copy's mtime-derived etag differs from the source's,
        // the way a real copy at a later time does.
        std::fs::File::options()
            .write(true)
            .open(mount.join("B.pdf"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();

        library.sync_now().unwrap();

        let after = document_by_id(&library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("B.pdf"));
        let mut names: Vec<String> = std::fs::read_dir(&mount)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["B.pdf".to_string()]);
    }

    #[test]
    fn categories_are_normalized_deduped_and_shared() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        std::fs::write(&path, sample_pdf("a")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();

        let saved = fixture
            .library
            .set_categories(
                &document.id,
                &[
                    " Physics ".to_string(),
                    "physics".to_string(),
                    String::new(),
                    "Research".to_string(),
                ],
            )
            .unwrap();
        assert_eq!(saved, vec!["Physics".to_string(), "Research".to_string()]);
        assert_eq!(fixture.library.categories().unwrap(), saved);
        assert_eq!(fixture.library.entries().unwrap()[0].categories, saved);

        // Names differing only in case are one category, non-ASCII too.
        let saved = fixture
            .library
            .set_categories(&document.id, &["Café".to_string(), "CAFÉ".to_string()])
            .unwrap();
        assert_eq!(saved, vec!["Café".to_string()]);

        // Renaming a category that no longer exists is an error, not a
        // silent color change.
        assert!(fixture.library.rename_category("Ghost", "Nothing").is_err());

        fixture.library.delete_category("physics").unwrap();
        assert_eq!(
            fixture.library.categories().unwrap(),
            vec!["Café".to_string()]
        );
    }

    /// Replacing the bytes under a key transfers its ownership to the new
    /// content. Removing the previous document immediately after sync must not
    /// delete the replacement object.
    #[test]
    fn removing_the_previous_document_preserves_a_replaced_object() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        let config = BucketConfig {
            mount: true,
            mount_path: mount.display().to_string(),
            ..Default::default()
        };
        let scope = config.scope_id();
        let library = Library::open_with_mounted_bucket(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir, covers_dir),
            config,
        );
        let input = dir.path().join("a.pdf");
        let original_bytes = sample_pdf("a");
        std::fs::write(&input, &original_bytes).unwrap();
        let imported = library.import_file(&input).unwrap();

        library.sync_now().unwrap();
        let uploaded = document_by_id(&library, &imported.id).unwrap();
        assert_eq!(uploaded.remote_key.as_deref(), Some("a.pdf"));
        assert!(mount.join("a.pdf").is_file());

        let replacement_bytes = sample_pdf("replacement-content");
        assert_ne!(replacement_bytes.len(), original_bytes.len());
        std::fs::write(mount.join("a.pdf"), &replacement_bytes).unwrap();

        library.sync_now().unwrap();

        let documents: Vec<_> = library
            .core
            .db
            .list_library(Some(&scope))
            .unwrap()
            .into_iter()
            .map(|entry| entry.document)
            .collect();
        assert_eq!(
            documents.len(),
            2,
            "the replacement is a second document, not a second binding of the first"
        );
        let owners: Vec<_> = documents
            .iter()
            .filter(|document| document.remote_key.as_deref() == Some("a.pdf"))
            .collect();
        assert_eq!(
            owners.len(),
            1,
            "one bucket key must name one live document"
        );
        let owner = owners[0];
        assert_ne!(owner.id, imported.id);
        assert_eq!(owner.size_bytes, replacement_bytes.len() as u64);
        assert_eq!(
            library
                .core
                .db
                .find_document_by_remote_key("a.pdf", &scope)
                .unwrap()
                .map(|document| document.id),
            Some(owner.id.clone())
        );
        let original = documents
            .iter()
            .find(|document| document.id == imported.id)
            .unwrap();
        assert_ne!(original.remote_key.as_deref(), Some("a.pdf"));
        assert!(
            Path::new(&original.local_path).is_file(),
            "the imported PDF stays in the library"
        );
        assert_eq!(
            std::fs::read(mount.join("a.pdf")).unwrap(),
            replacement_bytes
        );

        // The sync record must follow the replacement, not the superseded
        // owner, so the next sync treats a.pdf as already synced.
        let record = library
            .core
            .db
            .sync_record(&scope, "a.pdf")
            .unwrap()
            .expect("sync record for a.pdf");
        assert_eq!(
            record.local_path.as_deref(),
            Some(owner.local_path.as_str())
        );
        assert_eq!(record.size_bytes, owner.size_bytes);
        assert_ne!(
            record.local_path.as_deref(),
            Some(original.local_path.as_str())
        );

        // A following sync must not re-bind a.pdf to the superseded owner.
        library.sync_now().unwrap();
        let owners_after: Vec<_> = library
            .core
            .db
            .list_library(Some(&scope))
            .unwrap()
            .into_iter()
            .map(|entry| entry.document)
            .filter(|document| document.remote_key.as_deref() == Some("a.pdf"))
            .collect();
        assert_eq!(owners_after.len(), 1, "a.pdf must keep one owner");
        assert_eq!(owners_after[0].id, owner.id);

        // Remove the original before another sync can re-upload it under a
        // different key. Its stale binding must already have been cleared by
        // the replacement registration above.
        library.remove(&imported.id).unwrap();
        library.sync_now().unwrap();

        assert!(
            mount.join("a.pdf").is_file(),
            "removing the old owner must not delete the replacement object"
        );
        assert_eq!(
            std::fs::read(mount.join("a.pdf")).unwrap(),
            replacement_bytes
        );
        assert_eq!(
            library
                .core
                .db
                .find_document_by_remote_key("a.pdf", &scope)
                .unwrap()
                .expect("the replacement still owns a.pdf")
                .id,
            owner.id
        );
        assert_eq!(library.core.db.list_library(Some(&scope)).unwrap().len(), 1);
        assert!(library.core.db.deleted_objects(&scope).unwrap().is_empty());
    }

    #[test]
    fn transfer_summary_reports_bytes_time_and_rate() {
        let summary = SyncSummary {
            bytes: 2_000_000,
            elapsed: Duration::from_secs(2),
            ..Default::default()
        };
        assert_eq!(summary.transfer_summary(), "2.0 MB in 2.0s (1.0 MB/s)");
        assert!(SyncSummary::default().transfer_summary().is_empty());
    }
}
