//! The bucket sync algorithm, behind the library interface.

use std::{collections::HashSet, path::Path};

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    db::{Db, Document},
    import::import_pdf_bytes,
};

use super::{
    Core, EventSink, LibraryEvent, SyncSummary,
    object_store::{Bucket, ObjectMeta},
};

/// Retry the journal, then reconcile the bucket with the local library.
pub(super) async fn sync(core: &Core, events: &EventSink) -> Result<SyncSummary> {
    let bucket = core.bucket();
    bucket
        .config()
        .validate()
        .map_err(|message| anyhow!(message))?;
    std::fs::create_dir_all(&core.paths.library_dir)
        .with_context(|| format!("creating {}", core.paths.library_dir.display()))?;

    emit(
        events,
        LibraryEvent::Status("Retrying pending renames…".into()),
    );
    for (document_id, old_key, desired_key) in core.db.pending_renames()? {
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
                LibraryEvent::Problem(format!("Could not rename {old_key} yet: {error:#}")),
            );
        }
    }

    emit(
        events,
        LibraryEvent::Status("Retrying pending deletions…".into()),
    );
    // A local removal is remembered in the database, so it survives a failed
    // bucket request. Retry it here and never re-download those objects while
    // the deletion is still outstanding.
    let mut undeleted: HashSet<String> = HashSet::new();
    for key in core.db.deleted_objects()? {
        match delete_object(&bucket, &core.db, &key, events).await {
            Ok(()) => {}
            Err(error) => {
                emit(
                    events,
                    LibraryEvent::Problem(format!(
                        "Could not delete {key} from the bucket yet: {error:#}"
                    )),
                );
                undeleted.insert(key);
            }
        }
    }

    emit(
        events,
        LibraryEvent::Status("Listing bucket objects…".into()),
    );
    let prefix = bucket.config().normalized_prefix();
    let list_prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    let all_objects = bucket.list(&list_prefix).await?;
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
        LibraryEvent::Status(format!("Found {} PDF(s) in the bucket.", objects.len())),
    );

    let entries = core.db.list_library()?;
    let pending_uploads: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            entry.document.remote_key.is_none() && Path::new(&entry.document.local_path).exists()
        })
        .collect();
    let total = objects.len() + pending_uploads.len();

    let mut summary = SyncSummary::default();
    let mut done = 0usize;

    for object in &objects {
        done += 1;
        if undeleted.contains(&object.key) {
            summary.skipped += 1;
            continue;
        }

        if let Some(record) = core.db.sync_record(&object.key)?
            && record.etag == object.etag
            && record.size_bytes == object.size
            && record
                .local_path
                .as_deref()
                .is_some_and(|path| Path::new(path).exists())
        {
            summary.skipped += 1;
            continue;
        }
        if let Some(document) = core.db.find_document_by_remote_key(&object.key)?
            && document.size_bytes == object.size
            && Path::new(&document.local_path).exists()
        {
            core.db.record_sync(
                &object.key,
                &object.etag,
                object.size,
                Path::new(&document.local_path),
            )?;
            summary.skipped += 1;
            continue;
        }

        let label = file_name_of(&object.key);
        emit(
            events,
            LibraryEvent::Progress {
                done,
                total,
                label: format!("Downloading {label}"),
            },
        );
        match download_object(
            &bucket,
            &object.key,
            &core.db,
            &core.paths.library_dir,
            &object.etag,
        )
        .await
        {
            Ok(_) => {
                summary.downloaded += 1;
                emit(events, LibraryEvent::Changed);
            }
            Err(error) => {
                summary.failed += 1;
                emit(events, LibraryEvent::Problem(format!("{label}: {error:#}")));
            }
        }
    }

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
        emit(
            events,
            LibraryEvent::Progress {
                done,
                total,
                label: format!("Uploading {}", document.file_name),
            },
        );
        match upload_document(&bucket, &key, &document, &core.db).await {
            Ok(()) => {
                summary.uploaded += 1;
                remote_keys.insert(key);
                emit(events, LibraryEvent::Changed);
            }
            Err(error) => {
                summary.failed += 1;
                emit(
                    events,
                    LibraryEvent::Problem(format!("{}: {error:#}", document.file_name)),
                );
            }
        }
    }

    Ok(summary)
}

