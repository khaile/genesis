//! Bucket access behind the library seam.
//!
//! The sync engine only needs object operations, not S3 types. The S3 adapter
//! keeps the protocol details; the local adapter serves a mounted bucket, and
//! the tests run the S3 adapter against a real S3-compatible server.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result, anyhow, bail};
use s3::{Bucket as S3Bucket, Region, creds::Credentials};

use crate::config::BucketConfig;

/// HTTP statuses the S3 protocol hands back.
const HTTP_OK: u16 = 200;
const HTTP_NOT_FOUND: u16 = 404;

/// Any 2xx status means the request succeeded.
fn is_success(status: u16) -> bool {
    (HTTP_OK..HTTP_OK + 100).contains(&status)
}

/// One object in the bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ObjectMeta {
    pub key: String,
    pub etag: String,
    pub size: u64,
}

/// Object operations used by the sync engine.
#[derive(Clone)]
pub(super) enum ObjectStore {
    S3(S3Store),
    /// A bucket that is already mounted as a local folder.
    Local(LocalStore),
}

impl ObjectStore {
    pub async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>> {
        match self {
            Self::S3(store) => store.list(prefix).await,
            Self::Local(store) => {
                let store = store.clone();
                let prefix = prefix.to_string();
                blocking("listing the mounted bucket", move || store.list(&prefix)).await
            }
        }
    }

    pub async fn head(&self, key: &str) -> Result<Option<ObjectMeta>> {
        match self {
            Self::S3(store) => store.head(key).await,
            Self::Local(store) => {
                let store = store.clone();
                let key = key.to_string();
                blocking("inspecting a mounted object", move || Ok(store.head(&key))).await
            }
        }
    }

    /// Stream an object to `destination` without loading it into memory,
    /// returning the number of bytes written.
    ///
    /// The transfer must write exactly `expected_size` bytes; a short or
    /// oversized stream is an error and leaves no file behind.
    pub async fn download_to_file(
        &self,
        key: &str,
        destination: &Path,
        expected_size: u64,
    ) -> Result<u64> {
        match self {
            Self::S3(store) => {
                store
                    .download_to_file(key, destination, expected_size)
                    .await
            }
            Self::Local(store) => {
                let store = store.clone();
                let key = key.to_string();
                let destination = destination.to_path_buf();
                blocking("downloading a mounted object", move || {
                    store.download_to_file(&key, &destination, expected_size)
                })
                .await
            }
        }
    }

    /// Upload a file from disk without loading it into memory first.
    pub async fn put_file(&self, key: &str, path: &Path) -> Result<ObjectMeta> {
        match self {
            Self::S3(store) => store.put_file(key, path).await,
            Self::Local(store) => {
                let store = store.clone();
                let key = key.to_string();
                let path = path.to_path_buf();
                blocking("writing a mounted object", move || {
                    store.put_file(&key, &path)
                })
                .await
            }
        }
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        match self {
            Self::S3(store) => store.delete(key).await,
            Self::Local(store) => {
                let store = store.clone();
                let key = key.to_string();
                blocking("deleting a mounted object", move || store.delete(&key)).await
            }
        }
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        match self {
            Self::S3(store) => store.copy(from, to).await,
            Self::Local(store) => {
                let store = store.clone();
                let from = from.to_string();
                let to = to.to_string();
                blocking("copying a mounted object", move || store.copy(&from, &to)).await
            }
        }
    }

    /// Whether two listed objects hold the same bytes.
    pub async fn same_object(&self, left: &ObjectMeta, right: &ObjectMeta) -> Result<bool> {
        match self {
            // S3 etags come from the object bytes, so matching etags and sizes
            // identify the same content.
            Self::S3(_) => Ok(left.etag == right.etag && left.size == right.size),
            // A mounted etag is size plus modification time, which is not a
            // content identity: a copy gets a new mtime, and unrelated files
            // can share a timestamp tick. Compare the bytes instead.
            Self::Local(store) => {
                if left.size != right.size {
                    return Ok(false);
                }
                let store = store.clone();
                let left = left.key.clone();
                let right = right.key.clone();
                blocking("comparing mounted objects", move || {
                    store.same_content(&left, &right)
                })
                .await
            }
        }
    }
}

