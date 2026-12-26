//! The bucket sync algorithm, behind the library interface.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use tokio::{
    sync::Semaphore,
    task::{JoinError, JoinSet},
};

use crate::{
    config::BucketConfig,
    db::{Db, Document},
    import::{
        file_matches_content, import_pdf_reference_from_bucket, import_staged_pdf_file_from_bucket,
        staging_pdf_path,
    },
    message::Message,
};

use super::{Core, EventSink, LibraryEvent, SyncSummary, object_store::Bucket};

/// Slots shared by the transfers of one sync. Latency, not bandwidth,
/// dominates a sync of many PDFs, so overlapping a few requests keeps the
/// connection busy without flooding the bucket.
const TRANSFER_SLOTS: u32 = 4;

/// Buffers and caches count in powers of two, unlike the decimal sizes shown
/// in the UI.
const MIB: u64 = 1024 * 1024;

/// One transfer slot per this many bytes of file. Weighing transfers by size
/// keeps the bytes in flight bounded: four small PDFs move together, while a
/// single huge one takes the whole pool instead of overlapping with three
/// more of its size.
const SLOT_BYTES: u64 = 16 * MIB;

/// Slots a transfer of `size` bytes occupies.
fn transfer_slots(size: u64) -> u32 {
    size.div_ceil(SLOT_BYTES)
        .clamp(1, u64::from(TRANSFER_SLOTS)) as u32
}

