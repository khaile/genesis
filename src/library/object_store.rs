//! Bucket access behind the library seam.
//!
//! The sync engine only needs object operations, not S3 types. The S3 adapter
//! keeps the protocol details; the memory adapter gives tests a real seam
//! without a network.

#[cfg(test)]
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
};

use anyhow::{Result, anyhow, bail};
use s3::{Bucket as S3Bucket, Region, creds::Credentials};

use crate::config::BucketConfig;
#[cfg(test)]
use crate::import::sha256_hex;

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
    #[cfg(test)]
    Memory(MemoryStore),
}

impl ObjectStore {
    pub async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>> {
        match self {
            Self::S3(store) => store.list(prefix).await,
            #[cfg(test)]
            Self::Memory(store) => Ok(store.list(prefix)),
        }
    }

    pub async fn head(&self, key: &str) -> Result<Option<ObjectMeta>> {
        match self {
            Self::S3(store) => store.head(key).await,
            #[cfg(test)]
            Self::Memory(store) => Ok(store.head(key)),
        }
    }

    pub async fn get(&self, key: &str) -> Result<Vec<u8>> {
        match self {
            Self::S3(store) => store.get(key).await,
            #[cfg(test)]
            Self::Memory(store) => store.get(key),
        }
    }

    pub async fn put(&self, key: &str, bytes: &[u8]) -> Result<ObjectMeta> {
        match self {
            Self::S3(store) => store.put(key, bytes).await,
            #[cfg(test)]
            Self::Memory(store) => Ok(store.put(key, bytes)),
        }
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        match self {
            Self::S3(store) => store.delete(key).await,
            #[cfg(test)]
            Self::Memory(store) => store.delete(key),
        }
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        match self {
            Self::S3(store) => store.copy(from, to).await,
            #[cfg(test)]
            Self::Memory(store) => store.copy(from, to),
        }
    }
}

/// The S3 protocol adapter for a Hugging Face Storage Bucket.
#[derive(Clone)]
pub(super) struct S3Store {
    config: BucketConfig,
}

impl S3Store {
    pub fn new(config: BucketConfig) -> Self {
        Self { config }
    }

    fn bucket(&self) -> Result<Box<S3Bucket>> {
        let credentials = Credentials::new(
            Some(self.config.access_key.trim()),
            Some(self.config.secret_key.trim()),
            None,
            None,
            None,
        )
        .map_err(|error| anyhow!("invalid S3 credentials: {error}"))?;
        let region = Region::Custom {
            region: "us-east-1".to_string(),
            endpoint: self.config.endpoint(),
        };
        let bucket = S3Bucket::new(self.config.bucket.trim(), region, credentials)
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
            Ok((head, status)) if (200..300).contains(&status) => Ok(Some(ObjectMeta {
                key: key.to_string(),
                etag: head.e_tag.unwrap_or_default().trim_matches('"').to_string(),
                size: head.content_length.unwrap_or_default().max(0) as u64,
            })),
            Ok(_) => Ok(None),
            Err(s3::error::S3Error::HttpFailWithBody(404, _)) => Ok(None),
            Err(error) => Err(anyhow!("checking {key}: {error}")),
        }
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let bucket = self.bucket()?;
        let response = bucket
            .get_object(key)
            .await
            .map_err(|error| anyhow!("download failed: {error}"))?;
        if response.status_code() != 200 {
            bail!("download returned HTTP {}", response.status_code());
        }
        Ok(response.into_bytes().to_vec())
    }

    async fn put(&self, key: &str, bytes: &[u8]) -> Result<ObjectMeta> {
        let bucket = self.bucket()?;
        let response = bucket
            .put_object_with_content_type(key, bytes, "application/pdf")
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
        Ok(ObjectMeta {
            key: key.to_string(),
            etag,
            size: bytes.len() as u64,
        })
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let bucket = self.bucket()?;
        let response = bucket
            .delete_object(key)
            .await
            .map_err(|error| anyhow!("delete failed: {error}"))?;
        if !(200..300).contains(&response.status_code()) {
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
        if !(200..300).contains(&status) {
            bail!("copy returned HTTP {status}");
        }
        Ok(())
    }
}

/// In-memory bucket used by the library tests.
#[cfg(test)]
#[derive(Clone, Default)]
pub(super) struct MemoryStore {
    objects: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    fail_deletes: Arc<Mutex<HashSet<String>>>,
}

#[cfg(test)]
impl MemoryStore {
    fn list(&self, prefix: &str) -> Vec<ObjectMeta> {
        let objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, bytes)| ObjectMeta {
                key: key.clone(),
                etag: sha256_hex(bytes),
                size: bytes.len() as u64,
            })
            .collect()
    }

    fn head(&self, key: &str) -> Option<ObjectMeta> {
        let objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects.get(key).map(|bytes| ObjectMeta {
            key: key.to_string(),
            etag: sha256_hex(bytes),
            size: bytes.len() as u64,
        })
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        let objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow!("{key} is not in the bucket"))
    }

    fn put(&self, key: &str, bytes: &[u8]) -> ObjectMeta {
        let mut objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects.insert(key.to_string(), bytes.to_vec());
        ObjectMeta {
            key: key.to_string(),
            etag: sha256_hex(bytes),
            size: bytes.len() as u64,
        }
    }

    fn delete(&self, key: &str) -> Result<()> {
        let should_fail = self
            .fail_deletes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
        if should_fail {
            bail!("simulated delete failure for {key}");
        }
        let mut objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects.remove(key);
        Ok(())
    }

    fn copy(&self, from: &str, to: &str) -> Result<()> {
        let mut objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        let bytes = objects
            .get(from)
            .cloned()
            .ok_or_else(|| anyhow!("{from} is not in the bucket"))?;
        objects.insert(to.to_string(), bytes);
        Ok(())
    }

    pub fn keys(&self) -> Vec<String> {
        let objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects.keys().cloned().collect()
    }

    pub fn insert(&self, key: &str, bytes: Vec<u8>) {
        let mut objects = self.objects.lock().unwrap_or_else(|p| p.into_inner());
        objects.insert(key.to_string(), bytes);
    }

    pub fn fail_next_delete(&self, key: &str) {
        self.fail_deletes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_string());
    }
}

/// A configured bucket: object keys plus the adapter that stores them.
#[derive(Clone)]
pub(super) struct Bucket {
    config: BucketConfig,
    store: ObjectStore,
}

impl Bucket {
    pub fn s3(config: BucketConfig) -> Self {
        Self {
            store: ObjectStore::S3(S3Store::new(config.clone())),
            config,
        }
    }

    #[cfg(test)]
    pub fn memory(config: BucketConfig, store: MemoryStore) -> Self {
        Self {
            config,
            store: ObjectStore::Memory(store),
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

    pub async fn get(&self, key: &str) -> Result<Vec<u8>> {
        self.store.get(key).await
    }

    pub async fn put(&self, key: &str, bytes: &[u8]) -> Result<ObjectMeta> {
        self.store.put(key, bytes).await
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        self.store.delete(key).await
    }

    pub async fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.store.copy(from, to).await
    }
}
