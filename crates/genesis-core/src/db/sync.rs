//! Sync journal queries: bucket renames, deletions, and object metadata.

use super::*;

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
