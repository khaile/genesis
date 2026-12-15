use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::mpsc,
};

use anyhow::{Context, Result, anyhow, bail};
use s3::{Bucket, Region, creds::Credentials};
use tokio::sync::mpsc as async_mpsc;

use crate::{
    config::BucketConfig,
    db::{Db, Document},
    import::import_pdf_bytes,
};

/// Progress messages from the bucket worker.
#[derive(Clone, Debug)]
pub enum SyncEvent {
    Status(String),
    Progress {
        done: usize,
        total: usize,
        label: String,
    },
    Downloaded {
        document_id: String,
        title: String,
    },
    Uploaded {
        document_id: String,
        key: String,
    },
    Deleted {
        key: String,
    },
    Renamed {
        document_id: String,
        old_key: String,
        new_key: String,
    },
    Finished {
        downloaded: usize,
        uploaded: usize,
        skipped: usize,
        failed: usize,
    },
    Failed(String),
}

enum SyncCommand {
    Sync {
        config: BucketConfig,
        db: Db,
        library_dir: PathBuf,
    },
    Test {
        config: BucketConfig,
    },
    Delete {
        config: BucketConfig,
        db: Db,
        key: String,
    },
    Rename {
        config: BucketConfig,
        db: Db,
        document_id: String,
        old_key: String,
        new_key: String,
    },
}

/// Handle used by the UI to start bucket work.
#[derive(Clone)]
pub struct BucketSync {
    tx: mpsc::Sender<SyncCommand>,
}

/// Event stream produced by the bucket worker.
pub struct SyncEvents {
    rx: async_mpsc::UnboundedReceiver<SyncEvent>,
}

impl BucketSync {
    pub fn start() -> (Self, SyncEvents) {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = async_mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("genesis-sync".to_string())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to create the sync runtime");
                while let Ok(command) = command_rx.recv() {
                    runtime.block_on(handle_command(command, &event_tx));
                }
            })
            .expect("failed to spawn the sync thread");
        (Self { tx: command_tx }, SyncEvents { rx: event_rx })
    }

    pub fn sync(&self, config: BucketConfig, db: Db, library_dir: PathBuf) {
        let _ = self.tx.send(SyncCommand::Sync {
            config,
            db,
            library_dir,
        });
    }

    pub fn test_connection(&self, config: BucketConfig) {
        let _ = self.tx.send(SyncCommand::Test { config });
    }

    /// Delete one object from the bucket, then forget its sync record.
    pub fn delete(&self, config: BucketConfig, db: Db, key: String) {
        let _ = self.tx.send(SyncCommand::Delete { config, db, key });
    }

    /// Rename one object in the bucket. The caller has already stored a pending
    /// rename, so a failure is retried by the next sync.
    pub fn rename(
        &self,
        config: BucketConfig,
        db: Db,
        document_id: String,
        old_key: String,
        new_key: String,
    ) {
        let _ = self.tx.send(SyncCommand::Rename {
            config,
            db,
            document_id,
            old_key,
            new_key,
        });
    }
}

impl SyncEvents {
    pub async fn next(&mut self) -> Option<SyncEvent> {
        self.rx.recv().await
    }
}

async fn handle_command(command: SyncCommand, events: &async_mpsc::UnboundedSender<SyncEvent>) {
    match command {
        SyncCommand::Sync {
            config,
            db,
            library_dir,
        } => {
            if let Err(error) = sync_bucket(&config, &db, &library_dir, events).await {
                let _ = events.send(SyncEvent::Failed(format!("{error:#}")));
            }
        }
        SyncCommand::Test { config } => {
            if let Err(error) = test_connection(&config, events).await {
                let _ = events.send(SyncEvent::Failed(format!("{error:#}")));
            }
        }
        SyncCommand::Delete { config, db, key } => {
            if let Err(error) = delete_object(&config, &db, &key, events).await {
                let _ = events.send(SyncEvent::Failed(format!(
                    "Could not delete {key} from the bucket: {error:#}. \
                     It will be retried on the next sync."
                )));
            }
        }
        SyncCommand::Rename {
            config,
            db,
            document_id,
            old_key,
            new_key,
        } => {
            let result = async {
                config.validate().map_err(|message| anyhow!(message))?;
                let bucket = make_bucket(&config)?;
                rename_object(&bucket, &db, &document_id, &old_key, &new_key, events).await
            }
            .await;
            if let Err(error) = result {
                let _ = events.send(SyncEvent::Failed(format!(
                    "Could not rename {old_key} in the bucket: {error:#}. \
                     It will be retried on the next sync."
                )));
            }
        }
    }
}