/// Run blocking filesystem work off the async runtime's worker threads.
async fn blocking<T, F>(what: &'static str, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .with_context(|| format!("{what} task failed"))?
}

/// The S3 protocol adapter for a Hugging Face Storage Bucket.
#[derive(Clone)]
pub(super) struct S3Store {
    config: BucketConfig,
    /// Endpoint override, used by the tests to talk to a local S3 server.
    endpoint: Option<String>,
    /// Built once and shared by every clone of the store, so all requests in
    /// a sync reuse one connection pool instead of paying a new TLS handshake
    /// for each object.
    client: Arc<OnceLock<std::result::Result<Box<S3Bucket>, String>>>,
}

impl S3Store {
    pub fn new(config: BucketConfig) -> Self {
        Self {
            config,
            endpoint: None,
            client: Arc::new(OnceLock::new()),
        }
    }

    #[cfg(test)]
    pub fn with_endpoint(config: BucketConfig, endpoint: impl Into<String>) -> Self {
        Self {
            config,
            endpoint: Some(endpoint.into()),
            client: Arc::new(OnceLock::new()),
        }
    }

    fn bucket(&self) -> Result<&S3Bucket> {
        let client = self.client.get_or_init(|| {
            Self::connect(&self.config, self.endpoint.as_deref())
                .map_err(|error| format!("{error:#}"))
        });
        match client {
            Ok(bucket) => Ok(&**bucket),
            Err(message) => Err(anyhow!("{message}")),
        }
    }

    fn connect(config: &BucketConfig, endpoint: Option<&str>) -> Result<Box<S3Bucket>> {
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
            endpoint: endpoint.map_or_else(|| config.endpoint(), str::to_string),
        };
        let bucket = S3Bucket::new(config.bucket.trim(), region, credentials)
            .map_err(|error| anyhow!("could not create the S3 client: {error}"))?;
        Ok(bucket.with_path_style())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>> {
        let bucket = self.bucket()?;
        let pages = bucket
            .list(prefix.to_string(), None)
            .await
            .map_err(|error| anyhow!("could not list the bucket: {error}"))?;
        Ok(pages
            .into_iter()
            .flat_map(|page| page.contents)
            .map(|object| ObjectMeta {
                key: object.key,
                etag: object
                    .e_tag
                    .as_deref()
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_string(),
                size: object.size,
            })
            .collect())
    }

    async fn head(&self, key: &str) -> Result<Option<ObjectMeta>> {
        let bucket = self.bucket()?;
        match bucket.head_object(key).await {
            Ok((head, status)) if is_success(status) => Ok(Some(ObjectMeta {
                key: key.to_string(),
                etag: head.e_tag.unwrap_or_default().trim_matches('"').to_string(),
                size: head.content_length.unwrap_or_default().max(0) as u64,
            })),
            Ok(_) => Ok(None),
            Err(s3::error::S3Error::HttpFailWithBody(HTTP_NOT_FOUND, _)) => Ok(None),
            Err(error) => Err(anyhow!("checking {key}: {error}")),
        }
    }

    /// Stream an object from the bucket straight to `destination`, so a large
    /// PDF is never held in memory whole.
    async fn download_to_file(
        &self,
        key: &str,
        destination: &Path,
        expected_size: u64,
    ) -> Result<u64> {
        let bucket = self.bucket()?;
        let mut response = bucket
            .get_object_stream(key)
            .await
            .map_err(|error| anyhow!("download failed: {error}"))?;

        if !is_success(response.status_code) {
            bail!("download returned HTTP {}", response.status_code);
        }

        let result = stream_to_file(&mut response, destination, expected_size).await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(destination).await;
        }

