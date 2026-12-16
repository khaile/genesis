//! The library: document lifecycle, local files, covers, and bucket sync.
//!
//! The app sees one interface. SQLite, the filesystem, the object store, and the
//! sync worker are implementation details behind it.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock, mpsc},
};

use anyhow::{Result, anyhow, bail};
use tokio::sync::mpsc as async_mpsc;

use crate::{
    config::BucketConfig,
    db::{Bookmark, Db, Document, LibraryEntry, ReadingState},
    import::{import_pdf_file, normalize_document_name},
};

mod object_store;
mod sync;

use object_store::Bucket;

/// Filesystem locations owned by the library.
#[derive(Clone, Debug)]
pub struct LibraryPaths {
    library_dir: PathBuf,
    covers_dir: PathBuf,
}

impl LibraryPaths {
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
    /// A human-readable progress message.
    Status(String),
    /// A non-fatal problem; the operation may still succeed or be retried.
    Problem(String),
    Progress {
        done: usize,
        total: usize,
        label: String,
    },
    /// The library contents changed; reload entries.
    Changed,
    Finished(SyncSummary),
    /// A sync could not run at all.
    Failed(String),
}

/// Counts from one bucket sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub downloaded: usize,
    pub uploaded: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// What happened when a document was removed.
#[derive(Clone, Debug)]
pub struct RemovalSummary {
    pub title: String,
    /// Local files that could not be deleted. The library row and bucket
    /// deletion markers are already committed.
    pub warnings: Vec<String>,
}

enum Command {
    Sync,
    Test,
    Rename { document_id: String },
    Delete { keys: Vec<String> },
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
        self.bucket
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_bucket(&self, bucket: Bucket) {
        *self
            .bucket
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = bucket;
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

impl LibraryEvents {
    /// The next event, waiting for it on a plain (non-async) thread.
    pub fn blocking_next(&mut self) -> Option<LibraryEvent> {
        self.rx.blocking_recv()
    }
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
            bucket: RwLock::new(Bucket::s3(config)),
        });
        let (commands, events) = start_worker(core.clone());
        Ok((Self { core, commands }, events))
    }

    /// Point the library at the bucket settings currently in Preferences.
    pub fn configure(&self, config: BucketConfig) {
        self.core.set_bucket(Bucket::s3(config));
    }

    pub fn entries(&self) -> Result<Vec<LibraryEntry>> {
        self.core.db.list_library()
    }

    pub fn import_file(&self, path: &Path) -> Result<Document> {
        import_pdf_file(path, &self.core.paths.library_dir, &self.core.db)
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
            let _ = self.commands.send(Command::Delete { keys: removed.keys });
        }
        Ok(RemovalSummary {
            title: removed.document.title,
            warnings,
        })
    }

    pub fn reading_state(&self, id: &str) -> Result<ReadingState> {
        self.core.db.reading_state(id)
    }

    pub fn save_reading_state(&self, id: &str, page: u32, zoom: f32) -> Result<()> {
        self.core.db.save_reading_state(id, page, zoom)
    }

    pub fn touch_opened(&self, id: &str) -> Result<()> {
        self.core.db.touch_opened(id)
    }

    pub fn bookmarks(&self, document_id: &str) -> Result<Vec<Bookmark>> {
        self.core.db.bookmarks(document_id)
    }

    pub fn toggle_bookmark(&self, document_id: &str, page: u32) -> Result<bool> {
        self.core.db.toggle_bookmark(document_id, page)
    }

    pub fn remove_bookmark(&self, document_id: &str, page: u32) -> Result<()> {
        self.core.db.remove_bookmark(document_id, page)
    }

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
    fn open_with_memory_bucket(
        db: Db,
        paths: LibraryPaths,
        store: object_store::MemoryStore,
        config: BucketConfig,
    ) -> Self {
        let core = Arc::new(Core {
            db,
            paths,
            bucket: RwLock::new(Bucket::memory(config, store)),
        });
        // No worker: tests drive `sync_now` directly and inspect the journal.
        let (commands, _events) = mpsc::channel();
        Self { core, commands }
    }

    #[cfg(test)]
    pub(crate) fn sync_now(&self) -> Result<SyncSummary> {
        let (events, _events_rx) = async_mpsc::unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(sync::sync(&self.core, &events))
    }
}

impl LibraryEvents {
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
            Err(error) => emit(events, LibraryEvent::Failed(format!("{error:#}"))),
        },
        Command::Test => {
            if let Err(error) = sync::test_connection(core, events).await {
                emit(
                    events,
                    LibraryEvent::Problem(format!(
                        "Could not test the bucket connection: {error:#}"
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
                        LibraryEvent::Problem(format!(
                            "Could not read the pending rename for {document_id}: {error}"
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
                    LibraryEvent::Problem(format!(
                        "Could not rename {old_key} in the bucket: {error:#}. \
                         It will be retried on the next sync."
                    )),
                );
            }
        }
        Command::Delete { keys } => {
            let bucket = core.bucket();
            for key in keys {
                if let Err(error) = sync::delete_object(&bucket, &core.db, &key, events).await {
                    emit(
                        events,
                        LibraryEvent::Problem(format!(
                            "Could not delete {key} from the bucket: {error:#}. \
                             It will be retried on the next sync."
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
        store: object_store::MemoryStore,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let library_dir = dir.path().join("library");
        let covers_dir = dir.path().join("covers");
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&covers_dir).unwrap();
        let store = object_store::MemoryStore::default();
        let config = BucketConfig {
            namespace: "test".into(),
            bucket: "books".into(),
            prefix: "pdfs".into(),
            access_key: "key".into(),
            secret_key: "secret".into(),
            auto_sync: false,
        };
        let library = Library::open_with_memory_bucket(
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
            fixture.library.core.db.deleted_objects().unwrap(),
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
                .deleted_objects()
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
            fixture.library.core.db.deleted_objects().unwrap(),
            vec!["pdfs/B.pdf".to_string(), "pdfs/a.pdf".to_string()]
        );

        fixture.library.sync_now().unwrap();
        assert!(fixture.store.keys().is_empty());
        assert_eq!(entry_count(&fixture.library), 0);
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

        let restarted = Library::open_with_memory_bucket(
            fixture.library.core.db.clone(),
            fixture.library.core.paths.clone(),
            fixture.store.clone(),
            fixture.library.core.bucket().config().clone(),
        );
        restarted.sync_now().unwrap();

        assert!(fixture.store.keys().is_empty());
        assert_eq!(entry_count(&restarted), 0);
        assert!(restarted.core.db.deleted_objects().unwrap().is_empty());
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
}
