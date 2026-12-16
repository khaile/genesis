use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

/// A PDF known to the app.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// Content hash, also used as the on-disk file stem.
    pub id: String,
    pub title: String,
    pub file_name: String,
    pub local_path: String,
    pub size_bytes: u64,
    pub page_count: Option<u32>,
    /// Object key in the Hugging Face bucket, when the file is synced.
    pub remote_key: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_opened_at: Option<i64>,
}

/// Where the reader left off in a document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadingState {
    pub page: u32,
    pub zoom: f32,
    pub updated_at: i64,
}

impl Default for ReadingState {
    fn default() -> Self {
        Self {
            page: 0,
            zoom: 1.0,
            updated_at: 0,
        }
    }
}

/// A document together with its reading progress, for the library list.
#[derive(Clone, Debug)]
pub struct LibraryEntry {
    pub document: Document,
    pub reading: ReadingState,
}

/// Bookkeeping for one object in the Hugging Face bucket.
#[derive(Clone, Debug)]
pub struct SyncRecord {
    pub object_key: String,
    pub etag: String,
    pub size_bytes: u64,
    pub local_path: Option<String>,
    pub synced_at: i64,
}

/// A page bookmarked by the reader.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub document_id: String,
    pub page: u32,
    pub label: Option<String>,
    pub created_at: i64,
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
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        last_opened_at: row.get(9)?,
    })
}

