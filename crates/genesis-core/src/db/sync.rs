//! Sync journal queries: bucket renames, deletions, and object metadata.

use super::documents::release_remote_key;
use super::{Db, RemovedDocument, SyncRecord, document_from_row, now_unix};
use anyhow::Result;
use rusqlite::Connection;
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
    ///
    /// A document whose first upload has not recorded a key yet has no source
    /// object. Its rename still journals the wanted key with an empty source;
    /// whichever upload (or registration) records the key later binds the
    /// entry to the object it wrote, or drops it if the object already carries
    /// the wanted name.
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
            // No object exists yet: remember the wanted name until the first
            // upload records which key it actually wrote.
            (None, Some(desired)) => Some((String::new(), desired.to_string())),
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
    ///
    /// Keys the row does not name yet are included too: a pending rename's
    /// source and target, the key an in-flight upload is writing, and every
    /// object a sync record maps to the document's local file. One document is
    /// identified by its content, so a copy another device uploaded under a
    /// different name is one of its objects; leaving that copy behind would
    /// re-import the removed document on the next sync. A key another live
    /// document owns (a pending rename can name one, and so can an object
    /// replaced since it was recorded) is not this document's, so it is left
    /// alone.
    ///
    /// The returned keys are the ones in the document's own bucket, which the
    /// caller can ask the bucket worker to delete now. Markers in other
    /// buckets stay queued for the next sync of those buckets.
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

        let now = now_unix();
        let scope = document.bucket.clone().unwrap_or_default();
        // Every (bucket scope, object key) that must not survive the removal.
        let mut targets: Vec<(String, String)> = Vec::new();
        if let Some(key) = document.remote_key.clone() {
            targets.push((scope.clone(), key));
        }
        let pending = tx
            .query_row(
                "SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((old_key, new_key)) = pending {
            // An empty source is a rename recorded before the document had an
            // object. Neither key names bytes of ours yet (the wanted key may
            // even belong to another document), so only an in-flight upload
            // can have a key to tombstone.
            if !old_key.is_empty() {
                targets.push((scope.clone(), old_key));
                targets.push((scope.clone(), new_key));
            }
        }
        let pending_upload = tx
            .query_row(
                "SELECT bucket, object_key FROM pending_uploads WHERE document_id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((upload_bucket, object_key)) = pending_upload {
            let upload_bucket = if upload_bucket.is_empty() {
                scope.clone()
            } else {
                upload_bucket
            };
            targets.push((upload_bucket, object_key));
        }
        // A document's bytes can sit in several bucket objects: a device that
        // imported the same PDF under its own name uploaded a second copy, and
        // syncing it records one object per copy against the same local file.
        // The same file can also be synced to another bucket. Tombstone every
        // such object, or the next sync re-imports the removed document from
        // the copy that is still there.
        let mut alias_query =
            tx.prepare("SELECT bucket, object_key FROM sync_state WHERE local_path = ?1")?;
        let aliases = alias_query
            .query_map([document.local_path.as_str()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(alias_query);
        targets.extend(aliases);
        targets.sort();
        targets.dedup();

        // A pending rename can name a key another live document already owns.
        // That object is not this document's, so deleting it would leave the
        // survivor pointing at nothing. The row being removed is still present
        // and is excluded by id, so its own remote key is still tombstoned.
        let mut keys = Vec::with_capacity(targets.len());
        for (bucket, key) in targets {
            let taken = tx
                .query_row(
                    "SELECT 1 FROM documents
                     WHERE remote_key = ?1 AND bucket = ?2 AND id != ?3
                     LIMIT 1",
                    params![key, bucket, id],
                    |_| Ok(1i32),
                )
                .optional()?;
            if taken.is_some() {
                continue;
            }
            tombstone_object(&tx, &bucket, &key, now)?;
            if bucket == scope {
                keys.push(key);
            }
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
        // The move put this document's object at `new_key`. A deletion marker
        // still naming a key that was only a rename target (or whose object is
        // gone) must not delete the moved object on its next retry.
        clear_deletion_marker(&tx, scope, new_key)?;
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

    /// Settle a rename whose source object vanished and whose target does not
    /// hold this document's object: drop the journal entry, release the
    /// document's stale bucket key, and forget the source's sync record, all
    /// in one transaction. The document keeps its local file, so the next
    /// sync uploads it under its new name instead of excluding it forever.
    ///
    /// Every change is conditioned on the state the caller observed: a move
    /// queued in the meantime, or a key another operation already changed, is
    /// left untouched.
    pub(crate) fn abandon_missing_rename(
        &self,
        id: &str,
        scope: &str,
        old_key: &str,
        new_key: &str,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE documents SET remote_key = NULL, updated_at = ?4
             WHERE id = ?1 AND remote_key = ?2 AND bucket = ?3",
            params![id, old_key, scope, now_unix()],
        )?;
        tx.execute(
            "DELETE FROM pending_renames
             WHERE document_id = ?1 AND old_key = ?2 AND new_key = ?3",
            params![id, old_key, new_key],
        )?;
        tx.execute(
            "DELETE FROM sync_state WHERE bucket = ?1 AND object_key = ?2",
            params![scope, old_key],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Point a document at an uploaded object and record its sync metadata in
    /// one transaction. Returns `false` when the document was removed while
    /// its upload was in flight; nothing is recorded then.
    pub(crate) fn record_upload(
        &self,
        id: &str,
        scope: &str,
        object_key: &str,
        etag: &str,
        size_bytes: u64,
    ) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let local_path: Option<String> = tx
            .query_row(
                "SELECT local_path FROM documents WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(local_path) = local_path else {
            return Ok(false);
        };
        release_remote_key(&tx, Some(object_key), Some(scope), id)?;
        let now = now_unix();
        let updated = tx.execute(
            "UPDATE documents SET remote_key = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, object_key, now],
        )?;
        if updated == 0 {
            return Ok(false);
        }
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
        tx.execute("DELETE FROM pending_uploads WHERE document_id = ?1", [id])?;
        // A rename that landed while the upload was streaming waits in the
        // journal with no source object. The uploaded key is that source now.
        bind_pending_rename(&tx, id, object_key)?;
        // The fresh upload supersedes any pending deletion of its key: a
        // stale marker (for a rename target that never had an object, or for
        // bytes already gone) must not delete the object just written here.
        clear_deletion_marker(&tx, scope, object_key)?;
        tx.commit()?;
        Ok(true)
    }

    /// Journal the bucket key an upload is about to write for a document.
    /// Returns `false` when the document is gone, so the upload must not
    /// start. A removal that lands while the upload is in flight tombstones
    /// this key together with the row.
    pub(crate) fn begin_upload(
        &self,
        document_id: &str,
        scope: &str,
        object_key: &str,
    ) -> Result<bool> {
        let now = now_unix();
        let inserted = self.lock().execute(
            "INSERT INTO pending_uploads (document_id, bucket, object_key, started_at)
             SELECT id, ?2, ?3, ?4 FROM documents WHERE id = ?1 AND remote_key IS NULL
             ON CONFLICT(document_id) DO UPDATE SET
                bucket = excluded.bucket,
                object_key = excluded.object_key,
                started_at = excluded.started_at",
            params![document_id, scope, object_key, now],
        )?;
        Ok(inserted > 0)
    }

    /// Forget a pending upload that did not produce a recorded object, so a
    /// later removal does not tombstone a key the bucket never received.
    pub(crate) fn cancel_upload(&self, document_id: &str, object_key: &str) -> Result<()> {
        self.lock().execute(
            "DELETE FROM pending_uploads WHERE document_id = ?1 AND object_key = ?2",
            params![document_id, object_key],
        )?;
        Ok(())
    }

    /// Remember that `object_key` must be deleted from the bucket. The marker
    /// survives a failed request so the next sync retries it and never
    /// re-downloads the object while the deletion is outstanding.
    pub(crate) fn mark_object_deleted(&self, scope: &str, object_key: &str) -> Result<()> {
        let conn = self.lock();
        tombstone_object(&conn, scope, object_key, now_unix())
    }

    /// Drop the deletion marker for `object_key` when a live document in
    /// `scope` owns the key now, returning `true` when the deletion is
    /// superseded and must not touch the bucket.
    ///
    /// Removal leaves every key another live document owns alone, so a live
    /// owner can only appear after the marker was written: the document takes
    /// the key over and installs its own object there (an upload or a bucket
    /// rename replaces it). The marker then names an object that is already
    /// gone; deleting the key would delete the live document's object instead
    /// and leave it pointing at nothing.
    pub(crate) fn drop_superseded_deletion(&self, scope: &str, object_key: &str) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let owned: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM documents WHERE remote_key = ?1 AND bucket = ?2
             )",
            params![object_key, scope],
            |row| row.get(0),
        )?;
        if owned {
            clear_deletion_marker(&tx, scope, object_key)?;
        }
        tx.commit()?;
        Ok(owned)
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

    /// A document's queued rename as `(old key, new key)`, if any. An empty
    /// old key is an intent recorded before the document had an object; the
    /// upload that records its first key binds the entry (see
    /// [`bind_pending_rename`]).
    pub fn pending_rename(&self, document_id: &str) -> Result<Option<(String, String)>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1")?;
        Ok(stmt
            .query_row([document_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?)
    }

    /// Every unfinished rename in one bucket that has an object to move from,
    /// oldest first, as `(document_id, old_key, new_key)`. Entries recorded
    /// before a document's first upload have no source key yet and are left
    /// for the upload's completion to bind.
    pub fn pending_renames(&self, scope: &str) -> Result<Vec<(String, String, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.document_id, p.old_key, p.new_key
             FROM pending_renames p JOIN documents d ON d.id = p.document_id
             WHERE d.bucket = ?1 AND p.old_key != ''
             ORDER BY p.rowid",
        )?;
        let rows = stmt.query_map([scope], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

/// Bind a rename journaled before the document had a bucket key to the object
/// that just landed at `object_key`.
///
/// The rename transaction leaves `old_key` empty when there is no object to
/// move yet. Once any path records a key for the document, the move has a real
/// source: point it at that key, or drop the entry when the object already
/// carries the wanted name. Runs inside the caller's transaction so the key
/// binding and the journal update commit together.
pub(super) fn bind_pending_rename(
    conn: &Connection,
    document_id: &str,
    object_key: &str,
) -> Result<()> {
    let pending: Option<(String, String)> = conn
        .query_row(
            "SELECT old_key, new_key FROM pending_renames WHERE document_id = ?1",
            [document_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((_old_key, new_key)) = pending else {
        return Ok(());
    };
    if new_key == object_key {
        conn.execute(
            "DELETE FROM pending_renames WHERE document_id = ?1",
            [document_id],
        )?;
    } else {
        conn.execute(
            "UPDATE pending_renames SET old_key = ?2 WHERE document_id = ?1",
            params![document_id, object_key],
        )?;
    }
    Ok(())
}

/// Record that one object must not survive in its bucket. The marker outlives
/// a failed request so the next sync retries the deletion and never
/// re-downloads the object while it is outstanding.
fn tombstone_object(conn: &Connection, scope: &str, object_key: &str, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO deleted_objects (bucket, object_key, deleted_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(bucket, object_key) DO UPDATE SET deleted_at = excluded.deleted_at",
        params![scope, object_key, now],
    )?;
    Ok(())
}

/// Forget a pending deletion for `object_key`: a live document's object now
/// occupies the key, so the marker's old object is gone or superseded.
fn clear_deletion_marker(conn: &Connection, scope: &str, object_key: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM deleted_objects WHERE bucket = ?1 AND object_key = ?2",
        params![scope, object_key],
    )?;
    Ok(())
}