pub(super) async fn test_connection(core: &Core, events: &EventSink) -> Result<()> {
    let bucket = core.bucket();
    bucket
        .config()
        .validate()
        .map_err(|message| anyhow!(message))?;
    emit(
        events,
        LibraryEvent::Status(format!("Connecting to {}…", bucket.config().bucket_id())),
    );
    let prefix = bucket.config().normalized_prefix();
    let objects = bucket.list(&prefix).await?;
    emit(
        events,
        LibraryEvent::Status(format!(
            "Connected to {}. Listing returned {} object(s).",
            bucket.config().bucket_id(),
            objects.len()
        )),
    );
    Ok(())
}

/// Delete one object from the bucket, then forget its retry marker and sync
/// record together.
pub(super) async fn delete_object(
    bucket: &Bucket,
    db: &Db,
    key: &str,
    events: &EventSink,
) -> Result<()> {
    emit(
        events,
        LibraryEvent::Status(format!("Deleting {key} from the bucket…")),
    );
    bucket.delete(key).await?;
    db.complete_object_deletion(key)?;
    emit(events, LibraryEvent::Changed);
    emit(
        events,
        LibraryEvent::Status(format!("Deleted {key} from the bucket.")),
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
        if new_meta
            .as_ref()
            .is_some_and(|meta| !same_object(meta, &old_meta))
        {
            // Another object already owns the wanted name; keep both.
            new_key = with_suffix(&new_key, &document_id[..8.min(document_id.len())]);
            new_meta = bucket.head(&new_key).await?;
        }
        let already_copied = new_meta
            .as_ref()
            .is_some_and(|meta| same_object(meta, &old_meta));
        if !already_copied {
            emit(
                events,
                LibraryEvent::Status(format!("Renaming {old_key} to {new_key}…")),
            );
            bucket.copy(old_key, &new_key).await?;
        }
        bucket.delete(old_key).await?;
    } else if new_meta.is_none() {
        // Nothing to rename: the object is gone and no copy exists.
        db.clear_pending_rename(document_id)?;
        bail!("{old_key} no longer exists in the bucket");
    }

    let meta = bucket
        .head(&new_key)
        .await?
        .ok_or_else(|| anyhow!("{new_key} is missing after the copy"))?;
    db.finish_rename(document_id, old_key, &new_key, &meta.etag, meta.size)?;
    emit(
        events,
        LibraryEvent::Status(format!("Renamed {old_key} to {new_key} in the bucket.")),
    );
    emit(events, LibraryEvent::Changed);
    Ok(())
}

fn same_object(left: &ObjectMeta, right: &ObjectMeta) -> bool {
    left.etag == right.etag && left.size == right.size
}

async fn download_object(
    bucket: &Bucket,
    key: &str,
    db: &Db,
    library_dir: &Path,
    etag: &str,
) -> Result<Document> {
    let bytes = bucket.get(key).await?;
    let file_name = file_name_of(key);
    let document = import_pdf_bytes(bytes, &file_name, library_dir, db, Some(key.to_string()))?;
    db.record_sync(
        key,
        etag,
        document.size_bytes,
        Path::new(&document.local_path),
    )?;
    Ok(document)
}

async fn upload_document(bucket: &Bucket, key: &str, document: &Document, db: &Db) -> Result<()> {
    let bytes = std::fs::read(&document.local_path)
        .with_context(|| format!("reading {}", document.local_path))?;
    let meta = bucket.put(key, &bytes).await?;
    db.record_upload(&document.id, key, &meta.etag, bytes.len() as u64)?;
    Ok(())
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
}