impl Db {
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
        migrate(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn list_library(&self) -> Result<Vec<LibraryEntry>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT d.id, d.title, d.file_name, d.local_path, d.size_bytes, d.page_count,
                    d.remote_key, d.created_at, d.updated_at, d.last_opened_at,
                    COALESCE(r.page, 0), COALESCE(r.zoom, 1.0), COALESCE(r.updated_at, 0)
             FROM documents d
             LEFT JOIN reading_state r ON r.document_id = d.id
             ORDER BY COALESCE(d.last_opened_at, 0) DESC, d.title COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(LibraryEntry {
                document: document_from_row(row)?,
                reading: ReadingState {
                    page: row.get::<_, i64>(10)?.max(0) as u32,
                    zoom: row.get(11)?,
                    updated_at: row.get(12)?,
                },
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_document(&self, id: &str) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at
             FROM documents WHERE id = ?1",
        )?;
        Ok(stmt.query_row([id], document_from_row).optional()?)
    }

    pub fn find_document_by_remote_key(&self, key: &str) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at
             FROM documents WHERE remote_key = ?1",
        )?;
        Ok(stmt.query_row([key], document_from_row).optional()?)
    }

    /// Insert a document, or refresh the metadata of an existing one while
    /// preserving its last-opened timestamp.
    pub fn upsert_document(&self, doc: &Document) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO documents
                (id, title, file_name, local_path, size_bytes, page_count, remote_key,
                 created_at, updated_at, last_opened_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                file_name = excluded.file_name,
                local_path = excluded.local_path,
                size_bytes = excluded.size_bytes,
                page_count = COALESCE(excluded.page_count, documents.page_count),
                remote_key = COALESCE(excluded.remote_key, documents.remote_key),
                updated_at = excluded.updated_at",
            params![
                doc.id,
                doc.title,
                doc.file_name,
                doc.local_path,
                doc.size_bytes as i64,
                doc.page_count.map(|p| p as i64),
                doc.remote_key,
                doc.created_at,
                doc.updated_at,
                doc.last_opened_at,
            ],
        )?;
        Ok(())
    }

    pub fn set_page_count(&self, id: &str, page_count: u32) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET page_count = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, page_count as i64, now_unix()],
        )?;
        Ok(())
    }

    pub fn set_remote_key(&self, id: &str, remote_key: Option<&str>) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET remote_key = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, remote_key, now_unix()],
        )?;
        Ok(())
    }

    pub fn touch_opened(&self, id: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET last_opened_at = ?2 WHERE id = ?1",
            params![id, now_unix()],
        )?;
        Ok(())
    }

    /// Rename a document and, when it is synced, record the bucket move in the
    /// same transaction. A crash either leaves both changes or neither.
    ///
    /// The move's source comes from the document row at commit time, so a
    /// bucket rename that finished concurrently cannot leave a stale source.
    /// Asking for the key the document already has while a move is in flight
    /// records the move back, so the newest name always wins.
    pub(crate) fn rename_document_and_queue(
        &self,
        id: &str,
        title: &str,
        file_name: &str,
        desired_key: Option<&str>,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let remote_key: Option<String> = tx.query_row(
            "SELECT remote_key FROM documents WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        let in_flight: Option<(String, String)> = tx
            .query_row(
                "SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let pending = match (remote_key.as_deref(), desired_key) {
            (Some(current), Some(desired)) if current != desired => {
                Some((current.to_string(), desired.to_string()))
            }
            (Some(current), Some(desired)) => in_flight
                .filter(|(old_key, new_key)| old_key == current && new_key != desired)
                .map(|(_, new_key)| (new_key, desired.to_string())),
            _ => None,
        };

        tx.execute(
            "UPDATE documents SET title = ?2, file_name = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, title, file_name, now_unix()],
        )?;
        tx.execute("DELETE FROM pending_renames WHERE document_id = ?1", [id])?;
        if let Some((old_key, new_key)) = pending {
            tx.execute(
                "INSERT INTO pending_renames (document_id, old_key, new_key)
                 VALUES (?1, ?2, ?3)",
                params![id, old_key, new_key],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove a document and mark every bucket key it may occupy as deleted in
    /// the same transaction. The caller deletes local files and requests the
    /// remote deletions after the commit; a crash leaves retryable markers.
    pub(crate) fn remove_document_and_mark_deleted(
        &self,
        id: &str,
    ) -> Result<Option<RemovedDocument>> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let document = tx
            .query_row(
                "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                        created_at, updated_at, last_opened_at
                 FROM documents WHERE id = ?1",
                [id],
                document_from_row,
            )
            .optional()?;
        let Some(document) = document else {
            return Ok(None);
        };

        let mut keys: Vec<String> = document.remote_key.clone().into_iter().collect();
        let pending = tx
            .query_row(
                "SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((old_key, new_key)) = pending {
            keys.push(old_key);
            keys.push(new_key);
        }
        keys.sort();
        keys.dedup();

        let now = now_unix();
        for key in &keys {
            tx.execute(
                "INSERT INTO deleted_objects (object_key, deleted_at) VALUES (?1, ?2)
                 ON CONFLICT(object_key) DO UPDATE SET deleted_at = excluded.deleted_at",
                params![key, now],
            )?;
        }
        tx.execute("DELETE FROM documents WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(Some(RemovedDocument { document, keys }))
    }

    /// Finish a bucket rename atomically: point the document at its new key,
    /// move the sync record, and settle the pending rename together.
    ///
    /// If the user asked for a different name while the bucket move was in
    /// flight, keep that newer target and make `new_key` its source so the next
    /// attempt moves from the object that now exists.
    pub(crate) fn finish_rename(
        &self,
        id: &str,
        old_key: &str,
        new_key: &str,
        etag: &str,
        size_bytes: u64,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let local_path: String = tx.query_row(
            "SELECT local_path FROM documents WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        let pending = tx
            .query_row(
                "SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let now = now_unix();
        tx.execute(
            "UPDATE documents SET remote_key = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, new_key, now],
        )?;
        tx.execute("DELETE FROM sync_state WHERE object_key = ?1", [old_key])?;
        tx.execute(
            "INSERT INTO sync_state (object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(object_key) DO UPDATE SET
                etag = excluded.etag,
                size_bytes = excluded.size_bytes,
                local_path = excluded.local_path,
                synced_at = excluded.synced_at",
            params![new_key, etag, size_bytes as i64, local_path, now],
        )?;
        match pending {
            Some((pending_old, pending_new)) if pending_old == old_key => {
                if pending_new == new_key {
                    tx.execute("DELETE FROM pending_renames WHERE document_id = ?1", [id])?;
                } else {
                    tx.execute(
                        "UPDATE pending_renames SET old_key = ?2 WHERE document_id = ?1",
                        params![id, new_key],
                    )?;
                }
            }
            Some(_) => {
                // The journal changed to an unrelated source. Leave it for the
                // next sync rather than guessing which move is authoritative.
            }
            None => {}
        }
        tx.commit()?;
        Ok(())
    }

    /// Point a document at an uploaded object and record its sync metadata in
    /// one transaction.
    pub(crate) fn record_upload(
        &self,
        id: &str,
        object_key: &str,
        etag: &str,
        size_bytes: u64,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let local_path: String = tx.query_row(
            "SELECT local_path FROM documents WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        let now = now_unix();
        tx.execute(
            "UPDATE documents SET remote_key = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, object_key, now],
        )?;
        tx.execute(
            "INSERT INTO sync_state (object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(object_key) DO UPDATE SET
                etag = excluded.etag,
                size_bytes = excluded.size_bytes,
                local_path = excluded.local_path,
                synced_at = excluded.synced_at",
            params![object_key, etag, size_bytes as i64, local_path, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Finish a bucket deletion atomically: drop the retry marker and the sync
    /// record only after the remote object is gone.
    pub(crate) fn complete_object_deletion(&self, object_key: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM deleted_objects WHERE object_key = ?1",
            [object_key],
        )?;
        tx.execute("DELETE FROM sync_state WHERE object_key = ?1", [object_key])?;
        tx.commit()?;
        Ok(())
    }

    pub fn reading_state(&self, id: &str) -> Result<ReadingState> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT page, zoom, updated_at FROM reading_state WHERE document_id = ?1")?;
        Ok(stmt
            .query_row([id], |row| {
                Ok(ReadingState {
                    page: row.get::<_, i64>(0)?.max(0) as u32,
                    zoom: row.get(1)?,
                    updated_at: row.get(2)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_reading_state(&self, id: &str, page: u32, zoom: f32) -> Result<()> {
        let now = now_unix();
        self.lock().execute(
            "INSERT INTO reading_state (document_id, page, zoom, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(document_id) DO UPDATE SET
                page = excluded.page,
                zoom = excluded.zoom,
                updated_at = excluded.updated_at",
            params![id, page as i64, zoom, now],
        )?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        Ok(stmt.query_row([key], |row| row.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn bookmarks(&self, document_id: &str) -> Result<Vec<Bookmark>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT document_id, page, label, created_at
             FROM bookmarks WHERE document_id = ?1 ORDER BY page ASC",
        )?;
        let rows = stmt.query_map([document_id], |row| {
            Ok(Bookmark {
                document_id: row.get(0)?,
                page: row.get::<_, i64>(1)?.max(0) as u32,
                label: row.get(2)?,
                created_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn is_bookmarked(&self, document_id: &str, page: u32) -> Result<bool> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM bookmarks WHERE document_id = ?1 AND page = ?2",
            params![document_id, page as i64],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Add or remove a bookmark on a page. Returns `true` if it was added.
    pub fn toggle_bookmark(&self, document_id: &str, page: u32) -> Result<bool> {
        let conn = self.lock();
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bookmarks WHERE document_id = ?1 AND page = ?2)",
            params![document_id, page as i64],
            |row| row.get(0),
        )?;
        if exists {
            conn.execute(
                "DELETE FROM bookmarks WHERE document_id = ?1 AND page = ?2",
                params![document_id, page as i64],
            )?;
            Ok(false)
        } else {
            conn.execute(
                "INSERT INTO bookmarks (document_id, page, label, created_at)
                 VALUES (?1, ?2, NULL, ?3)",
                params![document_id, page as i64, now_unix()],
            )?;
            Ok(true)
        }
    }

    pub fn remove_bookmark(&self, document_id: &str, page: u32) -> Result<()> {
        self.lock().execute(
            "DELETE FROM bookmarks WHERE document_id = ?1 AND page = ?2",
            params![document_id, page as i64],
        )?;
        Ok(())
    }

    pub fn sync_record(&self, object_key: &str) -> Result<Option<SyncRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT object_key, etag, size_bytes, local_path, synced_at
             FROM sync_state WHERE object_key = ?1",
        )?;
        Ok(stmt
            .query_row([object_key], |row| {
                Ok(SyncRecord {
                    object_key: row.get(0)?,
                    etag: row.get(1)?,
                    size_bytes: row.get::<_, i64>(2)? as u64,
                    local_path: row.get(3)?,
                    synced_at: row.get(4)?,
                })
            })
            .optional()?)
    }

    pub fn record_sync(
        &self,
        object_key: &str,
        etag: &str,
        size_bytes: u64,
        local_path: &Path,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO sync_state (object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(object_key) DO UPDATE SET
                etag = excluded.etag,
                size_bytes = excluded.size_bytes,
                local_path = excluded.local_path,
                synced_at = excluded.synced_at",
            params![
                object_key,
                etag,
                size_bytes as i64,
                local_path.to_string_lossy(),
                now_unix()
            ],
        )?;
        Ok(())
    }

    /// Objects deleted locally whose bucket deletion has not completed yet.
    pub fn deleted_objects(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT object_key FROM deleted_objects ORDER BY deleted_at, object_key")?;
        let keys = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(keys)
    }

    pub fn clear_pending_rename(&self, document_id: &str) -> Result<()> {
        self.lock().execute(
            "DELETE FROM pending_renames WHERE document_id = ?1",
            [document_id],
        )?;
        Ok(())
    }

    pub fn pending_rename(&self, document_id: &str) -> Result<Option<(String, String)>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1")?;
        Ok(stmt
            .query_row([document_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?)
    }

    /// Every unfinished rename, oldest first, as `(document_id, old_key, new_key)`.
    pub fn pending_renames(&self) -> Result<Vec<(String, String, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.document_id, p.old_key, p.new_key
             FROM pending_renames p JOIN documents d ON d.id = p.document_id
             ORDER BY p.rowid",
        )?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS documents (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                file_name TEXT NOT NULL,
                local_path TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                page_count INTEGER,
                remote_key TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                last_opened_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS documents_last_opened
                ON documents (last_opened_at DESC);
            CREATE INDEX IF NOT EXISTS documents_remote_key
                ON documents (remote_key);

            CREATE TABLE IF NOT EXISTS reading_state (
                document_id TEXT PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
                page INTEGER NOT NULL DEFAULT 0,
                zoom REAL NOT NULL DEFAULT 1.0,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sync_state (
                object_key TEXT PRIMARY KEY,
                etag TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                local_path TEXT,
                synced_at INTEGER NOT NULL
            );

            PRAGMA user_version = 1;",
        )?;
        tx.commit()?;
    }
    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS bookmarks (
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                page INTEGER NOT NULL,
                label TEXT,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (document_id, page)
            );
            CREATE INDEX IF NOT EXISTS bookmarks_document
                ON bookmarks (document_id, page);
            PRAGMA user_version = 2;",
        )?;
        tx.commit()?;
    }
    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS deleted_objects (
                object_key TEXT PRIMARY KEY,
                deleted_at INTEGER NOT NULL
            );
            PRAGMA user_version = 3;",
        )?;
        tx.commit()?;
    }
    if version < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS pending_renames (
                document_id TEXT PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
                old_key TEXT NOT NULL,
                new_key TEXT NOT NULL
            );
            PRAGMA user_version = 4;",
        )?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_document(id: &str) -> Document {
        Document {
            id: id.to_string(),
            title: "Sample".to_string(),
            file_name: "sample.pdf".to_string(),
            local_path: format!("/tmp/{id}.pdf"),
            size_bytes: 1234,
            page_count: Some(10),
            remote_key: None,
            created_at: 1,
            updated_at: 1,
            last_opened_at: None,
        }
    }

    #[test]
    fn documents_and_reading_positions_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let doc = sample_document("abc");
        db.upsert_document(&doc).unwrap();
        assert_eq!(db.get_document("abc").unwrap(), Some(doc));

        db.save_reading_state("abc", 7, 1.5).unwrap();
        let state = db.reading_state("abc").unwrap();
        assert_eq!(state.page, 7);
        assert_eq!(state.zoom, 1.5);

        db.touch_opened("abc").unwrap();
        let library = db.list_library().unwrap();
        assert_eq!(library.len(), 1);
        assert_eq!(library[0].reading.page, 7);
        assert!(library[0].document.last_opened_at.is_some());
    }

    #[test]
    fn settings_and_sync_state_round_trip() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.setting("bucket").unwrap(), None);
        db.set_setting("bucket", "user/books").unwrap();
        assert_eq!(db.setting("bucket").unwrap().as_deref(), Some("user/books"));

        db.record_sync("books/a.pdf", "etag-1", 42, Path::new("/tmp/a.pdf"))
            .unwrap();
        let record = db.sync_record("books/a.pdf").unwrap().unwrap();
        assert_eq!(record.etag, "etag-1");
        assert_eq!(record.size_bytes, 42);
    }

    #[test]
    fn deleted_objects_persist_until_cleared() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.deleted_objects().unwrap().is_empty());

        let mut document = sample_document("abc");
        document.remote_key = Some("books/a.pdf".to_string());
        db.upsert_document(&document).unwrap();
        let removed = db.remove_document_and_mark_deleted("abc").unwrap().unwrap();
        assert_eq!(removed.keys, vec!["books/a.pdf".to_string()]);
        assert_eq!(
            db.deleted_objects().unwrap(),
            vec!["books/a.pdf".to_string()]
        );

        db.complete_object_deletion("books/a.pdf").unwrap();
        assert!(db.deleted_objects().unwrap().is_empty());
    }

    #[test]
    fn renaming_updates_the_document_and_tracks_the_bucket_move() {
        let db = Db::open_in_memory().unwrap();
        let mut document = sample_document("abc");
        document.remote_key = Some("pdfs/old.pdf".to_string());
        db.upsert_document(&document).unwrap();

        db.rename_document_and_queue(
            "abc",
            "New title",
            "New title.pdf",
            Some("pdfs/New title.pdf"),
        )
        .unwrap();
        let document = db.get_document("abc").unwrap().unwrap();
        assert_eq!(document.title, "New title");
        assert_eq!(document.file_name, "New title.pdf");
        assert_eq!(
            db.pending_rename("abc").unwrap(),
            Some(("pdfs/old.pdf".to_string(), "pdfs/New title.pdf".to_string()))
        );
        assert_eq!(db.pending_renames().unwrap().len(), 1);

        db.clear_pending_rename("abc").unwrap();
        assert!(db.pending_rename("abc").unwrap().is_none());

        db.rename_document_and_queue("abc", "New title", "New title.pdf", Some("pdfs/new.pdf"))
            .unwrap();
        db.remove_document_and_mark_deleted("abc").unwrap();
        assert!(db.pending_renames().unwrap().is_empty());
    }

    #[test]
    fn a_newer_rename_target_survives_an_in_flight_bucket_move() {
        let db = Db::open_in_memory().unwrap();
        let mut document = sample_document("abc");
        document.remote_key = Some("pdfs/a.pdf".to_string());
        db.upsert_document(&document).unwrap();

        db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
            .unwrap();
        // The user asks for another name while the first move is in flight.
        db.rename_document_and_queue("abc", "C", "C.pdf", Some("pdfs/C.pdf"))
            .unwrap();

        db.finish_rename("abc", "pdfs/a.pdf", "pdfs/B.pdf", "etag", 99)
            .unwrap();

        let document = db.get_document("abc").unwrap().unwrap();
        assert_eq!(document.remote_key.as_deref(), Some("pdfs/B.pdf"));
        assert_eq!(
            db.pending_rename("abc").unwrap(),
            Some(("pdfs/B.pdf".to_string(), "pdfs/C.pdf".to_string())),
            "the newer target continues from the object that now exists"
        );
    }

    #[test]
    fn renaming_back_records_the_return_trip() {
        let db = Db::open_in_memory().unwrap();
        let mut document = sample_document("abc");
        document.title = "A".to_string();
        document.file_name = "A.pdf".to_string();
        document.remote_key = Some("pdfs/A.pdf".to_string());
        db.upsert_document(&document).unwrap();

        db.rename_document_and_queue("abc", "B", "B.pdf", Some("pdfs/B.pdf"))
            .unwrap();
        db.rename_document_and_queue("abc", "A", "A.pdf", Some("pdfs/A.pdf"))
            .unwrap();

        assert_eq!(
            db.pending_rename("abc").unwrap(),
            Some(("pdfs/B.pdf".to_string(), "pdfs/A.pdf".to_string())),
            "the move back starts from the key the in-flight move will produce"
        );
    }

    #[test]
    fn bookmarks_toggle_and_cascade() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_document(&sample_document("abc")).unwrap();

        assert!(db.bookmarks("abc").unwrap().is_empty());
        assert!(db.toggle_bookmark("abc", 3).unwrap());
        assert!(db.is_bookmarked("abc", 3).unwrap());
        assert!(!db.toggle_bookmark("abc", 3).unwrap());
        assert!(!db.is_bookmarked("abc", 3).unwrap());

        assert!(db.toggle_bookmark("abc", 7).unwrap());
        assert_eq!(db.bookmarks("abc").unwrap().len(), 1);
        db.remove_document_and_mark_deleted("abc").unwrap();
        assert!(db.bookmarks("abc").unwrap().is_empty());
    }

    #[test]
    fn deleting_a_document_cascades_to_reading_state() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_document(&sample_document("abc")).unwrap();
        db.save_reading_state("abc", 2, 1.0).unwrap();
        db.remove_document_and_mark_deleted("abc").unwrap();
        assert_eq!(db.reading_state("abc").unwrap().page, 0);
    }
}
