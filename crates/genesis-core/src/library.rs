//! The library: document lifecycle, local files, covers, and bucket sync.
//!
//! The app sees one interface. SQLite, the filesystem, the object store, and the
//! sync worker are implementation details behind it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, mpsc},
    time::{Duration, SystemTime},
};

use anyhow::{Result, anyhow, bail};
use tokio::sync::mpsc as async_mpsc;

use crate::{
    config::BucketConfig,
    db::{
        AnnotationStyle, Bookmark, Db, Document, Highlight, HighlightChange, HighlightColor,
        LibraryEntry, ReadingState,
    },
    import::{file_matches_content, import_pdf_file, normalize_document_name},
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
    Test { config: BucketConfig },
    Rename { document_id: String },
    Delete { scope: String, keys: Vec<String> },
}

type EventSink = async_mpsc::UnboundedSender<LibraryEvent>;

/// State shared by the app handle and the sync worker.
pub(super) struct Core {
    db: Db,
    paths: LibraryPaths,
    bucket: RwLock<Bucket>,
    validated_files: Mutex<HashMap<String, CachedFileValidation>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileFingerprint {
    path: PathBuf,
    size_bytes: u64,
    modified_at: SystemTime,
}

struct CachedFileValidation {
    fingerprint: FileFingerprint,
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