/// Retry the journal, then reconcile the bucket with the local library.
pub(super) async fn sync(core: &Core, events: &EventSink) -> Result<SyncSummary> {
    let bucket = core.bucket();
    bucket
        .config()
        .validate()
        .map_err(|message| anyhow!(message))?;
    let scope = bucket.config().scope_id();
    let started = Instant::now();
    tracing::info!(
        scope = %scope,
        mounted = bucket.config().is_mounted(),
        "bucket sync started"
    );
    std::fs::create_dir_all(&core.paths.library_dir)
        .with_context(|| format!("creating {}", core.paths.library_dir.display()))?;
    crate::import::reap_orphaned_staging_files(&core.paths.library_dir);

    emit(
        events,
        LibraryEvent::Status(Message::local("sync.retry_renames", [])),
    );
    for (document_id, old_key, desired_key) in core.db.pending_renames(&scope)? {
        if let Err(error) = rename_object(
            &bucket,
            &core.db,
            &document_id,
            &old_key,
            &desired_key,
            events,
        )
        .await
        {
            emit(
                events,
                LibraryEvent::Problem(Message::local(
                    "sync.retry_renames_failed",
                    [("key", old_key.clone()), ("error", format!("{error:#}"))],
                )),
            );
        }
    }

    emit(
        events,
        LibraryEvent::Status(Message::local("sync.retry_deletions", [])),
    );
    // A local removal is remembered in the database, so it survives a failed
    // bucket request. Retry it here and never re-download those objects while
    // the deletion is still outstanding.
    for key in core.db.deleted_objects(&scope)? {
        match delete_object(&bucket, &core.db, &key, events).await {
            Ok(()) => {}
            Err(error) => {
                emit(
                    events,
                    LibraryEvent::Problem(Message::local(
                        "sync.retry_deletions_failed",
                        [("key", key.clone()), ("error", format!("{error:#}"))],
                    )),
                );
            }
        }
    }

    emit(
        events,
        LibraryEvent::Status(Message::local("sync.listing", [])),
    );
    let prefix = bucket.config().effective_prefix();
    let list_prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    let all_objects = bucket.list(&list_prefix).await?;
    // Pick up removals committed while the listing request was in flight. A
    // final transactional check at registration handles removals after this
    // snapshot as well.
    let pending_deletions: HashSet<String> = core.db.deleted_objects(&scope)?.into_iter().collect();
    let mut remote_keys: HashSet<String> = HashSet::new();
    let mut objects = Vec::new();
    for object in all_objects {
        remote_keys.insert(object.key.clone());
        if object.key.to_ascii_lowercase().ends_with(".pdf") && object.key != list_prefix {
            objects.push(object);
        }
    }
    emit(
        events,
        LibraryEvent::Status(Message::local(
            "sync.found",
            [("count", objects.len().to_string())],
        )),
    );

    let entries = core.db.list_library(Some(&scope))?;
    let pending_uploads: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            entry.document.remote_key.is_none() && Path::new(&entry.document.local_path).exists()
        })
        .collect();
    let total = objects.len() + pending_uploads.len();
    tracing::info!(
        objects = objects.len(),
        uploads = pending_uploads.len(),
        "bucket listed"
    );

    let mut summary = SyncSummary::default();
    let mut done = 0usize;
    let permits = Arc::new(Semaphore::new(TRANSFER_SLOTS as usize));
    let mut transfers = JoinSet::new();

    for object in &objects {
        done += 1;
        if pending_deletions.contains(&object.key) {
            summary.skipped += 1;
            continue;
        }

        let document = core.db.find_document_by_remote_key(&object.key, &scope)?;
        let document = if let Some(document) = document {
            if document.size_bytes == object.size && file_matches_document(&document).await? {
                Some(document)
            } else {
                None
            }
        } else {
            None
        };
        // Skip only when the sync record proves the recorded file already
        // holds this listing's bytes. Size alone is not content identity: a
        // same-length replacement changes the etag, so it must be downloaded
        // instead of having the listing metadata adopted for the old file.
        if let Some(record) = core.db.sync_record(&scope, &object.key)?
            && record.etag == object.etag
            && record.size_bytes == object.size
            && record
                .local_path
                .as_deref()
                .is_some_and(|path| Path::new(path).exists())
            && document.is_some()
        {
            summary.skipped += 1;
            continue;
        }

        let label = file_name_of(&object.key);
        emit(
            events,
            LibraryEvent::Progress {
                done,
                total,
                label: Message::local("sync.downloading", [("name", label.clone())]),
            },
        );
        let permit = transfer_permit(&permits, object.size).await;
        let bucket = bucket.clone();
        let db = core.db.clone();
        let library_dir = core.paths.library_dir.clone();
        let key = object.key.clone();
        let etag = object.etag.clone();
        let expected_size = object.size;
        let scope = scope.clone();
        transfers.spawn(async move {
            let _permit = permit;
            let started = Instant::now();
            match download_object(
                &bucket,
                &key,
                &db,
                &library_dir,
                &etag,
                expected_size,
                &scope,
            )
            .await
            {
                Ok(Some(document)) => TransferOutcome::Done {
                    label: format!("Downloaded {label}"),
                    bytes: document.size_bytes,
                    elapsed: started.elapsed(),
                },
                Ok(None) => TransferOutcome::Skipped,
                Err(error) => TransferOutcome::Failed(Message::local(
                    "sync.transfer_failed",
                    [("name", label.clone()), ("error", format!("{error:#}"))],
                )),
            }
        });
        collect_finished(&mut transfers, &mut summary, events, TransferKind::Download);
    }
    collect_remaining(&mut transfers, &mut summary, events, TransferKind::Download).await;

    for entry in pending_uploads {
        done += 1;
        let document = entry.document;
        let mut key = bucket.key_for(&document.file_name);
        if remote_keys.contains(&key) {
            key = bucket.key_for(&with_suffix(
                &document.file_name,
                &document.id[..8.min(document.id.len())],
            ));
        }
        // Journal the key before streaming so a removal that lands while the
        // upload is in flight tombstones it with the row.
        if !core.db.begin_upload(&document.id, &scope, &key)? {
            // The user removed the document after the listing was read.
            summary.skipped += 1;
            continue;
        }
        // Reserve the name now: parallel uploads must not pick the same one.
        remote_keys.insert(key.clone());
        emit(
            events,
            LibraryEvent::Progress {
                done,
                total,
                label: Message::local("sync.uploading", [("name", document.file_name.clone())]),
            },
        );
        let permit = transfer_permit(&permits, document.size_bytes).await;
        let bucket = bucket.clone();
        let db = core.db.clone();
        transfers.spawn(async move {
            let _permit = permit;
            let started = Instant::now();
            let bytes = document.size_bytes;
            match upload_document(&bucket, &key, &document, &db).await {
                Ok(UploadOutcome::Uploaded) => TransferOutcome::Done {
                    label: format!("Uploaded {}", document.file_name),
                    bytes,
                    elapsed: started.elapsed(),
                },
                Ok(UploadOutcome::DocumentRemoved) => TransferOutcome::Skipped,
                Err(error) => TransferOutcome::Failed(Message::local(
                    "sync.transfer_failed",
                    [
                        ("name", document.file_name.clone()),
                        ("error", format!("{error:#}")),
                    ],
                )),
            }
        });
        collect_finished(&mut transfers, &mut summary, events, TransferKind::Upload);
    }
    collect_remaining(&mut transfers, &mut summary, events, TransferKind::Upload).await;

    summary.elapsed = started.elapsed();
    tracing::info!(?summary, "bucket sync finished");
    Ok(summary)
}

