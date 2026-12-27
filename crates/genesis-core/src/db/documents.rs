//! Document, reading-state, and settings queries.

use super::sync::bind_pending_rename;
use super::{Db, document_from_row, now_unix};
use anyhow::Result;
use genesis_types::{Document, LibraryEntry, ReadingState};
use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use std::path::Path;

impl Db {
    /// Library entries, newest activity first. `scope` limits the list to one
    /// bucket: documents that live there, plus documents whose file is also
    /// present there through a sync record (the same PDF can be in several
    /// buckets, but the library keeps one row per content). `None` returns
    /// every document.
    pub fn list_library(&self, scope: Option<&str>) -> Result<Vec<LibraryEntry>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT d.id, d.title, d.file_name, d.local_path, d.size_bytes, d.page_count,
                    d.remote_key, d.created_at, d.updated_at, d.last_opened_at, d.bucket,
                    COALESCE(r.page, 0), COALESCE(r.zoom, 1.0), COALESCE(r.updated_at, 0)
             FROM documents d
             LEFT JOIN reading_state r ON r.document_id = d.id
             WHERE ?1 IS NULL
                OR d.bucket = ?1
                OR EXISTS (
                    SELECT 1 FROM sync_state s
                    WHERE s.bucket = ?1 AND s.local_path = d.local_path
                )
             ORDER BY COALESCE(d.last_opened_at, 0) DESC, d.title COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([scope], |row| {
            Ok(LibraryEntry {
                document: document_from_row(row)?,
                reading: ReadingState {
                    page: row.get::<_, i64>(11)?.max(0) as u32,
                    zoom: row.get(12)?,
                    updated_at: row.get(13)?,
                },
                categories: Vec::new(),
            })
        })?;
        let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut categories = super::categories::categories_by_document(&conn)?;
        for entry in &mut entries {
            entry.categories = categories.remove(&entry.document.id).unwrap_or_default();
        }
        Ok(entries)
    }

    /// Fetch one document by id.
    pub fn get_document(&self, id: &str) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at, bucket
             FROM documents WHERE id = ?1",
        )?;
        Ok(stmt.query_row([id], document_from_row).optional()?)
    }

    /// The document holding `key` in one bucket. Keys are only unique inside a
    /// bucket, so the scope is part of the lookup.
    pub fn find_document_by_remote_key(&self, key: &str, scope: &str) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at, bucket
             FROM documents WHERE remote_key = ?1 AND bucket = ?2",
        )?;
        Ok(stmt
            .query_row(params![key, scope], document_from_row)
            .optional()?)
    }

    /// Insert a document, or refresh the metadata of an existing one while
    /// preserving its last-opened timestamp.
    ///
    /// When the row carries a bucket key, any other live document in that
    /// bucket gives the key up in the same transaction. The bytes just
    /// registered are the object at that key; the previous owner keeps its
    /// file and is uploaded again under a free name. `documents_bucket_remote_key`
    /// makes sharing the key impossible.
    pub fn upsert_document(&self, doc: &Document) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        release_remote_key(
            &tx,
            doc.remote_key.as_deref(),
            doc.bucket.as_deref(),
            &doc.id,
        )?;
        tx.execute(
            "INSERT INTO documents
                (id, title, file_name, local_path, size_bytes, page_count, remote_key,
                 created_at, updated_at, last_opened_at, bucket)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                file_name = excluded.file_name,
                local_path = excluded.local_path,
                size_bytes = excluded.size_bytes,
                page_count = COALESCE(excluded.page_count, documents.page_count),
                remote_key = COALESCE(excluded.remote_key, documents.remote_key),
                bucket = COALESCE(excluded.bucket, documents.bucket),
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
                doc.bucket,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Register an object downloaded from a bucket unless the user removed
    /// that key while its download was in flight. The marker check and row
    /// insert/update share a transaction with removal's marker and row delete.
    pub(crate) fn register_remote_document(
        &self,
        document: &Document,
        scope: &str,
        object_key: &str,
    ) -> Result<Option<Document>> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let deleted: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM deleted_objects WHERE bucket = ?1 AND object_key = ?2
             )",
            params![scope, object_key],
            |row| row.get(0),
        )?;
        if deleted {
            return Ok(None);
        }

        let existing = tx
            .query_row(
                "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                        created_at, updated_at, last_opened_at, bucket
                 FROM documents WHERE id = ?1",
                [&document.id],
                document_from_row,
            )
            .optional()?;
        let registered = if let Some(mut existing) = existing {
            let updated_at = now_unix();
            if existing.remote_key.is_none() {
                release_remote_key(&tx, Some(object_key), Some(scope), &document.id)?;
                tx.execute(
                    "UPDATE documents SET remote_key = ?2, bucket = ?3, updated_at = ?4
                     WHERE id = ?1",
                    params![document.id, object_key, scope, updated_at],
                )?;
                existing.remote_key = Some(object_key.to_string());
                existing.bucket = Some(scope.to_string());
                existing.updated_at = updated_at;
            }
            if !Path::new(&existing.local_path).exists() {
                tx.execute(
                    "UPDATE documents SET local_path = ?2, updated_at = ?3 WHERE id = ?1",
                    params![document.id, document.local_path, updated_at],
                )?;
                existing.local_path = document.local_path.clone();
                existing.updated_at = updated_at;
            }
            // A rename recorded before the document had any bucket object must
            // follow the key that registration just gave it.
            if let Some(key) = existing.remote_key.as_deref() {
                bind_pending_rename(&tx, &existing.id, key)?;
            }
            existing
        } else {
            release_remote_key(
                &tx,
                document.remote_key.as_deref(),
                document.bucket.as_deref(),
                &document.id,
            )?;
            tx.execute(
                "INSERT INTO documents
                    (id, title, file_name, local_path, size_bytes, page_count, remote_key,
                     created_at, updated_at, last_opened_at, bucket)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    document.id,
                    document.title,
                    document.file_name,
                    document.local_path,
                    document.size_bytes as i64,
                    document.page_count.map(|page| page as i64),
                    document.remote_key,
                    document.created_at,
                    document.updated_at,
                    document.last_opened_at,
                    document.bucket,
                ],
            )?;
            document.clone()
        };
        tx.commit()?;
        Ok(Some(registered))
    }

    /// Record a document's page count.
    pub fn set_page_count(&self, id: &str, page_count: u32) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET page_count = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, page_count as i64, now_unix()],
        )?;
        Ok(())
    }

    /// Record a document's bucket key (and owning bucket), or clear them.
    ///
    /// Assigning a key detaches it from any other document in the same bucket
    /// first, so a download of replaced bytes cannot bind the key twice.
    pub fn set_remote_key(
        &self,
        id: &str,
        remote_key: Option<&str>,
        bucket: Option<&str>,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        release_remote_key(&tx, remote_key, bucket, id)?;
        tx.execute(
            "UPDATE documents SET remote_key = ?2, bucket = COALESCE(?3, bucket), updated_at = ?4
             WHERE id = ?1",
            params![id, remote_key, bucket, now_unix()],
        )?;
        // A rename recorded before the document had an object becomes a move
        // from the key assigned here.
        if let Some(key) = remote_key {
            bind_pending_rename(&tx, id, key)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Point a document at a local file that exists again (for example after
    /// the old copy was removed but the same PDF is still on a mount).
    pub fn set_local_path(&self, id: &str, local_path: &Path) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET local_path = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, local_path.to_string_lossy(), now_unix()],
        )?;
        Ok(())
    }

    /// Documents that predate bucket scoping, so they can be assigned once.
    pub(crate) fn documents_without_bucket(&self) -> Result<Vec<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at, bucket
             FROM documents WHERE bucket IS NULL",
        )?;
        let rows = stmt.query_map([], document_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn set_document_bucket(&self, id: &str, scope: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET bucket = ?2 WHERE id = ?1 AND bucket IS NULL",
            params![id, scope],
        )?;
        Ok(())
    }

    /// Stamp a document as opened now.
    pub fn touch_opened(&self, id: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET last_opened_at = ?2 WHERE id = ?1",
            params![id, now_unix()],
        )?;
        Ok(())
    }

    /// Saved reading progress, defaulting to the first page at fit zoom.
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

    /// Save a document's reading progress.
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

    /// Read one settings value by key.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        Ok(stmt.query_row([key], |row| row.get(0)).optional()?)
    }

    /// Write one settings value by key.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        set_setting_on(&self.lock(), key, value)
    }
}

/// Write one settings value on `conn`: the live connection or a transaction
/// open on it. Shared by [`Db::set_setting`] and atomic preference batches.
pub(crate) fn set_setting_on(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Give `remote_key` up from every document in `bucket` except `except_id`.
///
/// A missing key or bucket is not an identity: unsynced documents share a
/// NULL key, and a key with no bucket is not scoped. Callers that assign a
/// real key do so in the same transaction as this update.
pub(super) fn release_remote_key(
    tx: &rusqlite::Transaction<'_>,
    remote_key: Option<&str>,
    bucket: Option<&str>,
    except_id: &str,
) -> Result<()> {
    let (Some(key), Some(bucket)) = (remote_key, bucket) else {
        return Ok(());
    };
    tx.execute(
        "UPDATE documents SET remote_key = NULL, updated_at = ?3
         WHERE remote_key = ?1 AND bucket = ?2 AND id != ?4",
        params![key, bucket, now_unix(), except_id],
    )?;
    Ok(())
}