    /// Validate a local file once per metadata fingerprint. This avoids
    /// rereading every PDF on each library reload while still rechecking files
    /// that changed after the last validation.
    fn file_matches_document(&self, document: &Document) -> bool {
        let path = Path::new(&document.local_path);
        let Ok(metadata) = std::fs::metadata(path) else {
            return false;
        };
        if metadata.len() != document.size_bytes {
            return false;
        }
        let Ok(modified_at) = metadata.modified() else {
            return false;
        };
        let fingerprint = FileFingerprint {
            path: path.to_path_buf(),
            size_bytes: metadata.len(),
            modified_at,
        };
        if self
            .validated_files
            .lock()
            .expect("file validation cache poisoned by a panicked operation")
            .get(&document.id)
            .is_some_and(|cached| cached.fingerprint == fingerprint)
        {
            return true;
        }

        let matches_content = file_matches_content(path, &document.id, document.size_bytes);
        let unchanged = std::fs::metadata(path).is_ok_and(|current| {
            current.len() == fingerprint.size_bytes
                && current.modified().ok() == Some(fingerprint.modified_at)
        });
        if !matches_content || !unchanged {
            return false;
        }
        self.validated_files
            .lock()
            .expect("file validation cache poisoned by a panicked operation")
            .insert(document.id.clone(), CachedFileValidation { fingerprint });
        true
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
            validated_files: Mutex::new(HashMap::new()),
        });
        core.assign_bucket_scopes(&config);
        crate::import::reap_orphaned_staging_files(&core.paths.library_dir);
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
    /// Entries whose PDF is missing or no longer matches its content address
    /// are left out: there is nothing safe to open or show a cover for. The
    /// rows stay in the database so a later import or sync can restore them.
    pub fn entries(&self) -> Result<Vec<LibraryEntry>> {
        let config = self.core.bucket().config().clone();
        let scope = config.has_target().then(|| config.scope_id());
        let mut entries = self.core.db.list_library(scope.as_deref())?;
        entries.retain(|entry| self.core.file_matches_document(&entry.document));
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

        let bucket = self.core.bucket();
        // Without a configured bucket there is no target key to remember: a
        // first upload after the user configures one derives the key from the
        // name the document has then, so don't pin a key from an empty config.
        let desired_key = (bucket.config().has_target() || current.remote_key.is_some())
            .then(|| bucket.key_for(&file_name));
        self.core.db.rename_document_and_queue(
            document_id,
            &name,
            &file_name,
            desired_key.as_deref(),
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
    /// next sync cannot resurrect the document. The markers include the key
    /// an in-flight upload is writing, even though the row does not name it
    /// yet.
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

    /// Directory holding the library's content-addressed PDF copies.
    ///
    /// Only files published here by the library are immutable; document
    /// paths outside this directory are mounted bucket objects other
    /// processes can change.
    #[must_use]
    pub fn library_dir(&self) -> &Path {
        &self.core.paths.library_dir
    }

    /// Start a bucket sync on the worker.
    pub fn sync(&self) {
        let _ = self.commands.send(Command::Sync);
    }

    /// Test a bucket connection on the worker using `config` only. The probe
    /// never touches the live bucket or assigns bucket scopes to existing
    /// documents: applying settings is `configure`'s job, called from Save
    /// and Sync.
    pub fn test_connection(&self, config: BucketConfig) {
        let _ = self.commands.send(Command::Test { config });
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
            validated_files: Mutex::new(HashMap::new()),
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
            validated_files: Mutex::new(HashMap::new()),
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
        Command::Test { config } => {
            if let Err(error) = sync::test_connection(&config, events).await {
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
            if old_key.is_empty() {
                // The document has no bucket object yet. Its first upload
                // binds this intent to the key it writes (or the upload will
                // use the new name directly), so there is nothing to move now.
                return;
            }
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

    /// A staging file name of the shape `staging_pdf_path` produces.
    fn staging_file_name(pid: u32, seq: u64) -> String {
        format!(".import.{pid}.{seq}.pdf.part")
    }

    /// Create a staging file and backdate its modification time by `age`.
    fn seed_staging_file(library_dir: &Path, pid: u32, seq: u64, age: Duration) -> PathBuf {
        let path = library_dir.join(staging_file_name(pid, seq));
        std::fs::write(&path, b"%PDF-1.4 partial").unwrap();
        set_file_age(&path, age);
        path
    }

    fn seed_old_file(path: &Path, age: Duration) {
        std::fs::write(path, b"old").unwrap();
        set_file_age(path, age);
    }

    fn set_file_age(path: &Path, age: Duration) {
        let modified = SystemTime::now().checked_sub(age).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    /// A pid that has already exited: spawn a short-lived helper and reap it.
    #[cfg(unix)]
    fn dead_pid() -> u32 {
        let mut helper = std::process::Command::new("true")
            .spawn()
            .expect("spawn short-lived helper");
        let pid = helper.id();
        helper.wait().expect("wait for helper");
        pid
    }

    /// A live child helper, killed when the test ends.
    #[cfg(unix)]
    struct LiveChild(std::process::Child);

    #[cfg(unix)]
    impl LiveChild {
        fn spawn() -> Self {
            let child = std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .expect("spawn sleep helper");
            Self(child)
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    #[cfg(unix)]
    impl Drop for LiveChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Open a library without a bucket; `Library::open` runs the staging sweep.
    fn open_library(library_dir: &Path, covers_dir: &Path) -> Library {
        let (library, _events) = Library::open(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir.to_path_buf(), covers_dir.to_path_buf()),
            BucketConfig::default(),
        )
        .unwrap();
        library
    }

    fn library_dirs(dir: &TempDir) -> (PathBuf, PathBuf) {
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        (library_dir, covers_dir)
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
    fn sync_redownloads_a_torn_local_copy_even_when_bucket_metadata_matches() {
        let fixture = fixture();
        let original = sample_pdf("remote");
        seed(&fixture, "pdfs/a.pdf", original.clone());
        assert_eq!(fixture.library.sync_now().unwrap().downloaded, 1);

        let document = fixture.library.entries().unwrap()[0].document.clone();
        let local_path = PathBuf::from(&document.local_path);
        let mut torn = std::fs::read(&local_path).unwrap();
        let torn_index = torn.len() / 2;
        torn[torn_index] ^= 0xff;
        std::fs::write(&local_path, torn).unwrap();

        let repaired = fixture.library.sync_now().unwrap();

        assert_eq!(
            repaired.downloaded, 1,
            "a matching etag and size must not validate a torn local file"
        );
        assert_eq!(std::fs::read(&local_path).unwrap(), original);
    }

    #[test]
    fn sync_does_not_upload_a_torn_local_import() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.pdf");
        let original = sample_pdf("local");
        std::fs::write(&path, &original).unwrap();
        let document = fixture.library.import_file(&path).unwrap();
        let local_path = PathBuf::from(&document.local_path);
        let mut torn = std::fs::read(&local_path).unwrap();
        let torn_index = torn.len() / 2;
        torn[torn_index] ^= 0xff;
        std::fs::write(&local_path, torn).unwrap();

        let summary = fixture.library.sync_now().unwrap();

        assert_eq!(summary.uploaded, 0);
        assert_eq!(summary.failed, 1);
        assert!(fixture.store.keys().is_empty());
    }

    #[test]
    fn entries_hide_a_torn_local_document() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.pdf");
        std::fs::write(&path, sample_pdf("local")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();
        let local_path = PathBuf::from(&document.local_path);
        assert_eq!(fixture.library.entries().unwrap().len(), 1);
        let mut torn = std::fs::read(&local_path).unwrap();
        let torn_index = torn.len() / 2;
        torn[torn_index] ^= 0xff;
        std::fs::write(&local_path, torn).unwrap();

        assert!(fixture.library.entries().unwrap().is_empty());
        assert_eq!(fixture.library.core.db.list_library(None).unwrap().len(), 1);
        fixture.library.import_file(&path).unwrap();
        assert_eq!(fixture.library.entries().unwrap().len(), 1);
    }

    #[test]
    fn a_same_size_replacement_is_fetched_and_the_sync_record_matches_it() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        let original = sample_pdf("a");
        std::fs::write(&path, &original).unwrap();
        let imported = fixture.library.import_file(&path).unwrap();
        let uploaded = fixture.library.sync_now().unwrap();
        assert_eq!(uploaded.uploaded, 1);
        assert_eq!(uploaded.failed, 0);

        let document = document_by_id(&fixture.library, &imported.id).unwrap();
        assert_eq!(document.remote_key.as_deref(), Some("pdfs/a.pdf"));
        let original_path = document.local_path.clone();
        assert_eq!(std::fs::read(&original_path).unwrap(), original);

        // Another writer replaces the object with a different PDF of the same
        // length. S3 changes the etag; the local copy is untouched.
        let replacement = sample_pdf("b");
        assert_eq!(original.len(), replacement.len());
        assert_ne!(original, replacement);
        fixture.store.insert("pdfs/a.pdf", replacement.clone());

        let synced = fixture.library.sync_now().unwrap();
        assert_eq!(synced.failed, 0);
        assert_eq!(
            synced.downloaded, 1,
            "a same-length replacement must be downloaded, not adopted from size"
        );

        let record = fixture
            .library
            .core
            .db
            .sync_record("s3:test/books", "pdfs/a.pdf")
            .unwrap()
            .unwrap();
        let recorded_path = record.local_path.expect("sync record names a local file");
        assert_eq!(
            std::fs::read(&recorded_path).unwrap(),
            replacement,
            "the sync record must name the bytes the bucket holds"
        );
        assert_eq!(
            std::fs::read(&original_path).unwrap(),
            original,
            "the previous content-addressed file is not overwritten"
        );

        let again = fixture.library.sync_now().unwrap();
        assert_eq!(again.failed, 0);
        assert_eq!(again.downloaded, 0);
        let record = fixture
            .library
            .core
            .db
            .sync_record("s3:test/books", "pdfs/a.pdf")
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read(record.local_path.unwrap()).unwrap(),
            replacement,
            "a later sync must keep the record on the replacement"
        );
    }

    #[test]
    fn a_missing_sync_record_is_downloaded_instead_of_adopted() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        // Drop the sync record while the document and its file stay behind.
        // Size equality alone must not attest the old bytes as the listing's.
        fixture
            .library
            .core
            .db
            .complete_object_deletion("s3:test/books", "pdfs/a.pdf")
            .unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record("s3:test/books", "pdfs/a.pdf")
                .unwrap()
                .is_none()
        );
        let replacement = sample_pdf("b");
        assert_eq!(document.size_bytes, replacement.len() as u64);
        fixture.store.insert("pdfs/a.pdf", replacement.clone());

        let synced = fixture.library.sync_now().unwrap();
        assert_eq!(synced.failed, 0);
        assert_eq!(
            synced.downloaded, 1,
            "a missing record cannot prove the local file matches the bucket"
        );

        let record = fixture
            .library
            .core
            .db
            .sync_record("s3:test/books", "pdfs/a.pdf")
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read(record.local_path.expect("sync record names a local file")).unwrap(),
            replacement
        );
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

    /// Another device can upload the same bytes under its own name, so one
    /// document is backed by several bucket objects. Removing it must
    /// tombstone every copy: a leftover object would re-import the removed
    /// document on the next sync, with its reading state and categories lost.
    #[test]
    fn removing_a_document_with_duplicate_bucket_objects_does_not_reimport_it() {
        let fixture = fixture();
        let bytes = sample_pdf("paper");
        seed(&fixture, "pdfs/paper.pdf", bytes.clone());
        seed(&fixture, "pdfs/other.pdf", sample_pdf("other"));
        fixture.library.sync_now().unwrap();
        let document = fixture
            .library
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.document.remote_key.as_deref() == Some("pdfs/paper.pdf"))
            .expect("the imported document owns its own key")
            .document;

        // Another device uploaded the same bytes as `paper copy.pdf`; this
        // device downloads it onto the existing document.
        seed(&fixture, "pdfs/paper copy.pdf", bytes);
        fixture.library.sync_now().unwrap();
        let scope = fixture.store.config().scope_id();
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record(&scope, "pdfs/paper copy.pdf")
                .unwrap()
                .is_some(),
            "the duplicate object is recorded against the same document"
        );
        assert_eq!(entry_count(&fixture.library), 2);

        fixture
            .library
            .save_reading_state(&document.id, 5, 2.0)
            .unwrap();
        fixture
            .library
            .set_categories(&document.id, &["keep me".to_string()])
            .unwrap();

        fixture.library.remove(&document.id).unwrap();
        assert_eq!(entry_count(&fixture.library), 1);
        let mut marked = fixture.library.core.db.deleted_objects(&scope).unwrap();
        marked.sort();
        assert_eq!(
            marked,
            vec![
                "pdfs/paper copy.pdf".to_string(),
                "pdfs/paper.pdf".to_string(),
            ],
            "every object holding the removed document's bytes is tombstoned"
        );

        fixture.library.sync_now().unwrap();
        let remaining = fixture.library.entries().unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "the removed document must not come back from the duplicate object"
        );
        assert_eq!(
            remaining[0].document.remote_key.as_deref(),
            Some("pdfs/other.pdf")
        );
        assert!(
            document_by_id(&fixture.library, &document.id).is_none(),
            "the removed document reappeared from the untombstoned copy"
        );
        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/other.pdf".to_string()],
            "only the unrelated object stays in the bucket"
        );
        assert!(
            fixture.library.categories().unwrap().is_empty(),
            "no category survives the removal"
        );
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
    fn cleared_rename_of_a_missing_object_reuploads_the_local_copy() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();
        assert!(Path::new(&document.local_path).is_file());