/// Wait for the transfer slots a file of `size` bytes needs. The semaphore is
/// never closed, so the only failure would be a shutting-down runtime.
async fn transfer_permit(permits: &Arc<Semaphore>, size: u64) -> tokio::sync::OwnedSemaphorePermit {
    permits
        .clone()
        .acquire_many_owned(transfer_slots(size))
        .await
        .expect("the transfer semaphore is never closed")
}

/// A finished transfer: success, or the locale-keyed problem to show the user.
enum TransferOutcome {
    Skipped,
    Done {
        label: String,
        bytes: u64,
        elapsed: Duration,
    },
    Failed(Message),
}

/// Which counter a finished transfer belongs to.
#[derive(Clone, Copy)]
enum TransferKind {
    Download,
    Upload,
}

fn collect_finished(
    transfers: &mut JoinSet<TransferOutcome>,
    summary: &mut SyncSummary,
    events: &EventSink,
    kind: TransferKind,
) {
    while let Some(joined) = transfers.try_join_next() {
        collect_one(joined, summary, events, kind);
    }
}

async fn collect_remaining(
    transfers: &mut JoinSet<TransferOutcome>,
    summary: &mut SyncSummary,
    events: &EventSink,
    kind: TransferKind,
) {
    while let Some(joined) = transfers.join_next().await {
        collect_one(joined, summary, events, kind);
    }
}

fn collect_one(
    joined: std::result::Result<TransferOutcome, JoinError>,
    summary: &mut SyncSummary,
    events: &EventSink,
    kind: TransferKind,
) {
    match joined {
        Ok(TransferOutcome::Skipped) => summary.skipped += 1,
        Ok(TransferOutcome::Done {
            label,
            bytes,
            elapsed,
        }) => {
            match kind {
                TransferKind::Download => summary.downloaded += 1,
                TransferKind::Upload => summary.uploaded += 1,
            }
            summary.bytes += bytes;
            tracing::info!(label = %label, bytes, elapsed_ms = elapsed.as_millis(), "transfer finished");
            emit(events, LibraryEvent::Changed);
        }
        Ok(TransferOutcome::Failed(problem)) => {
            summary.failed += 1;
            tracing::warn!(%problem, "bucket transfer failed");
            emit(events, LibraryEvent::Problem(problem));
        }
        Err(error) => {
            summary.failed += 1;
            emit(
                events,
                LibraryEvent::Problem(Message::local(
                    "sync.task_failed",
                    [("error", error.to_string())],
                )),
            );
        }
    }
}

/// Probe the bucket described by `config` without changing the live library:
/// the probe builds its own bucket from the given settings, so testing an
/// unsaved Settings form cannot swap the bucket or assign bucket scopes.
pub(super) async fn test_connection(config: &BucketConfig, events: &EventSink) -> Result<()> {
    config.validate().map_err(|message| anyhow!(message))?;
    let bucket = Bucket::from_config(config.clone());
    emit(
        events,
        LibraryEvent::Status(Message::local(
            "sync.connecting",
            [("location", config.location_label())],
        )),
    );
    let prefix = config.effective_prefix();
    let objects = bucket.list(&prefix).await?;
    emit(
        events,
        LibraryEvent::Tested(Message::local(
            "sync.connected",
            [
                ("location", config.location_label()),
                ("count", objects.len().to_string()),
            ],
        )),
    );
    Ok(())
}

/// Delete one object from the bucket, then forget its retry marker and sync
/// record together.
///
/// A retry marker can outlive the removal that wrote it while a live document
/// takes its key over (an upload or a rename installs a new object there). The
/// marker's object is gone then, so deleting the key would destroy the live
/// document's object: the stale marker is dropped and the bucket left alone.
pub(super) async fn delete_object(
    bucket: &Bucket,
    db: &Db,
    key: &str,
    events: &EventSink,
) -> Result<()> {
    let scope = bucket.config().scope_id();
    if db.drop_superseded_deletion(&scope, key)? {
        tracing::info!(
            key,
            "dropping a deletion marker superseded by a live document's object"
        );
        return Ok(());
    }
    emit(
        events,
        LibraryEvent::Status(Message::local("sync.deleting", [("key", key.to_string())])),
    );
    bucket.delete(key).await?;
    db.complete_object_deletion(&scope, key)?;
    emit(events, LibraryEvent::Changed);
    emit(
        events,
        LibraryEvent::Status(Message::local("sync.deleted", [("key", key.to_string())])),
    );
    Ok(())
}