fn emit(events: &async_mpsc::UnboundedSender<SyncEvent>, event: SyncEvent) {
    let _ = events.send(event);
}

fn make_bucket(config: &BucketConfig) -> Result<Box<Bucket>> {
    let credentials = Credentials::new(
        Some(config.access_key.trim()),
        Some(config.secret_key.trim()),
        None,
        None,
        None,
    )
    .map_err(|error| anyhow!("invalid S3 credentials: {error}"))?;
    let region = Region::Custom {
        region: "us-east-1".to_string(),
        endpoint: config.endpoint(),
    };
    let bucket = Bucket::new(config.bucket.trim(), region, credentials)
        .map_err(|error| anyhow!("could not create the S3 client: {error}"))?;
    Ok(bucket.with_path_style())
}

async fn test_connection(
    config: &BucketConfig,
    events: &async_mpsc::UnboundedSender<SyncEvent>,
) -> Result<()> {
    config.validate().map_err(|message| anyhow!(message))?;
    let bucket = make_bucket(config)?;
    emit(
        events,
        SyncEvent::Status(format!("Connecting to {}…", config.bucket_id())),
    );
    let prefix = config.normalized_prefix();
    let (page, _status) = bucket
        .list_page(prefix, Some("/".to_string()), None, None, Some(1))
        .await
        .map_err(|error| anyhow!("bucket request failed: {error}"))?;
    emit(
        events,
        SyncEvent::Status(format!(
            "Connected to {}. Listing returned {} object(s).",
            config.bucket_id(),
            page.contents.len()
        )),
    );
    Ok(())
}

async fn delete_remote(bucket: &Bucket, key: &str) -> Result<()> {
    let response = bucket
        .delete_object(key)
        .await
        .map_err(|error| anyhow!("delete failed: {error}"))?;
    if !(200..300).contains(&response.status_code()) {
        bail!("delete returned HTTP {}", response.status_code());
    }
    Ok(())
}

async fn delete_object(
    config: &BucketConfig,
    db: &Db,
    key: &str,
    events: &async_mpsc::UnboundedSender<SyncEvent>,
) -> Result<()> {
    config.validate().map_err(|message| anyhow!(message))?;
    let bucket = make_bucket(config)?;
    emit(
        events,
        SyncEvent::Status(format!("Deleting {key} from the bucket…")),
    );
    delete_remote(&bucket, key).await?;
    db.clear_object_deleted(key)?;
    db.remove_sync_record(key)?;
    emit(
        events,
        SyncEvent::Deleted {
            key: key.to_string(),
        },
    );
    Ok(())
}

/// Etag (without quotes) and size of a bucket object, or `None` when it is missing.
async fn object_meta(bucket: &Bucket, key: &str) -> Result<Option<(String, u64)>> {
    match bucket.head_object(key).await {
        Ok((head, status)) if (200..300).contains(&status) => Ok(Some((
            head.e_tag.unwrap_or_default().trim_matches('"').to_string(),
            head.content_length.unwrap_or_default().max(0) as u64,
        ))),
        Ok(_) => Ok(None),
        Err(s3::error::S3Error::HttpFailWithBody(404, _)) => Ok(None),
        Err(error) => Err(anyhow!("checking {key}: {error}")),
    }
}