        // Another device removed the only bucket copy. The local file stays.
        fixture.store.remove("pdfs/a.pdf");
        fixture.library.rename(&document.id, "B").unwrap();
        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some(("pdfs/a.pdf".to_string(), "pdfs/B.pdf".to_string()))
        );

        let summary = fixture.library.sync_now().unwrap();
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none(),
            "there is nothing left to move, so the journal is cleared"
        );
        assert_eq!(
            after.remote_key.as_deref(),
            Some("pdfs/B.pdf"),
            "the surviving local copy is uploaded under the new name"
        );
        assert_eq!(summary.uploaded, 1);
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record("s3:test/books", "pdfs/a.pdf")
                .unwrap()
                .is_none(),
            "the vanished object's sync record is forgotten with the journal"
        );
    }

    #[test]
    fn rename_of_a_missing_object_keeps_another_documents_key() {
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
        let owner = fixture
            .library
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.document.file_name == "B.pdf")
            .unwrap()
            .document;

        // The source object disappeared while the wanted name belongs to
        // another live document; the local copy must not take that key over.
        fixture.store.remove("pdfs/a.pdf");
        fixture.library.rename(&document.id, "B").unwrap();
        let summary = fixture.library.sync_now().unwrap();

        let expected = format!("pdfs/B-{}.pdf", &document.id[..8]);
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some(expected.as_str()));
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none()
        );
        let owner_after = document_by_id(&fixture.library, &owner.id).unwrap();
        assert_eq!(owner_after.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert_eq!(summary.uploaded, 1);
        assert_eq!(
            fixture.store.keys(),
            vec![expected, "pdfs/B.pdf".to_string()]
        );
    }

    #[test]
    fn rename_retry_adopts_its_own_copy_when_the_source_is_gone() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        // An earlier attempt copied the object and then the source vanished
        // (here: another device deleted it) before the document was updated.
        fixture.store.insert("pdfs/B.pdf", sample_pdf("a"));
        fixture.store.remove("pdfs/a.pdf");
        fixture.library.rename(&document.id, "B").unwrap();
        let summary = fixture.library.sync_now().unwrap();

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
        assert_eq!(summary.uploaded, 0, "the bucket already holds the copy");
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
    }

    #[test]
    fn missing_rename_without_a_local_copy_still_releases_the_stale_key() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();

        // The object is gone from the bucket and the local file is gone too.
        fixture.store.remove("pdfs/a.pdf");
        std::fs::remove_file(&document.local_path).unwrap();
        fixture.library.rename(&document.id, "B").unwrap();
        let summary = fixture.library.sync_now().unwrap();

        let after = fixture
            .library
            .core
            .db
            .get_document(&document.id)
            .unwrap()
            .unwrap();
        assert!(
            after.remote_key.is_none(),
            "no bucket object exists, so the document must not claim one"
        );
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none(),
            "the rename that cannot be completed is not retried forever"
        );
        assert_eq!(summary.uploaded, 0, "there is no local bytes to upload");
        assert!(fixture.store.keys().is_empty());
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

    /// A rename that lands while the first upload is streaming must end with
    /// the bucket object under the new name. The upload snapshotted
    /// `Before.pdf` before the rename; the rename journals the wanted key with
    /// no source, and recording the upload binds that intent to the key the
    /// upload wrote so the queued bucket move has an object to move from.
    #[test]
    fn rename_during_first_upload_moves_the_object_and_settles() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Before.pdf");
        std::fs::write(&path, sample_pdf("before")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();
        assert!(document.remote_key.is_none());

        fixture.store.hold_next_put();
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_put();

        let renamed = fixture.library.rename(&document.id, "After").unwrap();
        assert_eq!(renamed.title, "After");
        assert_eq!(renamed.file_name, "After.pdf");
        assert!(renamed.remote_key.is_none());
        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some((String::new(), "pdfs/After.pdf".to_string())),
            "the rename is journaled while the document has no object yet"
        );
        fixture.store.release_put();

        let summary = sync.join().unwrap().unwrap();
        assert_eq!(summary.uploaded, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/Before.pdf".to_string()],
            "the upload wrote the key it snapshotted before the rename"
        );
        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some(("pdfs/Before.pdf".to_string(), "pdfs/After.pdf".to_string())),
            "recording the upload must bind the rename to the object it wrote"
        );

        // The rename queued this command while the worker was still syncing;
        // the worker runs it right after the sync that recorded the upload.
        let (events, _events_rx) = async_mpsc::unbounded_channel();
        test_runtime().block_on(handle_command(
            &fixture.library.core,
            Command::Rename {
                document_id: document.id.clone(),
            },
            &events,
        ));

        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.file_name, "After.pdf");
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/After.pdf"));
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/After.pdf".to_string()],
            "only the object named after the current name may remain"
        );

        // A later sync must not upload the document again or queue another
        // rename. `s3s-fs` leaves ETags out of its listings, so the first pass
        // re-adopts the same content id into its sync record; the bucket and
        // the document stay untouched, and the following pass is a full no-op.
        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.uploaded, 0, "a later sync must not upload again");
        assert_eq!(next.failed, 0);
        assert_eq!(entry_count(&fixture.library), 1, "no duplicate document");
        let again = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(again.remote_key.as_deref(), Some("pdfs/After.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/After.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none(),
            "a later sync must not queue another rename"
        );

        let steady = fixture.library.sync_now().unwrap();
        assert_eq!(steady.uploaded, 0);
        assert_eq!(steady.downloaded, 0);
        assert_eq!(steady.skipped, 1);
        let still = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(still.remote_key.as_deref(), Some("pdfs/After.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/After.pdf".to_string()]);
    }

    /// The same race is healed by the next sync when the queued command does
    /// not get to run (for example after a restart).
    #[test]
    fn rename_during_first_upload_is_reconciled_by_the_next_sync() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Before.pdf");
        std::fs::write(&path, sample_pdf("before")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();

        fixture.store.hold_next_put();
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_put();
        fixture.library.rename(&document.id, "After").unwrap();
        fixture.store.release_put();

        let summary = sync.join().unwrap().unwrap();
        assert_eq!(summary.uploaded, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(fixture.store.keys(), vec!["pdfs/Before.pdf".to_string()]);

        let repaired = fixture.library.sync_now().unwrap();
        assert_eq!(repaired.failed, 0);
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.file_name, "After.pdf");
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/After.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/After.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none()
        );

        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.uploaded, 0);
        assert_eq!(next.downloaded, 0);
        assert_eq!(next.skipped, 1);
        assert_eq!(fixture.store.keys(), vec!["pdfs/After.pdf".to_string()]);
    }

    /// Renaming a never-synced document with no upload in flight uploads
    /// directly under the new name, as before.
    #[test]
    fn rename_before_first_upload_lands_on_the_new_name() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Before.pdf");
        std::fs::write(&path, sample_pdf("before")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();

        let renamed = fixture.library.rename(&document.id, "After").unwrap();
        assert!(renamed.remote_key.is_none());
        assert_eq!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap(),
            Some((String::new(), "pdfs/After.pdf".to_string()))
        );

        let summary = fixture.library.sync_now().unwrap();
        assert_eq!(summary.uploaded, 1);
        assert_eq!(summary.failed, 0);
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/After.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/After.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none()
        );

        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.uploaded, 0, "a later sync must not upload again");
        assert_eq!(next.failed, 0);
        assert_eq!(entry_count(&fixture.library), 1);
        let steady = fixture.library.sync_now().unwrap();
        assert_eq!(steady.uploaded, 0);
        assert_eq!(steady.downloaded, 0);
        assert_eq!(steady.skipped, 1);
    }

    /// Renaming a never-synced document without a configured bucket must not
    /// pin a target key from the empty config: the first upload after the
    /// user configures a bucket derives the key from the current name.
    #[test]
    fn rename_without_a_bucket_does_not_journal_a_stale_target_key() {
        let dir = tempfile::tempdir().unwrap();
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        let store = test_s3::TestS3::start();
        let library = Library::open_with_s3_bucket(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir, covers_dir),
            store,
            BucketConfig::default(),
        );
        let path = dir.path().join("Before.pdf");
        std::fs::write(&path, sample_pdf("before")).unwrap();
        let document = library.import_file(&path).unwrap();
        assert!(document.bucket.is_none());

        let renamed = library.rename(&document.id, "After").unwrap();
        assert_eq!(renamed.file_name, "After.pdf");
        assert!(
            library
                .core
                .db
                .pending_rename(&document.id)
                .unwrap()
                .is_none(),
            "there is no bucket key to remember until a bucket is configured"
        );
    }

    /// Removing the document after a rename that landed mid-upload must not
    /// tombstone the name it only wanted: nothing of ours ever had that key.
    #[test]
    fn removing_during_first_upload_after_a_rename_leaves_no_object() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Before.pdf");
        std::fs::write(&path, sample_pdf("before")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();

        fixture.store.hold_next_put();
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_put();

        fixture.library.rename(&document.id, "After").unwrap();
        fixture.library.remove(&document.id).unwrap();
        assert_eq!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap(),
            vec!["pdfs/Before.pdf".to_string()],
            "only the key the upload is writing belongs to us"
        );
        fixture.store.release_put();

        let summary = sync.join().unwrap().unwrap();
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.uploaded, 0);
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

        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.downloaded, 0);
        assert_eq!(entry_count(&fixture.library), 0);
        assert!(fixture.store.keys().is_empty());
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

    /// The deletion-retry pass has already finished, then the user removes a
    /// document while the bucket listing is still open. The download of that
    /// object must not put the row back.
    #[test]
    fn removal_during_listing_is_not_undone_by_the_download() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let removed = fixture.library.entries().unwrap()[0].document.clone();
        let removed_path = PathBuf::from(&removed.local_path);
        seed(&fixture, "pdfs/b.pdf", sample_pdf("b"));

        fixture.store.hold_next_list();
        fixture.store.take_get_count();
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_list();

        fixture.library.remove(&removed.id).unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&removed.id)
                .unwrap()
                .is_none(),
            "the removal must commit before the listing is released"
        );
        assert!(!removed_path.exists());
        fixture.store.release_list();

        let summary = sync.join().unwrap().unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&removed.id)
                .unwrap()
                .is_none(),
            "a download started after the removal must not put the document back"
        );
        assert!(!removed_path.exists());
        assert!(document_by_id(&fixture.library, &removed.id).is_none());
        assert_eq!(summary.failed, 0);
        assert_eq!(
            summary.downloaded, 1,
            "only the untouched object is downloaded"
        );
        assert_eq!(
            fixture.store.take_get_count(),
            1,
            "the removed object is still marked deleted, so it must not be downloaded"
        );
        let kept = fixture.library.entries().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].document.file_name, "b.pdf");

        // The queued bucket delete runs on the next sync. Clearing the marker
        // must not be what finally drops the row — the row never came back.
        fixture.library.sync_now().unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&removed.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(entry_count(&fixture.library), 1);
        assert_eq!(fixture.store.keys(), vec!["pdfs/b.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects(&fixture.store.config().scope_id())
                .unwrap()
                .is_empty()
        );
    }

    /// The download was already in flight when the user removed the document.
    /// Registration has to notice the tombstone; skipping at list time cannot.
    #[test]
    fn in_flight_download_does_not_reregister_a_removed_document() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();
        let local_path = PathBuf::from(&document.local_path);
        // The file is gone, so the next sync has to download it again. The row
        // is still there until the removal below, which lands mid-download.
        std::fs::remove_file(&local_path).unwrap();

        fixture.store.hold_next_get();
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_get();

        fixture.library.remove(&document.id).unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&document.id)
                .unwrap()
                .is_none()
        );
        fixture.store.release_get();

        let summary = sync.join().unwrap().unwrap();
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.skipped, 1);
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&document.id)
                .unwrap()
                .is_none(),
            "the download that was already in flight must not recreate the removed document"
        );
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record(&fixture.store.config().scope_id(), "pdfs/a.pdf")
                .unwrap()
                .is_none(),
            "a rejected download must not record a successful sync"
        );
        assert!(!local_path.exists());
        assert!(document_by_id(&fixture.library, &document.id).is_none());

        fixture.library.sync_now().unwrap();
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&document.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(entry_count(&fixture.library), 0);
        assert!(fixture.store.keys().is_empty());
    }

    /// The upload was already streaming when the user removed the document.
    /// The object it writes must be tombstoned and deleted, not left for the
    /// next sync to import the document again.
    #[test]
    fn removing_a_document_during_its_upload_does_not_resurrect_it() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        std::fs::write(&path, sample_pdf("big book")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();
        assert!(document.remote_key.is_none());
        let local_path = PathBuf::from(&document.local_path);

        fixture.store.hold_next_put();
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_put();

        fixture.library.remove(&document.id).unwrap();
        assert!(!local_path.exists());
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&document.id)
                .unwrap()
                .is_none(),
            "the removal must commit while the upload is held"
        );
        fixture.store.release_put();

        let summary = sync.join().unwrap().unwrap();
        assert_eq!(summary.failed, 0, "the moot upload is not a failure");
        assert_eq!(summary.uploaded, 0);
        assert_eq!(summary.skipped, 1);
        assert!(
            fixture.store.keys().is_empty(),
            "the object of the removed document stayed in the bucket: {:?}",
            fixture.store.keys()
        );
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects(&fixture.store.config().scope_id())
                .unwrap()
                .is_empty()
        );

        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.failed, 0);
        assert_eq!(next.downloaded, 0);
        assert!(document_by_id(&fixture.library, &document.id).is_none());
        assert_eq!(entry_count(&fixture.library), 0);
        assert!(fixture.store.keys().is_empty());
    }

    /// When the bucket refuses the cleanup delete, the deletion marker keeps
    /// the aborted upload from resurrecting the document until a later sync
    /// finishes the job.
    #[test]
    fn a_failed_cleanup_of_a_removed_upload_is_retried_by_the_next_sync() {
        let fixture = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        std::fs::write(&path, sample_pdf("big book")).unwrap();
        let document = fixture.library.import_file(&path).unwrap();
        let key = fixture.store.config().object_key(&document.file_name);

        fixture.store.hold_next_put();
        fixture.store.fail_next_delete(&key);
        let syncing = fixture.library.clone();
        let sync = std::thread::spawn(move || syncing.sync_now());
        fixture.store.wait_for_put();

        fixture.library.remove(&document.id).unwrap();
        fixture.store.release_put();
        let summary = sync.join().unwrap().unwrap();
        assert_eq!(summary.failed, 0);
        assert_eq!(
            fixture
                .library
                .core
                .db
                .deleted_objects(&fixture.store.config().scope_id())
                .unwrap(),
            vec![key.clone()],
            "a failed cleanup must leave a durable deletion marker"
        );
        assert_eq!(fixture.store.keys(), vec![key.clone()]);

        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.failed, 0);
        assert!(document_by_id(&fixture.library, &document.id).is_none());
        assert_eq!(entry_count(&fixture.library), 0);
        assert!(fixture.store.keys().is_empty());
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects(&fixture.store.config().scope_id())
                .unwrap()
                .is_empty()
        );
    }

    /// A tombstone stops a bucket download from adopting the key. It must not
    /// stop the user from importing that PDF again themselves.
    #[test]
    fn a_removed_document_can_be_imported_again_locally() {
        let fixture = fixture();
        let bytes = sample_pdf("a");
        seed(&fixture, "pdfs/a.pdf", bytes.clone());
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();
        fixture.library.remove(&document.id).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, bytes).unwrap();
        let imported = fixture.library.import_file(&path).unwrap();

        assert_eq!(imported.id, document.id);
        assert_eq!(imported.remote_key, None);
        assert!(
            fixture
                .library
                .core
                .db
                .get_document(&document.id)
                .unwrap()
                .is_some()
        );
        assert!(document_by_id(&fixture.library, &document.id).is_some());

        fixture.library.sync_now().unwrap();
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/a.pdf".to_string()]);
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

    /// A failed deletion retry can leave a marker for a key that has no object
    /// yet (a pending rename's target). A later upload may reuse that key; the
    /// marker must not delete the upload that now owns it.
    #[test]
    fn a_stale_deletion_marker_does_not_delete_a_later_upload_that_reused_its_key() {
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

        // The retry of the rename target's marker fails transiently, so the
        // marker survives while a new B.pdf is imported and uploaded there.
        fixture.store.fail_next_delete("pdfs/B.pdf");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("B.pdf");
        std::fs::write(&path, sample_pdf("replacement")).unwrap();
        let replacement = fixture.library.import_file(&path).unwrap();

        let first = fixture.library.sync_now().unwrap();
        assert_eq!(first.failed, 0);
        assert_eq!(first.uploaded, 1);
        let uploaded = document_by_id(&fixture.library, &replacement.id).unwrap();
        assert_eq!(uploaded.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap()
                .is_empty(),
            "the upload must supersede the stale deletion marker"
        );

        // A later retry must leave the live upload and its sync record alone.
        let second = fixture.library.sync_now().unwrap();
        assert_eq!(second.failed, 0);
        assert_eq!(second.uploaded, 0);
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
        let after = document_by_id(&fixture.library, &replacement.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record("s3:test/books", "pdfs/B.pdf")
                .unwrap()
                .is_some(),
            "settling the marker must keep the live document's sync record"
        );

        let third = fixture.library.sync_now().unwrap();
        assert_eq!(third.failed, 0);
        assert_eq!(third.downloaded, 0);
        assert_eq!(third.uploaded, 0);
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
        assert_eq!(entry_count(&fixture.library), 1);
    }

    /// A stale marker must also leave alone an object that a rename moved onto
    /// its key after the marker was written.
    #[test]
    fn a_stale_deletion_marker_does_not_delete_a_renamed_object_that_reused_its_key() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        seed(&fixture, "pdfs/c.pdf", sample_pdf("c"));
        fixture.library.sync_now().unwrap();
        let entries = fixture.library.entries().unwrap();
        let doomed = entries
            .iter()
            .find(|entry| entry.document.file_name == "a.pdf")
            .unwrap()
            .document
            .clone();
        let keeper = entries
            .iter()
            .find(|entry| entry.document.file_name == "c.pdf")
            .unwrap()
            .document
            .clone();

        // Removing the renamed document marks the rename target, which has no
        // object yet; the retry fails transiently and the marker survives.
        fixture.library.rename(&doomed.id, "B").unwrap();
        fixture.library.remove(&doomed.id).unwrap();
        fixture.store.fail_next_delete("pdfs/B.pdf");
        let first = fixture.library.sync_now().unwrap();
        assert_eq!(first.failed, 0);
        assert_eq!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap(),
            vec!["pdfs/B.pdf".to_string()],
            "the failed retry left the marker behind"
        );
        assert_eq!(fixture.store.keys(), vec!["pdfs/c.pdf".to_string()]);

        // The other document takes the same target name later.
        fixture.library.rename(&keeper.id, "B").unwrap();
        let second = fixture.library.sync_now().unwrap();
        assert_eq!(second.failed, 0);
        let moved = document_by_id(&fixture.library, &keeper.id).unwrap();
        assert_eq!(moved.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap()
                .is_empty(),
            "the move must supersede the stale marker"
        );
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record("s3:test/books", "pdfs/B.pdf")
                .unwrap()
                .is_some(),
            "settling the marker must keep the live document's sync record"
        );
        assert_eq!(entry_count(&fixture.library), 1);

        let third = fixture.library.sync_now().unwrap();
        assert_eq!(third.failed, 0);
        assert_eq!(third.downloaded, 0);
        assert_eq!(fixture.store.keys(), vec!["pdfs/B.pdf".to_string()]);
    }

    /// A marker can name a key that a live document owns when the marker was
    /// written while that document was uploading under the same name. Retrying
    /// it must drop the marker, not delete the document's object.
    #[test]
    fn a_deletion_marker_for_a_live_documents_key_is_dropped_without_deleting_its_object() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        fixture.library.sync_now().unwrap();
        let document = fixture.library.entries().unwrap()[0].document.clone();
        assert_eq!(document.remote_key.as_deref(), Some("pdfs/a.pdf"));

        // Simulate the state left when removal of another document wrote a
        // marker while this document was taking the key over.
        fixture
            .library
            .core
            .db
            .mark_object_deleted("s3:test/books", "pdfs/a.pdf")
            .unwrap();
        let summary = fixture.library.sync_now().unwrap();
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.downloaded, 0);
        assert_eq!(
            fixture.store.keys(),
            vec!["pdfs/a.pdf".to_string()],
            "the retry deleted the live document's object"
        );
        assert!(
            fixture
                .library
                .core
                .db
                .deleted_objects("s3:test/books")
                .unwrap()
                .is_empty(),
            "the stale marker must be settled"
        );
        assert!(
            fixture
                .library
                .core
                .db
                .sync_record("s3:test/books", "pdfs/a.pdf")
                .unwrap()
                .is_some(),
            "settling the stale marker must keep the live document's sync record"
        );
        let after = document_by_id(&fixture.library, &document.id).unwrap();
        assert_eq!(after.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert_eq!(entry_count(&fixture.library), 1);

        let next = fixture.library.sync_now().unwrap();
        assert_eq!(next.failed, 0);
        assert_eq!(next.downloaded, 0);
        assert_eq!(fixture.store.keys(), vec!["pdfs/a.pdf".to_string()]);
    }

    #[test]
    fn removing_a_renamed_document_does_not_delete_another_documents_object() {
        let fixture = fixture();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("keeper"));
        seed(&fixture, "pdfs/b.pdf", sample_pdf("doomed"));
        fixture.library.sync_now().unwrap();

        let entries = fixture.library.entries().unwrap();
        let keeper = entries
            .iter()
            .find(|entry| entry.document.file_name == "a.pdf")
            .unwrap()
            .document
            .clone();
        let doomed = entries
            .iter()
            .find(|entry| entry.document.file_name == "b.pdf")
            .unwrap()
            .document
            .clone();
        assert_eq!(keeper.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert_eq!(doomed.remote_key.as_deref(), Some("pdfs/b.pdf"));

        // The move is only journaled. The bucket rename has not run, and the
        // wanted key is the other document's object.
        fixture.library.rename(&doomed.id, "a").unwrap();
        assert_eq!(
            fixture.library.core.db.pending_rename(&doomed.id).unwrap(),
            Some(("pdfs/b.pdf".to_string(), "pdfs/a.pdf".to_string()))
        );

        fixture.library.remove(&doomed.id).unwrap();
        let marked = fixture
            .library
            .core
            .db
            .deleted_objects("s3:test/books")
            .unwrap();
        assert!(
            !marked.contains(&"pdfs/a.pdf".to_string()),
            "removal tombstoned a key a live document owns: {marked:?}"
        );
        assert!(
            marked.contains(&"pdfs/b.pdf".to_string()),
            "the removed document's own key should still be deleted: {marked:?}"
        );

        fixture.library.sync_now().unwrap();
        let keys = fixture.store.keys();
        assert!(
            keys.contains(&"pdfs/a.pdf".to_string()),
            "the keeper's bucket object was deleted: {keys:?}"
        );
        assert!(
            !keys.contains(&"pdfs/b.pdf".to_string()),
            "the removed document's object should be gone: {keys:?}"
        );
        let keeper_after = document_by_id(&fixture.library, &keeper.id).unwrap();
        assert_eq!(keeper_after.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert!(Path::new(&keeper_after.local_path).exists());

        // A later sync must not clear the key or fail to see the object.
        fixture.library.sync_now().unwrap();
        let keeper_later = document_by_id(&fixture.library, &keeper.id).unwrap();
        assert_eq!(keeper_later.remote_key.as_deref(), Some("pdfs/a.pdf"));
        assert!(fixture.store.keys().contains(&"pdfs/a.pdf".to_string()));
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

    #[cfg(unix)]
    #[test]
    fn opening_the_library_reaps_stale_staging_files_from_dead_processes() {
        let dir = tempfile::tempdir().unwrap();
        let (library_dir, covers_dir) = library_dirs(&dir);
        let pid = dead_pid();
        let stale_two_hours =
            seed_staging_file(&library_dir, pid, 0, Duration::from_secs(2 * 60 * 60));
        let stale_thirty_hours =
            seed_staging_file(&library_dir, pid, 1, Duration::from_secs(30 * 60 * 60));
        let fresh = seed_staging_file(&library_dir, pid, 2, Duration::ZERO);

        let _library = open_library(&library_dir, &covers_dir);

        assert!(
            !stale_two_hours.exists(),
            "a staging file past the 1h floor whose pid is gone must be reaped on Library::open"
        );
        assert!(
            !stale_thirty_hours.exists(),
            "every stale staging file of a dead pid must be reaped on Library::open"
        );
        assert!(
            fresh.exists(),
            "a fresh staging file must survive even when its pid is gone"
        );
    }

    #[cfg(unix)]
    #[test]
    fn opening_the_library_reaps_a_live_pid_staging_file_only_after_the_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let (library_dir, covers_dir) = library_dirs(&dir);
        let child = LiveChild::spawn();
        let young = seed_staging_file(
            &library_dir,
            child.pid(),
            0,
            Duration::from_secs(2 * 60 * 60),
        );
        let past_ceiling = seed_staging_file(
            &library_dir,
            child.pid(),
            1,
            Duration::from_secs(25 * 60 * 60),
        );

        let _library = open_library(&library_dir, &covers_dir);

        assert!(
            young.exists(),
            "a live process's recent staging file must not be deleted"
        );
        assert!(
            !past_ceiling.exists(),
            "a staging file past the 24h pid-reuse ceiling must be reaped even when its pid is alive"
        );
    }

    #[test]
    fn opening_the_library_never_reaps_its_own_pid_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let (library_dir, covers_dir) = library_dirs(&dir);
        let own_pid = std::process::id();
        let old = seed_staging_file(&library_dir, own_pid, 0, Duration::from_secs(25 * 60 * 60));
        let fresh = seed_staging_file(&library_dir, own_pid, 1, Duration::ZERO);

        let _library = open_library(&library_dir, &covers_dir);

        assert!(
            old.exists(),
            "own-pid staging files must be spared even past the age ceiling"
        );
        assert!(fresh.exists());
    }

    #[cfg(unix)]
    #[test]
    fn sync_startup_reaps_a_stale_download_staging_file() {
        let fixture = fixture();
        let library_dir = fixture.library.core.paths.library_dir.clone();
        seed(&fixture, "pdfs/a.pdf", sample_pdf("a"));
        let dead = dead_pid();
        let stale = seed_staging_file(&library_dir, dead, 0, Duration::from_secs(2 * 60 * 60));
        let live = seed_staging_file(
            &library_dir,
            std::process::id(),
            1,
            Duration::from_secs(2 * 60 * 60),
        );
        assert!(
            stale.exists() && live.exists(),
            "the fixture opens without a sweep, so both staging files start present"
        );

        let summary = fixture.library.sync_now().unwrap();

        assert_eq!(summary.downloaded, 1);
        assert_eq!(summary.failed, 0);
        assert!(
            !stale.exists(),
            "sync startup must reap an orphaned download staging file"
        );
        assert!(
            live.exists(),
            "sync startup must spare the test process's own staging file"
        );
        assert_eq!(entry_count(&fixture.library), 1);
    }

    #[test]
    fn malformed_and_foreign_files_in_the_library_are_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let (library_dir, covers_dir) = library_dirs(&dir);
        let old = Duration::from_secs(48 * 60 * 60);
        let names = [
            ".import.foo.1.pdf.part",
            ".import.0.0.pdf.part",
            ".import.2147483648.0.pdf.part",
            ".import.99999999999.0.pdf.part",
            ".import.123.abc.pdf.part",
            ".import.123.1.2.pdf.part",
            ".import.123.1.pdf.part.bak",
            ".import.123.pdf.part",
            ".import..1.pdf.part",
            ".import.-1.1.pdf.part",
            ".import.1.1.PDF.part",
            ".import.1.1.pdf.part ",
            ".DS_Store",
            "notes.txt",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.pdf",
        ];
        let mut kept = Vec::new();
        for name in names {
            let path = library_dir.join(name);
            seed_old_file(&path, old);
            kept.push(path);
        }
        let directory = library_dir.join(".import.123.0.pdf.part");
        std::fs::create_dir(&directory).unwrap();

        let _library = open_library(&library_dir, &covers_dir);

        for path in &kept {
            assert!(path.is_file(), "{} must be left untouched", path.display());
        }
        assert!(
            directory.is_dir(),
            "a directory matching the staging name must be left untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unremovable_staging_file_does_not_make_library_open_fail() {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreMode {
            path: PathBuf,
            mode: u32,
        }
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(
                    &self.path,
                    std::fs::Permissions::from_mode(self.mode),
                );
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (library_dir, covers_dir) = library_dirs(&dir);
        let pid = dead_pid();
        let stale = seed_staging_file(&library_dir, pid, 0, Duration::from_secs(2 * 60 * 60));
        let mode = std::fs::metadata(&library_dir)
            .unwrap()
            .permissions()
            .mode();
        let restore = RestoreMode {
            path: library_dir.clone(),
            mode,
        };
        std::fs::set_permissions(&library_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let opened = Library::open(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir.clone(), covers_dir),
            BucketConfig::default(),
        );
        drop(restore);

        assert!(
            opened.is_ok(),
            "a staging file that cannot be removed must not fail Library::open: {:?}",
            opened.err()
        );
        if unsafe { libc::geteuid() } != 0 {
            assert!(
                stale.exists(),
                "the read-only directory should have prevented the removal"
            );
        }
        let (library, _events) = opened.unwrap();
        assert!(library.entries().unwrap().is_empty());
    }

    #[test]
    fn importing_a_pdf_still_commits_with_the_reaper_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let (library_dir, covers_dir) = library_dirs(&dir);
        let library = open_library(&library_dir, &covers_dir);
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("happy.pdf");
        let bytes = sample_pdf("happy");
        std::fs::write(&source, &bytes).unwrap();

        let document = library.import_file(&source).unwrap();

        let committed = library_dir.join(format!("{}.pdf", document.id));
        assert_eq!(PathBuf::from(&document.local_path), committed);
        assert_eq!(std::fs::read(&committed).unwrap(), bytes);
        assert_eq!(entry_count(&library), 1);
        let staging: Vec<_> = std::fs::read_dir(&library_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".import."))
            .collect();
        assert!(
            staging.is_empty(),
            "a committed import must leave no staging file: {staging:?}"
        );
    }

    /// Testing a connection probes the given settings without taking them
    /// over: the live bucket stays as it was and a document imported while no
    /// bucket is configured is not stamped with the tested bucket's scope.
    #[test]
    fn test_connection_probes_given_config_without_taking_over_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        let mount = dir.path().join("mount-b");
        for path in [&library_dir, &covers_dir, &mount] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(mount.join("remote.pdf"), sample_pdf("remote")).unwrap();

        let (library, mut events) = Library::open(
            Db::open_in_memory().unwrap(),
            LibraryPaths::new(library_dir, covers_dir),
            BucketConfig::default(),
        )
        .unwrap();

        let source = dir.path().join("legacy.pdf");
        std::fs::write(&source, sample_pdf("legacy")).unwrap();
        let legacy = library.import_file(&source).unwrap();
        assert_eq!(legacy.bucket, None, "no bucket is configured yet");

        let candidate = BucketConfig {
            mount: true,
            mount_path: mount.display().to_string(),
            ..Default::default()
        };
        library.test_connection(candidate.clone());

        let tested = test_runtime().block_on(async {
            loop {
                match events.next().await.expect("the library worker stopped") {
                    LibraryEvent::Tested(message) => break message,
                    LibraryEvent::Problem(message) => {
                        panic!("the connection test failed: {message}")
                    }
                    _ => {}
                }
            }
        });
        assert_eq!(tested.key(), Some("sync.connected"));
        let rendered = tested.to_string();
        assert!(
            rendered.contains(&mount.display().to_string()),
            "the probe must test the settings it was given: {rendered}"
        );

        // Nothing about the live library changed: it still has no bucket, the
        // document imported without one is still unscoped, and a new import
        // does not land in the tested bucket either.
        assert_eq!(library.core.bucket().config(), &BucketConfig::default());
        assert_eq!(
            library
                .core
                .db
                .get_document(&legacy.id)
                .unwrap()
                .unwrap()
                .bucket,
            None,
            "testing bucket B stamped the unscoped document with B's scope"
        );
        let after = dir.path().join("after.pdf");
        std::fs::write(&after, sample_pdf("after")).unwrap();
        let imported = library.import_file(&after).unwrap();
        assert_eq!(
            imported.bucket, None,
            "an import after testing B was scoped to the tested bucket"
        );
        assert_eq!(entry_count(&library), 2);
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