        result
    }

    async fn put(&self, key: &str, bytes: &[u8]) -> Result<ObjectMeta> {
        let bucket = self.bucket()?;
        let response = bucket
            .put_object_with_content_type(key, bytes, "application/pdf")
            .await
            .map_err(|error| anyhow!("upload failed: {error}"))?;

        if !is_success(response.status_code()) {
            bail!("upload returned HTTP {}", response.status_code());
        }

        let etag = response
            .headers()
            .get("etag")
            .map(|value| value.trim_matches('"').to_string())
            .unwrap_or_default();

        Ok(ObjectMeta {
            key: key.to_string(),
            etag,
            size: bytes.len() as u64,
        })
    }

    /// Upload a file straight from disk.
    ///
    /// Small files go up in one PUT. Large ones stream through the multipart
    /// path, where several parts upload at once and the file is never held in
    /// memory whole.
    async fn put_file(&self, key: &str, path: &Path) -> Result<ObjectMeta> {
        let bucket = self.bucket()?;
        let size = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("inspecting {}", path.display()))?
            .len();

        if size <= s3::bucket::CHUNK_SIZE as u64 {
            let bytes = tokio::fs::read(path)
                .await
                .with_context(|| format!("reading {}", path.display()))?;
            return self.put(key, &bytes).await;
        }

        let mut file = tokio::fs::File::open(path)
            .await
            .with_context(|| format!("reading {}", path.display()))?;
        let response = bucket
            .put_object_stream_with_content_type(&mut file, key, "application/pdf")
            .await
            .map_err(|error| anyhow!("upload failed: {error}"))?;

        if !is_success(response.status_code()) {
            bail!("upload returned HTTP {}", response.status_code());
        }

        // A streamed upload response carries no etag; read it back instead.
        self.head(key)
            .await?
            .ok_or_else(|| anyhow!("{key} is missing after the upload"))
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let bucket = self.bucket()?;
        let response = bucket
            .delete_object(key)
            .await
            .map_err(|error| anyhow!("delete failed: {error}"))?;

        if !is_success(response.status_code()) {
            bail!("delete returned HTTP {}", response.status_code());
        }
        Ok(())
    }

    async fn copy(&self, from: &str, to: &str) -> Result<()> {
        let bucket = self.bucket()?;
        let status = bucket
            .copy_object_internal(from, to)
            .await
            .map_err(|error| anyhow!("copy failed: {error}"))?;

        if !is_success(status) {
            bail!("copy returned HTTP {status}");
        }

        Ok(())
    }
}

