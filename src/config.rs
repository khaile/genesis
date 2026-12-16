use anyhow::Result;

use crate::preferences::Preferences;

const KEY_NAMESPACE: &str = "bucket.namespace";
const KEY_BUCKET: &str = "bucket.name";
const KEY_PREFIX: &str = "bucket.prefix";
const KEY_ACCESS_KEY: &str = "bucket.access_key";
const KEY_SECRET_KEY: &str = "bucket.secret_key";
const KEY_AUTO_SYNC: &str = "bucket.auto_sync";

pub const DEFAULT_PREFIX: &str = "pdfs";

/// Connection settings for a Hugging Face Storage Bucket.
///
/// Buckets speak the S3 protocol through `https://<namespace>.s3.hf.co`. The
/// access key/secret pair is generated from a Hugging Face token ("Generate S3
/// credentials" in the token settings menu).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketConfig {
    /// Hugging Face user or organization that owns the bucket.
    pub namespace: String,
    /// Bucket name, without the namespace.
    pub bucket: String,
    /// Folder prefix inside the bucket used for PDFs.
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
    /// Sync at launch and periodically while Genesis is running.
    pub auto_sync: bool,
}

impl BucketConfig {
    /// Read the stored configuration, then apply environment overrides.
    ///
    /// - `HF_BUCKET` (`namespace/bucket`) or `GENESIS_BUCKET`
    /// - `HF_S3_ACCESS_KEY`, `HF_S3_SECRET_KEY`
    pub fn load(prefs: &Preferences) -> Result<Self> {
        let mut config = Self::from_preferences(prefs)?;

        if let Ok(value) = std::env::var("HF_BUCKET").or_else(|_| std::env::var("GENESIS_BUCKET"))
            && let Some((namespace, bucket)) = value.split_once('/')
        {
            config.namespace = namespace.trim().to_string();
            config.bucket = bucket.trim().to_string();
        }
        if let Ok(value) = std::env::var("HF_S3_ACCESS_KEY") {
            config.access_key = value;
        }
        if let Ok(value) = std::env::var("HF_S3_SECRET_KEY") {
            config.secret_key = value;
        }
        Ok(config)
    }

    pub fn from_preferences(prefs: &Preferences) -> Result<Self> {
        Ok(Self {
            namespace: prefs.get(KEY_NAMESPACE)?.unwrap_or_default(),
            bucket: prefs.get(KEY_BUCKET)?.unwrap_or_default(),
            prefix: prefs
                .get(KEY_PREFIX)?
                .unwrap_or_else(|| DEFAULT_PREFIX.to_string()),
            access_key: prefs.get(KEY_ACCESS_KEY)?.unwrap_or_default(),
            secret_key: prefs.get(KEY_SECRET_KEY)?.unwrap_or_default(),
            auto_sync: prefs.get(KEY_AUTO_SYNC)?.is_some_and(|value| value == "1"),
        })
    }

    pub fn save(&self, prefs: &Preferences) -> Result<()> {
        prefs.set(KEY_NAMESPACE, self.namespace.trim())?;
        prefs.set(KEY_BUCKET, self.bucket.trim())?;
        prefs.set(KEY_PREFIX, &normalize_prefix(&self.prefix))?;
        prefs.set(KEY_ACCESS_KEY, self.access_key.trim())?;
        prefs.set(KEY_SECRET_KEY, self.secret_key.trim())?;
        prefs.set(KEY_AUTO_SYNC, if self.auto_sync { "1" } else { "0" })?;
        Ok(())
    }

    /// The namespace-scoped S3 endpoint used by every request.
    pub fn endpoint(&self) -> String {
        format!("https://{}.s3.hf.co", self.namespace.trim())
    }

    /// Normalized object prefix (no leading or trailing slash; empty means root).
    pub fn normalized_prefix(&self) -> String {
        normalize_prefix(&self.prefix)
    }

    /// Full object key for a file name.
    pub fn object_key(&self, file_name: &str) -> String {
        let prefix = self.normalized_prefix();
        let file_name = file_name.trim_start_matches('/');
        if prefix.is_empty() {
            file_name.to_string()
        } else {
            format!("{prefix}/{file_name}")
        }
    }

    /// Human-readable `namespace/bucket` identifier.
    pub fn bucket_id(&self) -> String {
        format!("{}/{}", self.namespace.trim(), self.bucket.trim())
    }

    /// Check that every field required to talk to the bucket is present.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.namespace.trim().is_empty() {
            return Err("Bucket namespace is missing (your Hugging Face user or org).".into());
        }
        if self.bucket.trim().is_empty() {
            return Err("Bucket name is missing.".into());
        }
        if self.access_key.trim().is_empty() || self.secret_key.trim().is_empty() {
            return Err(
                "S3 credentials are missing. Generate them from a Hugging Face token and paste \
                 the access key and secret."
                    .into(),
            );
        }
        Ok(())
    }
}

pub fn normalize_prefix(prefix: &str) -> String {
    prefix.trim().trim_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_is_normalized() {
        assert_eq!(normalize_prefix("/pdfs/books/"), "pdfs/books");
        assert_eq!(normalize_prefix("  "), "");
    }

    #[test]
    fn object_keys_join_prefix_and_file_name() {
        let config = BucketConfig {
            prefix: "/pdfs/".into(),
            ..Default::default()
        };
        assert_eq!(config.object_key("book.pdf"), "pdfs/book.pdf");
        assert_eq!(config.object_key("/book.pdf"), "pdfs/book.pdf");

        let root = BucketConfig::default();
        assert_eq!(root.object_key("book.pdf"), "book.pdf");
    }

    #[test]
    fn endpoint_is_namespace_scoped() {
        let config = BucketConfig {
            namespace: "khai".into(),
            ..Default::default()
        };
        assert_eq!(config.endpoint(), "https://khai.s3.hf.co");
    }

    #[test]
    fn validation_reports_missing_fields() {
        assert!(BucketConfig::default().validate().is_err());
        let config = BucketConfig {
            namespace: "khai".into(),
            bucket: "books".into(),
            access_key: "HFAK".into(),
            secret_key: "secret".into(),
            ..Default::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn config_round_trips_through_preferences() {
        let prefs = Preferences::open_in_memory().unwrap();
        let config = BucketConfig {
            namespace: "khai".into(),
            bucket: "books".into(),
            prefix: "library".into(),
            access_key: "HFAK".into(),
            secret_key: "secret".into(),
            auto_sync: true,
        };
        config.save(&prefs).unwrap();
        assert_eq!(BucketConfig::from_preferences(&prefs).unwrap(), config);
    }
}