/// Rename a bucket object and update the document and sync bookkeeping.
///
/// Safe to retry: when an earlier attempt already copied the object but failed
/// to delete the source, the copy is recognized by its matching etag and size.
async fn rename_object(
    bucket: &Bucket,
    db: &Db,
    document_id: &str,
    old_key: &str,
    desired_key: &str,
    events: &async_mpsc::UnboundedSender<SyncEvent>,
) -> Result<()> {
    if desired_key == old_key {
        db.clear_pending_rename(document_id)?;
        return Ok(());
    }

    let mut new_key = desired_key.to_string();
    let old_meta = object_meta(bucket, old_key).await?;
    let mut new_meta = object_meta(bucket, &new_key).await?;

    if let Some(old_meta) = old_meta {
        if new_meta.is_some() && new_meta.as_ref() != Some(&old_meta) {
            // Another object already owns the wanted name; keep both.
            new_key = with_suffix(&new_key, &document_id[..8.min(document_id.len())]);
            new_meta = object_meta(bucket, &new_key).await?;
        }
        if new_meta.as_ref() != Some(&old_meta) {
            emit(
                events,
                SyncEvent::Status(format!("Renaming {old_key} to {new_key}…")),
            );
            let status = bucket
                .copy_object_internal(old_key, &new_key)
                .await
                .map_err(|error| anyhow!("copy failed: {error}"))?;
            if !(200..300).contains(&status) {
                bail!("copy returned HTTP {status}");
            }
        }
        delete_remote(bucket, old_key).await?;
    } else if new_meta.is_none() {
        // Nothing to rename: the object is gone and no copy exists.
        db.clear_pending_rename(document_id)?;
        bail!("{old_key} no longer exists in the bucket");
    }

    let (etag, size) = object_meta(bucket, &new_key)
        .await?
        .ok_or_else(|| anyhow!("{new_key} is missing after the copy"))?;
    db.clear_pending_rename(document_id)?;
    db.set_remote_key(document_id, Some(&new_key))?;
    db.remove_sync_record(old_key)?;
    if let Some(document) = db.get_document(document_id)? {
        db.record_sync(&new_key, &etag, size, Path::new(&document.local_path))?;
    }
    emit(
        events,
        SyncEvent::Renamed {
            document_id: document_id.to_string(),
            old_key: old_key.to_string(),
            new_key,
        },
    );
    Ok(())
}