/// A bucket that is already mounted as a local directory, for example by
/// `hf-mount`. Keys are paths relative to the mount root, so the sync engine
/// keeps its object vocabulary while reads and writes stay on the filesystem.
#[derive(Clone, Debug)]
pub(super) struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, key: &str) -> PathBuf {
        let mut path = self.root.clone();
        for part in key
            .split('/')
            .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        {
            path.push(part);
        }
        path
    }

    fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>> {
        let mut objects = Vec::new();
        if self.root.is_dir() {
            self.walk(&self.root, "", prefix, &mut objects)?;
        }
        objects.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(objects)
    }

    /// Collect files under `dir`, descending only where keys matching
    /// `wanted` could live.
    fn walk(
        &self,
        dir: &Path,
        key_prefix: &str,
        wanted: &str,
        objects: &mut Vec<ObjectMeta>,
    ) -> Result<()> {
        let entries = fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            // Hidden entries are mount bookkeeping (staging files, lock
            // files), not bucket objects.
            if name.starts_with('.') {
                continue;
            }
            let key = if key_prefix.is_empty() {
                name
            } else {
                format!("{key_prefix}/{name}")
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    // A live mount can change under us; one vanished entry
                    // must not abort the whole listing.
                    tracing::debug!(key, %error, "skipping unreadable mount entry");
                    continue;
                }
            };
            if file_type.is_dir() {
                let dir_prefix = format!("{key}/");
                if wanted.is_empty()
                    || wanted.starts_with(&dir_prefix)
                    || dir_prefix.starts_with(wanted)
                {
                    // A subdirectory can vanish or become unreadable between
                    // listing and descending on a live mount; skip it instead
                    // of failing the whole listing.
                    if let Err(error) = self.walk(&entry.path(), &key, wanted, objects) {
                        tracing::debug!(key, %error, "skipping unreadable mount directory");
                    }
                }
            } else if file_type.is_file() && key.starts_with(wanted) {
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        tracing::debug!(key, %error, "skipping unreadable mount entry");
                        continue;
                    }
                };
                objects.push(object_meta(key, &metadata));
            }
        }
        Ok(())
    }

    fn head(&self, key: &str) -> Option<ObjectMeta> {
        let metadata = fs::metadata(self.path(key)).ok()?;
        metadata
            .is_file()
            .then(|| object_meta(key.to_string(), &metadata))
    }

    #[cfg(test)]
    fn get(&self, key: &str) -> Result<Vec<u8>> {
        let path = self.path(key);
        fs::read(&path).with_context(|| format!("reading {}", path.display()))
    }

    fn download_to_file(&self, key: &str, destination: &Path, expected_size: u64) -> Result<u64> {
        let path = self.path(key);
        let written = copy_file(&path, destination)
            .with_context(|| format!("copying {} to {}", path.display(), destination.display()))?;
        if written != expected_size {
            let _ = fs::remove_file(destination);
            bail!(
                "copying {}: wrote {written} bytes, expected {expected_size}",
                path.display()
            );
        }
        Ok(written)
    }

    /// Write through a hidden staging file and rename, so a crash never leaves
    /// a half-written object under a real key.
    #[cfg(test)]
    fn put(&self, key: &str, bytes: &[u8]) -> Result<ObjectMeta> {
        let path = self.destination(key)?;
        let staging = staging_path(&path);
        fs::write(&staging, bytes).with_context(|| format!("writing {}", staging.display()))?;
        self.commit(key, &staging, &path)
    }

    fn put_file(&self, key: &str, source: &Path) -> Result<ObjectMeta> {
        let path = self.destination(key)?;
        self.copy_into(key, &path, source)
    }

    /// Copy `source` into a hidden staging file beside `path`, then move it onto
    /// the real key, so a failed or interrupted copy never leaves a partial
    /// object under a real key.
    fn copy_into(&self, key: &str, path: &Path, source: &Path) -> Result<ObjectMeta> {
        let staging = staging_path(path);
        if let Err(error) = copy_file(source, &staging) {
            let _ = fs::remove_file(&staging);
            return Err(anyhow!(
                "copying {} to {}: {error}",
                source.display(),
                staging.display()
            ));
        }
        self.commit(key, &staging, path)
    }

    /// The final path for `key`, with its parent directory created.
    fn destination(&self, key: &str) -> Result<PathBuf> {
        let path = self.path(key);
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("{key} has no parent directory"))?;
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        Ok(path)
    }

    /// Move a finished staging file onto its real key.
    fn commit(&self, key: &str, staging: &Path, path: &Path) -> Result<ObjectMeta> {
        if let Err(error) = fs::rename(staging, path) {
            let _ = fs::remove_file(staging);
            return Err(anyhow!("writing {}: {error}", path.display()));
        }
        let metadata =
            fs::metadata(path).with_context(|| format!("inspecting {}", path.display()))?;
        Ok(object_meta(key.to_string(), &metadata))
    }

    fn delete(&self, key: &str) -> Result<()> {
        let path = self.path(key);
        match fs::remove_file(&path) {
            Ok(()) => {}
            // S3 deletes are idempotent; keep the same guarantee.
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(anyhow!("removing {}: {error}", path.display())),
        }
        self.prune_empty_dirs(path.parent());
        Ok(())
    }

    /// S3 has no directories; drop the ones a delete leaves empty.
    fn prune_empty_dirs(&self, mut dir: Option<&Path>) {
        while let Some(current) = dir {
            if current == self.root || !current.starts_with(&self.root) {
                break;
            }
            if fs::remove_dir(current).is_err() {
                break;
            }
            dir = current.parent();
        }
    }

    fn copy(&self, from: &str, to: &str) -> Result<()> {
        let from_path = self.path(from);
        let to_path = self.destination(to)?;
        if from_path == to_path {
            return Ok(());
        }
        self.copy_into(to, &to_path, &from_path)?;
        Ok(())
    }

    /// Whether two stored objects hold identical bytes, read in bounded chunks.
    fn same_content(&self, left: &str, right: &str) -> Result<bool> {
        let left_path = self.path(left);
        let right_path = self.path(right);
        if left_path == right_path {
            return Ok(true);
        }
        let left_size = fs::metadata(&left_path)
            .with_context(|| format!("inspecting {}", left_path.display()))?
            .len();
        let right_size = fs::metadata(&right_path)
            .with_context(|| format!("inspecting {}", right_path.display()))?
            .len();
        if left_size != right_size {
            return Ok(false);
        }
        let mut left_file = fs::File::open(&left_path)
            .with_context(|| format!("opening {}", left_path.display()))?;
        let mut right_file = fs::File::open(&right_path)
            .with_context(|| format!("opening {}", right_path.display()))?;
        let mut left_buffer = vec![0u8; COPY_BUFFER_BYTES];
        let mut right_buffer = vec![0u8; COPY_BUFFER_BYTES];
        loop {
            let left_read = read_full(&mut left_file, &mut left_buffer)?;
            let right_read = read_full(&mut right_file, &mut right_buffer)?;
            if left_read != right_read || left_buffer[..left_read] != right_buffer[..right_read] {
                return Ok(false);
            }
            if left_read == 0 {
                return Ok(true);
            }
        }
    }
}

