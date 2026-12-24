//! Sync journal queries: bucket renames, deletions, and object metadata.

use super::documents::release_remote_key;
use super::{
    Db, Document, ObjectDeletionMarker, RemovedDocument, SyncRecord, document_from_row, now_unix,
};
use anyhow::Result;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use std::path::Path;

impl Db {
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
                        created_at, updated_at, last_opened_at, bucket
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
        let scope = document.bucket.clone().unwrap_or_default();
        for key in &keys {
            // Remember the etag this document last recorded for the object, so
            // the worker never deletes bytes someone else put under the key.
            let expected_etag: Option<String> = tx
                .query_row(
                    "SELECT etag FROM sync_state WHERE bucket = ?1 AND object_key = ?2",
                    params![scope, key],
                    |row| row.get(0),
                )
                .optional()?
                .filter(|etag: &String| !etag.is_empty());
            tx.execute(
                "INSERT INTO deleted_objects
                    (bucket, object_key, deleted_at, document_id, expected_etag)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(bucket, object_key) DO UPDATE SET
                    deleted_at = excluded.deleted_at,
                    document_id = excluded.document_id,
                    expected_etag = excluded.expected_etag",
                params![scope, key, now, document.id, expected_etag],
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
        scope: &str,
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
        release_remote_key(&tx, Some(new_key), Some(scope), id)?;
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
        tx.execute(
            "DELETE FROM sync_state WHERE bucket = ?1 AND object_key = ?2",
            params![scope, old_key],
        )?;
        tx.execute(
            "INSERT INTO sync_state (bucket, object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(bucket, object_key) DO UPDATE SET
                etag = excluded.etag,
                size_bytes = excluded.size_bytes,
                local_path = excluded.local_path,
                synced_at = excluded.synced_at",
            params![scope, new_key, etag, size_bytes as i64, local_path, now],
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
        scope: &str,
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
        release_remote_key(&tx, Some(object_key), Some(scope), id)?;
        let now = now_unix();
        tx.execute(
            "UPDATE documents SET remote_key = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, object_key, now],
        )?;
        tx.execute(
            "INSERT INTO sync_state (bucket, object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(bucket, object_key) DO UPDATE SET
                etag = excluded.etag,
                size_bytes = excluded.size_bytes,
                local_path = excluded.local_path,
                synced_at = excluded.synced_at",
            params![scope, object_key, etag, size_bytes as i64, local_path, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Finish a bucket deletion atomically: drop the retry marker and the sync
    /// record only after the remote object is gone.
    pub(crate) fn complete_object_deletion(&self, scope: &str, object_key: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM deleted_objects WHERE bucket = ?1 AND object_key = ?2",
            params![scope, object_key],
        )?;
        tx.execute(
            "DELETE FROM sync_state WHERE bucket = ?1 AND object_key = ?2",
            params![scope, object_key],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// What the deletion journal remembers about a queued deletion of
    /// `object_key` in one bucket, if that deletion is still queued.
    pub(crate) fn object_deletion_marker(
        &self,
        scope: &str,
        object_key: &str,
    ) -> Result<Option<ObjectDeletionMarker>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT document_id, expected_etag FROM deleted_objects
             WHERE bucket = ?1 AND object_key = ?2",
        )?;
        Ok(stmt
            .query_row(params![scope, object_key], |row| {
                Ok(ObjectDeletionMarker {
                    document_id: row.get(0)?,
                    expected_etag: row.get(1)?,
                })
            })
            .optional()?)
    }

    /// The live document bound to `key` in one bucket, ignoring `except_id`
    /// (the document whose deletion is being processed, when still present).
    pub(crate) fn remote_key_owner(
        &self,
        key: &str,
        scope: &str,
        except_id: Option<&str>,
    ) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at, bucket
             FROM documents
             WHERE remote_key = ?1 AND bucket = ?2 AND (?3 IS NULL OR id != ?3)
             LIMIT 1",
        )?;
        Ok(stmt
            .query_row(params![key, scope, except_id], document_from_row)
            .optional()?)
    }

    /// Settle a queued deletion without deleting its object.
    ///
    /// The retry marker is dropped so the next sync reconciles the key
    /// normally. When `owner` is given, a sync record that still points at a
    /// file no live document owns (the removed document's copy) is repointed
    /// at the live owner, keeping the record for the object that remains.
    pub(crate) fn retain_object(
        &self,
        scope: &str,
        object_key: &str,
        owner: Option<&Document>,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM deleted_objects WHERE bucket = ?1 AND object_key = ?2",
            params![scope, object_key],
        )?;
        if let Some(owner) = owner {
            let recorded_path: Option<Option<String>> = tx
                .query_row(
                    "SELECT local_path FROM sync_state WHERE bucket = ?1 AND object_key = ?2",
                    params![scope, object_key],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(recorded_path) = recorded_path {
                let recorded_is_live = match recorded_path.as_deref() {
                    Some(path) => {
                        tx.query_row(
                            "SELECT EXISTS (SELECT 1 FROM documents WHERE local_path = ?1)",
                            [path],
                            |row| row.get::<_, i64>(0),
                        )? != 0
                    }
                    None => false,
                };
                if !recorded_is_live {
                    tx.execute(
                        "UPDATE sync_state SET local_path = ?3
                         WHERE bucket = ?1 AND object_key = ?2",
                        params![scope, object_key, owner.local_path],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The recorded sync state for one object in a bucket scope.
    pub fn sync_record(&self, scope: &str, object_key: &str) -> Result<Option<SyncRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT s.object_key, s.etag, s.size_bytes, s.local_path, s.synced_at
             FROM sync_state s
             WHERE s.bucket = ?1 AND s.object_key = ?2
               AND EXISTS (SELECT 1 FROM documents d WHERE d.local_path = s.local_path)",
        )?;
        Ok(stmt
            .query_row(params![scope, object_key], |row| {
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

    /// Record that an object was downloaded and where it lives locally.
    pub fn record_sync(
        &self,
        scope: &str,
        object_key: &str,
        etag: &str,
        size_bytes: u64,
        local_path: &Path,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO sync_state (bucket, object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(bucket, object_key) DO UPDATE SET
                etag = excluded.etag,
                size_bytes = excluded.size_bytes,
                local_path = excluded.local_path,
                synced_at = excluded.synced_at",
            params![
                scope,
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
    pub fn deleted_objects(&self, scope: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT object_key FROM deleted_objects WHERE bucket = ?1
             ORDER BY deleted_at, object_key",
        )?;
        let keys = stmt
            .query_map([scope], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(keys)
    }

    /// Sync records and deletion markers that predate bucket scoping.
    pub(crate) fn unscoped_sync_keys(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT object_key FROM sync_state WHERE bucket = ''")?;
        let keys = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(keys)
    }

    pub(crate) fn unscoped_deleted_keys(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT object_key FROM deleted_objects WHERE bucket = ''")?;
        let keys = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(keys)
    }

    pub(crate) fn assign_sync_scope(&self, object_key: &str, scope: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let row: Option<(String, i64, Option<String>, i64)> = tx
            .query_row(
                "SELECT etag, size_bytes, local_path, synced_at FROM sync_state
                 WHERE bucket = '' AND object_key = ?1",
                [object_key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((etag, size_bytes, local_path, synced_at)) = row else {
            return Ok(());
        };
        tx.execute(
            "INSERT OR IGNORE INTO sync_state
                (bucket, object_key, etag, size_bytes, local_path, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![scope, object_key, etag, size_bytes, local_path, synced_at],
        )?;
        tx.execute(
            "DELETE FROM sync_state WHERE bucket = '' AND object_key = ?1",
            [object_key],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn assign_deleted_scope(&self, object_key: &str, scope: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let deleted_at: Option<i64> = tx
            .query_row(
                "SELECT deleted_at FROM deleted_objects WHERE bucket = '' AND object_key = ?1",
                [object_key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(deleted_at) = deleted_at else {
            return Ok(());
        };
        tx.execute(
            "INSERT OR IGNORE INTO deleted_objects (bucket, object_key, deleted_at)
             VALUES (?1, ?2, ?3)",
            params![scope, object_key, deleted_at],
        )?;
        tx.execute(
            "DELETE FROM deleted_objects WHERE bucket = '' AND object_key = ?1",
            [object_key],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Drop a document's queued bucket rename.
    pub fn clear_pending_rename(&self, document_id: &str) -> Result<()> {
        self.lock().execute(
            "DELETE FROM pending_renames WHERE document_id = ?1",
            [document_id],
        )?;
        Ok(())
    }

    /// A document's queued rename as `(old key, new key)`, if any.
    pub fn pending_rename(&self, document_id: &str) -> Result<Option<(String, String)>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1")?;
        Ok(stmt
            .query_row([document_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?)
    }

    /// Every unfinished rename in one bucket, oldest first, as
    /// `(document_id, old_key, new_key)`.
    pub fn pending_renames(&self, scope: &str) -> Result<Vec<(String, String, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.document_id, p.old_key, p.new_key
             FROM pending_renames p JOIN documents d ON d.id = p.document_id
             WHERE d.bucket = ?1
             ORDER BY p.rowid",
        )?;
        let rows = stmt
            .query_map([scope], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}