/// Rename a bucket object and finalize the document and sync bookkeeping.
///
/// Safe to retry: when an earlier attempt already copied the object but failed
/// to delete the source, the copy is recognized by its matching etag and size.
pub(super) async fn rename_object(
    bucket: &Bucket,
    db: &Db,
    document_id: &str,
    old_key: &str,
    desired_key: &str,
    events: &EventSink,
) -> Result<()> {
    if desired_key == old_key {
        db.clear_pending_rename(document_id)?;
        return Ok(());
    }

    let mut new_key = desired_key.to_string();
    let old_meta = bucket.head(old_key).await?;
    let mut new_meta = bucket.head(&new_key).await?;

    if let Some(old_meta) = old_meta {
        let collides = match new_meta.as_ref() {
            Some(meta) => !bucket.same_object(meta, &old_meta).await?,
            None => false,
        };
        if collides {
            // Another object already owns the wanted name; keep both.
            new_key = with_suffix(&new_key, &document_id[..8.min(document_id.len())]);
            new_meta = bucket.head(&new_key).await?;
        }
        // A collision retry can resolve to the disambiguated source itself.
        // Keep that object in place instead of copying or deleting it.
        if old_key != new_key {
            let already_copied = match new_meta.as_ref() {
                Some(meta) => bucket.same_object(meta, &old_meta).await?,
                None => false,
            };

            if !already_copied {
                emit(
                    events,
                    LibraryEvent::Status(Message::local(
                        "sync.renaming",
                        [("old", old_key.to_string()), ("new", new_key.clone())],
                    )),
                );

                bucket.copy(old_key, &new_key).await?;
            }

            bucket.delete(old_key).await?;
        }
    } else {
        // The source object is gone. If the wanted name already holds another
        // live document's object, taking it over would rebind this document
        // to that document's bytes; treat the name as a collision and let the
        // local copy upload under a free name instead.
        let scope = bucket.config().scope_id();
        let target_taken = new_meta.is_some()
            && db
                .find_document_by_remote_key(&new_key, &scope)?
                .is_some_and(|owner| owner.id != document_id);
        if new_meta.is_none() || target_taken {
            // Nothing of ours is left in the bucket to move. Drop the journal
            // and the stale bucket key together, so the next sync uploads the
            // surviving local copy under the document's new name instead of
            // excluding the document from uploads forever.
            db.abandon_missing_rename(document_id, &scope, old_key, desired_key)?;
            let has_local_copy = db
                .get_document(document_id)?
                .is_some_and(|document| Path::new(&document.local_path).is_file());
            emit(events, LibraryEvent::Changed);
            if has_local_copy {
                return Ok(());
            }
            bail!("{old_key} no longer exists in the bucket and has no local copy");
        }
    }

    let meta = bucket
        .head(&new_key)
        .await?
        .ok_or_else(|| anyhow!("{new_key} is missing after the copy"))?;
    db.finish_rename(
        document_id,
        &bucket.config().scope_id(),
        old_key,
        &new_key,
        &meta.etag,
        meta.size,
    )?;
    emit(
        events,
        LibraryEvent::Status(Message::local(
            "sync.renamed",
            [("old", old_key.to_string()), ("new", new_key.to_string())],
        )),
    );
    emit(events, LibraryEvent::Changed);
    Ok(())
}

async fn download_object(
    bucket: &Bucket,
    key: &str,
    db: &Db,
    library_dir: &Path,
    etag: &str,
    expected_size: u64,
    scope: &str,
) -> Result<Option<Document>> {
    let file_name = file_name_of(key);
    // Hashing and PDF parsing are CPU work; run them on the blocking pool so
    // other downloads keep flowing.
    let import_db = db.clone();
    let remote_key = key.to_string();
    let import_scope = scope.to_string();
    let document = if bucket.config().is_mounted() {
        // A mounted object already lives on this machine: register it in
        // place instead of copying it into the library.
        let path = Path::new(bucket.config().mount_path.trim()).join(key);
        let size = std::fs::metadata(&path)
            .with_context(|| format!("inspecting {}", path.display()))?
            .len();
        if size != expected_size {
            bail!("{key}: listed {expected_size} bytes but the file has {size}");
        }
        tracing::debug!(key, path = %path.display(), "reading mounted object");
        tokio::task::spawn_blocking(move || {
            import_pdf_reference_from_bucket(
                &path,
                &file_name,
                &import_db,
                &remote_key,
                &import_scope,
            )
        })
        .await
        .context("the import task failed")??
    } else {
        tracing::debug!(key, "downloading object to a staging file");
        let staged = staging_pdf_path(library_dir);
        if let Err(error) = bucket.download_to_file(key, &staged, expected_size).await {
            let _ = tokio::fs::remove_file(&staged).await;
            return Err(error);
        }
        tracing::debug!(key, "object downloaded");
        let staged_for_task = staged.clone();
        let import_dir = library_dir.to_path_buf();
        let imported = tokio::task::spawn_blocking(move || {
            import_staged_pdf_file_from_bucket(
                &staged_for_task,
                &file_name,
                &import_dir,
                &import_db,
                &remote_key,
                &import_scope,
            )
        })
        .await;
        match imported {
            Ok(Ok(document)) => document,
            Ok(Err(error)) => {
                let _ = tokio::fs::remove_file(&staged).await;
                return Err(error);
            }
            Err(error) => {
                let _ = tokio::fs::remove_file(&staged).await;
                return Err(anyhow!("the import task failed: {error}"));
            }
        }
    };
    let Some(document) = document else {
        return Ok(None);
    };
    db.record_sync(
        scope,
        key,
        etag,
        document.size_bytes,
        Path::new(&document.local_path),
    )?;
    Ok(Some(document))
}