/// Buffers and caches count in powers of two, unlike the decimal sizes shown
/// in the UI.
const KIB: usize = 1024;

/// Chunk size for copying files through a mount or a download without loading
/// them into memory.
const COPY_BUFFER_BYTES: usize = 256 * KIB;

/// Copy an async byte stream to `destination` in bounded chunks.
///
/// The stream must deliver exactly `expected_size` bytes. Ending short or
/// running past that size is an error, so a truncated download is never
/// imported as a complete PDF.
async fn stream_to_file(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    destination: &Path,
    expected_size: u64,
) -> Result<u64> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut file = tokio::fs::File::create(destination)
        .await
        .with_context(|| format!("writing {}", destination.display()))?;
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut written = 0u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .await
            .map_err(|error| anyhow!("download failed: {error}"))?;
        if read == 0 {
            break;
        }
        written += read as u64;
        if written > expected_size {
            bail!("download exceeded the expected {expected_size} bytes");
        }
        file.write_all(&buffer[..read])
            .await
            .with_context(|| format!("writing {}", destination.display()))?;
    }
    if written != expected_size {
        bail!("download ended after {written} of {expected_size} bytes");
    }
    file.flush()
        .await
        .with_context(|| format!("writing {}", destination.display()))?;
    Ok(written)
}

/// Copy file contents with plain reads and writes.
///
/// `std::fs::copy` uses `fcopyfile` on macOS, which an NFS mount such as
/// hf-mount rejects with `EPERM`, leaving an empty destination behind.
fn copy_file(source: &Path, destination: &Path) -> std::io::Result<u64> {
    use std::io::{Read, Write};

    let mut reader = fs::File::open(source)?;
    let mut writer = fs::File::create(destination)?;
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut copied = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        copied += read as u64;
    }
    writer.flush()?;
    Ok(copied)
}

