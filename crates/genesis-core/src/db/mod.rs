//! SQLite storage for the library, preferences, and sync journal.

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, TransactionBehavior};

pub use categories::default_category_hue;
pub(crate) use documents::set_setting_on;
pub use genesis_types::{
    AnnotationStyle, Bookmark, Document, Highlight, HighlightColor, LibraryEntry, ReadingState,
    ranges_cover,
};
pub use highlights::HighlightChange;

/// Bookkeeping for one object in the Hugging Face bucket.
#[derive(Clone, Debug)]
pub struct SyncRecord {
    /// Bucket object key.
    pub object_key: String,
    /// Object etag at sync time, for change detection.
    pub etag: String,
    /// Object size in bytes.
    pub size_bytes: u64,
    /// Local file the object was synced to, when downloaded.
    pub local_path: Option<String>,
    /// When the sync was recorded, as a Unix timestamp.
    pub synced_at: i64,
}

/// A document that was removed from the database, together with every bucket
/// key that must be deleted for it.
#[derive(Clone, Debug)]
pub(crate) struct RemovedDocument {
    pub document: Document,
    pub keys: Vec<String>,
}

/// SQLite-backed application state.
///
/// The connection is guarded by a mutex so background workers (imports, bucket
/// sync) and the UI can share one handle.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

/// Current time as a Unix timestamp (seconds).
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Column order shared by every query that builds a [`Document`].
fn document_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Document> {
    Ok(Document {
        id: row.get(0)?,
        title: row.get(1)?,
        file_name: row.get(2)?,
        local_path: row.get(3)?,
        size_bytes: row.get::<_, i64>(4)? as u64,
        page_count: row.get::<_, Option<i64>>(5)?.map(|n| n.max(0) as u32),
        remote_key: row.get(6)?,
        bucket: row.get(10)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        last_opened_at: row.get(9)?,
    })
}

impl Db {
    /// Open the database at `path`, creating parent directories and applying
    /// migrations as needed.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("opening database {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Self::from_connection(conn)
    }

    /// Open a private in-memory database, for tests and short-lived tools.
    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        schema::migrate(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Run `write` inside one SQLite transaction on the shared connection.
    ///
    /// The transaction begins with `BEGIN IMMEDIATE`, taking SQLite's write
    /// lock before the first statement runs, and commits only when `write`
    /// returns `Ok`. Any error — from `write`, from a statement inside it, or
    /// from the `COMMIT` itself — rolls the whole transaction back, so readers
    /// never observe a partial set of the writes.
    pub(crate) fn transaction<T>(&self, write: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = write(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A poisoned lock means a previous holder panicked mid-operation; the
        // connection state can't be trusted, so fail loudly instead of
        // reaching into the guard.
        self.conn
            .lock()
            .expect("database lock poisoned by a panicked operation")
    }
}

mod bookmarks;
mod categories;
mod documents;
mod highlights;
mod schema;
mod sync;

#[cfg(test)]
mod tests;