/// What an upload ended up doing.
enum UploadOutcome {
    /// The object was written and recorded on its document.
    Uploaded,
    /// The document was removed while the object was streaming. The object
    /// is tombstoned (and deleted when the bucket allows) instead of being
    /// left untracked for the next sync to re-import.
    DocumentRemoved,
}

async fn upload_document(
    bucket: &Bucket,
    key: &str,
    document: &Document,
    db: &Db,
) -> Result<UploadOutcome> {
    if !file_matches_document(document).await? {
        let _ = db.cancel_upload(&document.id, key);
        if db.get_document(&document.id)?.is_none() {
            return Ok(UploadOutcome::DocumentRemoved);
        }
        bail!(
            "local file for {} no longer matches its content hash",
            document.file_name
        );
    }
    tracing::debug!(
        key,
        bytes = document.size_bytes,
        "uploading object to the bucket"
    );
    let meta = match bucket.put_file(key, Path::new(&document.local_path)).await {
        Ok(meta) => meta,
        Err(error) => {
            // No usable object was produced under this key; stop protecting
            // it for a removal that has not happened.
            let _ = db.cancel_upload(&document.id, key);
            if db.get_document(&document.id)?.is_none() {
                return Ok(UploadOutcome::DocumentRemoved);
            }
            return Err(error);
        }
    };
    tracing::debug!(key, "object uploaded");
    let scope = bucket.config().scope_id();
    if db.record_upload(&document.id, &scope, key, &meta.etag, meta.size)? {
        return Ok(UploadOutcome::Uploaded);
    }
    // The document was removed while `put_file` was streaming. The object it
    // wrote must not outlive the removal: record the deletion marker first so
    // a crash or a failed request is retried by the next sync and cannot
    // resurrect the document, then delete the object and settle the marker.
    db.mark_object_deleted(&scope, key)?;
    if let Err(error) = bucket.delete(key).await {
        tracing::warn!(
            %error,
            key,
            "could not delete the upload of a removed document; the next sync retries"
        );
    } else {
        db.complete_object_deletion(&scope, key)?;
    }
    Ok(UploadOutcome::DocumentRemoved)
}

async fn file_matches_document(document: &Document) -> Result<bool> {
    let path = PathBuf::from(&document.local_path);
    let id = document.id.clone();
    let expected_size = document.size_bytes;
    tokio::task::spawn_blocking(move || file_matches_content(&path, &id, expected_size))
        .await
        .context("the local PDF validation task failed")
}

fn file_name_of(key: &str) -> String {
    key.rsplit('/').next().unwrap_or(key).to_string()
}

pub(super) fn with_suffix(file_name: &str, suffix: &str) -> String {
    match file_name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{suffix}.{extension}"),
        None => format!("{file_name}-{suffix}"),
    }
}

fn emit(events: &EventSink, event: LibraryEvent) {
    let _ = events.send(event);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_keeps_the_extension() {
        assert_eq!(with_suffix("book.pdf", "abcd1234"), "book-abcd1234.pdf");
        assert_eq!(with_suffix("book", "abcd1234"), "book-abcd1234");
    }

    #[test]
    fn transfer_slots_grow_with_file_size() {
        assert_eq!(transfer_slots(0), 1);
        assert_eq!(transfer_slots(SLOT_BYTES), 1);
        assert_eq!(transfer_slots(SLOT_BYTES + 1), 2);
        assert_eq!(transfer_slots(10 * SLOT_BYTES), TRANSFER_SLOTS);
    }
}