/// Fill `buffer` from `reader` until it is full or the file ends, returning how
/// many bytes were read.
fn read_full(reader: &mut fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;

    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

/// A hidden sibling path to write an object through before renaming it into
/// place. The sequence keeps concurrent writes to the same key apart.
fn staging_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("object"),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Cheap change fingerprint for a mounted file: size plus modification time.
fn object_meta(key: String, metadata: &fs::Metadata) -> ObjectMeta {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    ObjectMeta {
        key,
        etag: format!(
            "local-{:x}-{:x}.{:x}",
            metadata.len(),
            modified.as_secs(),
            modified.subsec_nanos()
        ),
        size: metadata.len(),
    }
}

/// A configured bucket: object keys plus the adapter that stores them.
#[derive(Clone)]
pub(super) struct Bucket {
    config: BucketConfig,
    store: ObjectStore,
}

impl Bucket {
    /// Build the bucket described by `config`: the local mount when one is
    /// configured, the S3 adapter otherwise.
    pub fn from_config(config: BucketConfig) -> Self {
        if config.is_mounted() {
            return Self {
                store: ObjectStore::Local(LocalStore::new(config.mount_path.trim())),
                config,
            };
        }
        Self::s3(config)
    }

    pub fn s3(config: BucketConfig) -> Self {
        Self {
            store: ObjectStore::S3(S3Store::new(config.clone())),
            config,
        }
    }

    /// The S3 adapter pointed at a different endpoint, for tests against a
    /// local S3-compatible server.
    #[cfg(test)]
    pub fn s3_at(config: BucketConfig, endpoint: impl Into<String>) -> Self {
        Self {
            store: ObjectStore::S3(S3Store::with_endpoint(config.clone(), endpoint)),
            config,
        }
    }

    pub fn config(&self) -> &BucketConfig {
        &self.config
    }

    pub fn key_for(&self, file_name: &str) -> String {
        self.config.object_key(file_name)
    }

    pub async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>> {
        self.store.list(prefix).await
    }

    pub async fn head(&self, key: &str) -> Result<Option<ObjectMeta>> {
        self.store.head(key).await
    }

    pub async fn download_to_file(
        &self,
        key: &str,
        destination: &Path,
        expected_size: u64,
    ) -> Result<u64> {
        self.store
            .download_to_file(key, destination, expected_size)
            .await
    }

    pub async fn put_file(&self, key: &str, path: &Path) -> Result<ObjectMeta> {
        self.store.put_file(key, path).await
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        self.store.delete(key).await
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.store.copy(from, to).await
    }

    pub async fn same_object(&self, left: &ObjectMeta, right: &ObjectMeta) -> Result<bool> {
        self.store.same_object(left, right).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_store_round_trips_objects() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path());

        let meta = store.put("pdfs/a.pdf", b"one").unwrap();
        assert_eq!(meta.key, "pdfs/a.pdf");
        assert_eq!(meta.size, 3);
        assert_eq!(store.get("pdfs/a.pdf").unwrap(), b"one");
        assert_eq!(store.head("pdfs/a.pdf").unwrap().etag, meta.etag);
        assert!(store.head("pdfs/missing.pdf").is_none());

        store.copy("pdfs/a.pdf", "pdfs/nested/b.pdf").unwrap();
        assert_eq!(store.get("pdfs/nested/b.pdf").unwrap(), b"one");
        let keys: Vec<_> = store
            .list("pdfs/")
            .unwrap()
            .into_iter()
            .map(|object| object.key)
            .collect();
        assert_eq!(keys, vec!["pdfs/a.pdf", "pdfs/nested/b.pdf"]);

        store.delete("pdfs/a.pdf").unwrap();
        // Deletes are idempotent, like S3.
        store.delete("pdfs/a.pdf").unwrap();
        assert_eq!(store.list("").unwrap().len(), 1);
        assert!(store.head("pdfs/a.pdf").is_none());
    }

    #[tokio::test]
    async fn stream_to_file_rejects_truncated_or_oversized_streams() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("download.pdf");

        let mut short = &b"abc"[..];
        assert!(stream_to_file(&mut short, &destination, 4).await.is_err());

        let mut exact = &b"abcd"[..];
        assert_eq!(
            stream_to_file(&mut exact, &destination, 4).await.unwrap(),
            4
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"abcd");

        let mut long = &b"abcde"[..];
        assert!(stream_to_file(&mut long, &destination, 4).await.is_err());
    }

    #[test]
    fn local_download_rejects_a_size_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path());
        store.put("books/a.pdf", b"abc").unwrap();
        let destination = dir.path().join("out.pdf");

        assert!(
            store
                .download_to_file("books/a.pdf", &destination, 4)
                .is_err()
        );
        assert!(!destination.exists());
        assert_eq!(
            store
                .download_to_file("books/a.pdf", &destination, 3)
                .unwrap(),
            3
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"abc");
    }

    #[test]
    fn local_put_file_copies_into_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path().join("bucket"));
        let source = dir.path().join("source.pdf");
        let bytes = b"%PDF-1.4 probe";
        std::fs::write(&source, bytes).unwrap();

        let meta = store.put_file("books/a.pdf", &source).unwrap();

        assert_eq!(meta.size, bytes.len() as u64);
        assert_eq!(store.get("books/a.pdf").unwrap(), bytes);
        store.copy("books/a.pdf", "books/b.pdf").unwrap();
        assert_eq!(store.get("books/b.pdf").unwrap(), bytes);
    }

    #[test]
    fn local_list_honors_the_prefix_and_skips_hidden_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path());
        store.put("pdfs/a.pdf", b"a").unwrap();
        store.put("pdfs/deep/b.pdf", b"b").unwrap();
        store.put("other/c.pdf", b"c").unwrap();
        std::fs::write(dir.path().join("pdfs/.staging"), b"tmp").unwrap();
        std::fs::write(dir.path().join(".hidden.pdf"), b"hidden").unwrap();

        let keys: Vec<_> = store
            .list("pdfs/")
            .unwrap()
            .into_iter()
            .map(|object| object.key)
            .collect();
        assert_eq!(keys, vec!["pdfs/a.pdf", "pdfs/deep/b.pdf"]);
        assert_eq!(store.list("").unwrap().len(), 3);
    }

    #[test]
    fn a_configured_mount_selects_the_local_store() {
        let dir = tempfile::tempdir().unwrap();
        let config = BucketConfig {
            mount: true,
            mount_path: dir.path().display().to_string(),
            prefix: "pdfs".into(),
            ..Default::default()
        };
        let bucket = Bucket::from_config(config);
        assert!(matches!(bucket.store, ObjectStore::Local(_)));
        // The bucket prefix does not apply to a mount.
        assert_eq!(bucket.key_for("book.pdf"), "book.pdf");
    }

    #[test]
    fn copying_a_mounted_object_onto_itself_keeps_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path());
        store.put("books/a.pdf", b"content").unwrap();

        store.copy("books/a.pdf", "books/a.pdf").unwrap();
        assert_eq!(store.get("books/a.pdf").unwrap(), b"content");
    }

    #[test]
    fn mounted_content_comparison_ignores_the_modification_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path());
        let original = store.put("a.pdf", b"same bytes").unwrap();
        store.copy("a.pdf", "b.pdf").unwrap();
        let copy = store.head("b.pdf").unwrap();
        // The copy's mtime-derived etag can differ, but the bytes match.
        assert!(store.same_content("a.pdf", "b.pdf").unwrap());

        store.put("c.pdf", b"other byte").unwrap();
        assert!(!store.same_content(&original.key, "c.pdf").unwrap());

        // Objects that resolve to the same path are trivially equal.
        assert!(store.same_content(&copy.key, "b.pdf").unwrap());
    }
}