async fn sync_bucket(
    config: &BucketConfig,
    db: &Db,
    library_dir: &Path,
    events: &async_mpsc::UnboundedSender<SyncEvent>,
) -> Result<()> {
    config.validate().map_err(|message| anyhow!(message))?;
    let bucket = make_bucket(config)?;
    std::fs::create_dir_all(library_dir)
        .with_context(|| format!("creating {}", library_dir.display()))?;

    emit(
        events,
        SyncEvent::Status("Retrying pending renames…".into()),
    );
    for (document_id, old_key, desired_key) in db.pending_renames()? {
        if let Err(error) =
            rename_object(&bucket, db, &document_id, &old_key, &desired_key, events).await
        {
            emit(
                events,
                SyncEvent::Status(format!("Could not rename {old_key} yet: {error:#}")),
            );
        }
    }

    emit(
        events,
        SyncEvent::Status("Retrying pending deletions…".into()),
    );
    // A local removal is remembered in the database, so it survives a failed
    // bucket request. Retry it here and never re-download those objects while
    // the deletion is still outstanding.
    let mut undeleted: HashSet<String> = HashSet::new();
    for key in db.deleted_objects()? {
        match delete_remote(&bucket, &key).await {
            Ok(()) => {
                db.clear_object_deleted(&key)?;
                db.remove_sync_record(&key)?;
                emit(events, SyncEvent::Deleted { key });
            }
            Err(error) => {
                emit(
                    events,
                    SyncEvent::Status(format!(
                        "Could not delete {key} from the bucket yet: {error:#}"
                    )),
                );
                undeleted.insert(key);
            }
        }
    }

    emit(events, SyncEvent::Status("Listing bucket objects…".into()));
    let prefix = config.normalized_prefix();
    let list_prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    let pages = bucket
        .list(list_prefix.clone(), None)
        .await
        .map_err(|error| anyhow!("could not list the bucket: {error}"))?;
    let mut remote_keys: HashSet<String> = HashSet::new();
    let mut objects = Vec::new();
    for object in pages.into_iter().flat_map(|page| page.contents) {
        remote_keys.insert(object.key.clone());
        if object.key.to_ascii_lowercase().ends_with(".pdf") && object.key != list_prefix {
            objects.push(object);
        }
    }
    emit(
        events,
        SyncEvent::Status(format!("Found {} PDF(s) in the bucket.", objects.len())),
    );

    let entries = db.list_library()?;
    let pending_uploads: Vec<_> = entries
        .into_iter()
        .filter(|entry| {
            entry.document.remote_key.is_none() && Path::new(&entry.document.local_path).exists()
        })
        .collect();
    let total = objects.len() + pending_uploads.len();

    let mut downloaded = 0usize;
    let mut uploaded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut done = 0usize;

    for object in &objects {
        done += 1;
        if undeleted.contains(&object.key) {
            skipped += 1;
            continue;
        }
        let etag = object
            .e_tag
            .as_deref()
            .unwrap_or_default()
            .trim_matches('"')
            .to_string();
        let size = object.size;

        if let Some(record) = db.sync_record(&object.key)?
            && record.etag == etag
            && record.size_bytes == size
            && record
                .local_path
                .as_deref()
                .is_some_and(|path| Path::new(path).exists())
        {
            skipped += 1;
            continue;
        }
        if let Some(document) = db.find_document_by_remote_key(&object.key)?
            && document.size_bytes == size
            && Path::new(&document.local_path).exists()
        {
            db.record_sync(&object.key, &etag, size, Path::new(&document.local_path))?;
            skipped += 1;
            continue;
        }

        let label = file_name_of(&object.key);
        emit(
            events,
            SyncEvent::Progress {
                done,
                total,
                label: format!("Downloading {label}"),
            },
        );
        match download_object(&bucket, &object.key, db, library_dir, &etag).await {
            Ok(document) => {
                downloaded += 1;
                emit(
                    events,
                    SyncEvent::Downloaded {
                        document_id: document.id,
                        title: document.title,
                    },
                );
            }
            Err(error) => {
                failed += 1;
                emit(events, SyncEvent::Failed(format!("{label}: {error:#}")));
            }
        }
    }

    for entry in pending_uploads {
        done += 1;
        let document = entry.document;
        let mut key = config.object_key(&document.file_name);
        if remote_keys.contains(&key) {
            key = config.object_key(&with_suffix(
                &document.file_name,
                &document.id[..8.min(document.id.len())],
            ));
        }
        emit(
            events,
            SyncEvent::Progress {
                done,
                total,
                label: format!("Uploading {}", document.file_name),
            },
        );
        match upload_document(&bucket, &key, &document, db).await {
            Ok(()) => {
                uploaded += 1;
                emit(
                    events,
                    SyncEvent::Uploaded {
                        document_id: document.id,
                        key,
                    },
                );
            }
            Err(error) => {
                failed += 1;
                emit(
                    events,
                    SyncEvent::Failed(format!("{}: {error:#}", document.file_name)),
                );
            }
        }
    }

    emit(
        events,
        SyncEvent::Finished {
            downloaded,
            uploaded,
            skipped,
            failed,
        },
    );
    Ok(())
}

async fn download_object(
    bucket: &Bucket,
    key: &str,
    db: &Db,
    library_dir: &Path,
    etag: &str,
) -> Result<Document> {
    let response = bucket
        .get_object(key)
        .await
        .map_err(|error| anyhow!("download failed: {error}"))?;
    if response.status_code() != 200 {
        bail!("download returned HTTP {}", response.status_code());
    }
    let bytes = response.into_bytes().to_vec();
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
    let response = bucket
        .put_object_with_content_type(key, &bytes, "application/pdf")
        .await
        .map_err(|error| anyhow!("upload failed: {error}"))?;
    if !(200..300).contains(&response.status_code()) {
        bail!("upload returned HTTP {}", response.status_code());
    }
    let etag = response
        .headers()
        .get("etag")
        .map(|value| value.trim_matches('"').to_string())
        .unwrap_or_default();
    db.set_remote_key(&document.id, Some(key))?;
    db.record_sync(
        key,
        &etag,
        bytes.len() as u64,
        Path::new(&document.local_path),
    )?;
    Ok(())
}

fn file_name_of(key: &str) -> String {
    key.rsplit('/').next().unwrap_or(key).to_string()
}

fn with_suffix(file_name: &str, suffix: &str) -> String {
    match file_name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{suffix}.{extension}"),
        None => format!("{file_name}-{suffix}"),
    }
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
