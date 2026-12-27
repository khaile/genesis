//! Hugging Face bucket connection settings.

use anyhow::{Result, anyhow};
use std::result::Result as StdResult;

use crate::{
    message::Message,
    preferences::{PreferenceWriter, Preferences},
};

const KEY_NAMESPACE: &str = "bucket.namespace";
const KEY_BUCKET: &str = "bucket.name";
const KEY_PREFIX: &str = "bucket.prefix";
const KEY_MOUNT_PATH: &str = "bucket.mount_path";
const KEY_MOUNT: &str = "bucket.mount";
const KEY_ACCESS_KEY: &str = "bucket.access_key";
const KEY_SECRET_KEY: &str = "bucket.secret_key";
const KEY_AUTO_SYNC: &str = "bucket.auto_sync";

/// Folder prefix used for PDFs when none is configured.
pub const DEFAULT_PREFIX: &str = "pdfs";

/// Connection settings for a Hugging Face Storage Bucket.
///
/// By default buckets speak the S3 protocol through
/// `https://<namespace>.s3.hf.co`, with an access key/secret pair generated
/// from a Hugging Face token ("Generate S3 credentials" in the token settings
/// menu). With `mount` on, the bucket is reached through `mount_path`, a
/// folder where it is already mounted (for example by `hf-mount`), and the
/// library reads and writes that folder directly instead of going through S3.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketConfig {
    /// Hugging Face user or organization that owns the bucket.
    pub namespace: String,
    /// Bucket name, without the namespace.
    pub bucket: String,
    /// Folder prefix inside the bucket used for PDFs (bucket sync only).
    pub prefix: String,
    /// Sync through a local mount instead of the S3 API.
    pub mount: bool,
    /// Local folder where the bucket is mounted.
    pub mount_path: String,
    /// Hugging Face S3 access key for the bucket.
    pub access_key: String,
    /// Hugging Face S3 secret key.
    pub secret_key: String,
    /// Sync at launch and periodically while Genesis is running.
    pub auto_sync: bool,
}

impl BucketConfig {
    /// Read the stored configuration, then apply environment overrides.
    ///
    /// - `HF_BUCKET` (`namespace/bucket`) or `GENESIS_BUCKET`
    /// - `HF_S3_ACCESS_KEY`, `HF_S3_SECRET_KEY`
    /// - `HF_MOUNT` or `GENESIS_MOUNT` (a local mount of the bucket)
    pub fn load(prefs: &Preferences) -> Result<Self> {
        Ok(Self::from_preferences(prefs)?.apply_env(|name| std::env::var(name).ok()))
    }

    /// Lay the process environment over the stored settings. Environment values
    /// win, so a token exported by the shell never has to be pasted into the app.
    fn apply_env(mut self, env: impl Fn(&str) -> Option<String>) -> Self {
        if let Some((namespace, bucket)) = env_bucket(&env) {
            self.namespace = namespace;
            self.bucket = bucket;
        }
        if let Some(value) = env("HF_S3_ACCESS_KEY") {
            self.access_key = value;
        }
        if let Some(value) = env("HF_S3_SECRET_KEY") {
            self.secret_key = value;
        }
        if let Some(value) = env_mount_path(&env) {
            self.mount_path = value;
            self.mount = true;
        }
        self
    }

    /// The form values ready to persist: for every field the process
    /// environment overrides, the `stored` value is kept instead. Environment
    /// variables are transient runtime overrides and must never be copied into
    /// preferences just because the user saved another setting.
    #[must_use]
    pub fn without_env_overrides(self, stored: &Self) -> Self {
        self.without_env_overrides_in(stored, |name| std::env::var(name).ok())
    }

    fn without_env_overrides_in(
        mut self,
        stored: &Self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        if env_bucket(&env).is_some() {
            self.namespace = stored.namespace.clone();
            self.bucket = stored.bucket.clone();
        }
        if env("HF_S3_ACCESS_KEY").is_some() {
            self.access_key = stored.access_key.clone();
        }
        if env("HF_S3_SECRET_KEY").is_some() {
            self.secret_key = stored.secret_key.clone();
        }
        if env_mount_path(&env).is_some() {
            self.mount_path = stored.mount_path.clone();
            self.mount = stored.mount;
        }
        self
    }

    /// Read the stored configuration, without environment overrides.
    pub fn from_preferences(prefs: &Preferences) -> Result<Self> {
        let mount_path: String = prefs.get(KEY_MOUNT_PATH)?.unwrap_or_default();
        let mount = match prefs.get(KEY_MOUNT)? {
            Some(value) => pref_bool(&value),
            // Before the toggle existed, a folder meant mount mode.
            None => !mount_path.is_empty(),
        };
        Ok(Self {
            namespace: prefs.get(KEY_NAMESPACE)?.unwrap_or_default(),
            bucket: prefs.get(KEY_BUCKET)?.unwrap_or_default(),
            prefix: prefs
                .get(KEY_PREFIX)?
                .unwrap_or_else(|| DEFAULT_PREFIX.to_string()),
            mount,
            mount_path,
            access_key: prefs.get(KEY_ACCESS_KEY)?.unwrap_or_default(),
            secret_key: prefs.get(KEY_SECRET_KEY)?.unwrap_or_default(),
            auto_sync: prefs
                .get(KEY_AUTO_SYNC)?
                .is_some_and(|value| pref_bool(&value)),
        })
    }

    /// Persist this configuration, normalizing the prefix.
    ///
    /// Every field is written as given; callers saving a Settings form that
    /// may show environment overrides should pass it through
    /// [`BucketConfig::without_env_overrides`] first.
    ///
    /// `prefs` may be a live store or an atomic batch from
    /// [`Preferences::write_batch`]; with a batch, the writes become visible
    /// only when the surrounding save commits.
    pub fn save(&self, prefs: &impl PreferenceWriter) -> Result<()> {
        self.validate_for_save()
            .map_err(|err| anyhow!(err.to_string()))?;

        prefs.set(KEY_NAMESPACE, self.namespace.trim())?;
        prefs.set(KEY_BUCKET, self.bucket.trim())?;
        prefs.set(KEY_PREFIX, &normalize_prefix(&self.prefix))?;
        prefs.set(KEY_MOUNT_PATH, self.mount_path.trim())?;
        prefs.set(KEY_MOUNT, bool_pref(self.mount))?;
        prefs.set(KEY_ACCESS_KEY, self.access_key.trim())?;
        prefs.set(KEY_SECRET_KEY, self.secret_key.trim())?;
        prefs.set(KEY_AUTO_SYNC, bool_pref(self.auto_sync))?;
        Ok(())
    }

    /// Check the configuration constraints that must hold before settings are
    /// saved. An incomplete S3 setup may be saved and completed later, but a
    /// selected mount must already point to a real folder.
    pub fn validate_for_save(&self) -> StdResult<(), Message> {
        if self.mount { self.validate() } else { Ok(()) }
    }

    /// The namespace-scoped S3 endpoint used by every request.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("https://{}.s3.hf.co", self.namespace.trim())
    }

    /// Normalized object prefix (no leading or trailing slash; empty means root).
    #[must_use]
    pub fn normalized_prefix(&self) -> String {
        normalize_prefix(&self.prefix)
    }

    /// Prefix actually used for object keys. A mount is already the folder the
    /// user chose, so the bucket-sync prefix does not apply to it.
    #[must_use]
    pub fn effective_prefix(&self) -> String {
        if self.is_mounted() {
            String::new()
        } else {
            self.normalized_prefix()
        }
    }

    /// Full object key for a file name.
    #[must_use]
    pub fn object_key(&self, file_name: &str) -> String {
        let prefix = self.effective_prefix();
        let file_name = file_name.trim_start_matches('/');
        if prefix.is_empty() {
            file_name.to_string()
        } else {
            format!("{prefix}/{file_name}")
        }
    }

    /// Human-readable `namespace/bucket` identifier.
    #[must_use]
    pub fn bucket_id(&self) -> String {
        format!("{}/{}", self.namespace.trim(), self.bucket.trim())
    }

    /// Whether the bucket is reached through a local mount instead of S3.
    #[must_use]
    pub fn is_mounted(&self) -> bool {
        self.mount && !self.mount_path.trim().is_empty()
    }

    /// Human-readable location for status messages.
    #[must_use]
    pub fn location_label(&self) -> String {
        if self.is_mounted() {
            self.mount_path.trim().to_string()
        } else {
            self.bucket_id()
        }
    }

    /// Whether a bucket or a mounted folder is configured at all.
    #[must_use]
    pub fn has_target(&self) -> bool {
        self.is_mounted() || (!self.namespace.trim().is_empty() && !self.bucket.trim().is_empty())
    }

    /// Identity of the S3 bucket, stored on documents and journal entries.
    #[must_use]
    pub fn s3_scope_id(&self) -> String {
        format!("s3:{}", self.bucket_id())
    }

    /// Identity of the mounted folder, stored on documents and journal entries.
    #[must_use]
    pub fn mount_scope_id(&self) -> String {
        format!("mount:{}", self.mount_path.trim().trim_end_matches('/'))
    }

    /// Identity of the store this configuration talks to.
    #[must_use]
    pub fn scope_id(&self) -> String {
        if self.is_mounted() {
            self.mount_scope_id()
        } else {
            self.s3_scope_id()
        }
    }

    /// Check that every field required to reach the bucket is present.
    ///
    /// A mounted folder replaces the S3 endpoint and credentials entirely.
    /// Failures are locale-keyed [`Message`]s for the UI to render.
    pub fn validate(&self) -> StdResult<(), Message> {
        if self.mount {
            if self.mount_path.trim().is_empty() {
                return Err(Message::local("settings.validation.mount_missing", []));
            }
            let path = std::path::Path::new(self.mount_path.trim());
            if !path.is_dir() {
                return Err(Message::local(
                    "settings.validation.mount_invalid",
                    [("path", path.display().to_string())],
                ));
            }
            return Ok(());
        }
        if self.namespace.trim().is_empty() {
            return Err(Message::local("settings.validation.namespace_missing", []));
        }
        if self.bucket.trim().is_empty() {
            return Err(Message::local("settings.validation.bucket_missing", []));
        }
        if self.access_key.trim().is_empty() || self.secret_key.trim().is_empty() {
            return Err(Message::local(
                "settings.validation.credentials_missing",
                [],
            ));
        }
        Ok(())
    }
}

/// `namespace/bucket` supplied by `HF_BUCKET` or `GENESIS_BUCKET`, if usable.
fn env_bucket(env: &impl Fn(&str) -> Option<String>) -> Option<(String, String)> {
    let value = env("HF_BUCKET").or_else(|| env("GENESIS_BUCKET"))?;
    let (namespace, bucket) = value.split_once('/')?;
    Some((namespace.trim().to_string(), bucket.trim().to_string()))
}

/// Mount folder supplied by `HF_MOUNT` or `GENESIS_MOUNT`, if any.
fn env_mount_path(env: &impl Fn(&str) -> Option<String>) -> Option<String> {
    env("HF_MOUNT").or_else(|| env("GENESIS_MOUNT"))
}

/// Preferences store flags as `"1"` / `"0"`.
fn pref_bool(value: &str) -> bool {
    value == "1"
}

fn bool_pref(value: bool) -> &'static str {
    if value { "1" } else { "0" }
}

/// Trim a folder prefix to its bare form: no surrounding space or slashes.
#[must_use]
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
    fn a_mounted_folder_replaces_the_s3_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mounted = BucketConfig {
            mount: true,
            mount_path: dir.path().display().to_string(),
            ..Default::default()
        };
        assert!(mounted.is_mounted());
        assert_eq!(mounted.location_label(), dir.path().display().to_string());
        assert!(mounted.validate().is_ok());

        let missing = BucketConfig {
            mount: true,
            mount_path: dir.path().join("missing").display().to_string(),
            ..Default::default()
        };
        assert!(missing.validate().is_err());
    }

    #[test]
    fn environment_overrides_stored_settings() {
        let prefs = Preferences::open_in_memory().unwrap();
        BucketConfig {
            namespace: "stored".into(),
            bucket: "books".into(),
            prefix: "pdfs".into(),
            ..Default::default()
        }
        .save(&prefs)
        .unwrap();

        let loaded = BucketConfig::from_preferences(&prefs)
            .unwrap()
            .apply_env(|name| match name {
                "HF_MOUNT" => Some("/tmp/mounted".into()),
                _ => None,
            });

        assert_eq!(loaded.mount_path, "/tmp/mounted");
        assert!(loaded.mount, "HF_MOUNT selects the mount");
        // Stored values without an environment override are kept.
        assert_eq!(loaded.namespace, "stored");
        assert_eq!(loaded.prefix, "pdfs");
    }

    #[test]
    fn saving_a_form_keeps_environment_overrides_out_of_preferences() {
        let form = BucketConfig {
            namespace: "env-ns".into(),
            bucket: "env-bucket".into(),
            prefix: "/library/".into(),
            mount: true,
            mount_path: "/tmp/env-mount".into(),
            access_key: "env-key".into(),
            secret_key: "env-secret".into(),
            auto_sync: true,
        };
        let stored = BucketConfig {
            namespace: "stored-ns".into(),
            bucket: "stored-bucket".into(),
            prefix: "pdfs".into(),
            mount: false,
            mount_path: "/tmp/stored-mount".into(),
            access_key: "stored-key".into(),
            secret_key: "stored-secret".into(),
            auto_sync: false,
        };

        let saved = form
            .clone()
            .without_env_overrides_in(&stored, |name| match name {
                "HF_BUCKET" => Some("env-ns/env-bucket".into()),
                "HF_S3_ACCESS_KEY" => Some("env-key".into()),
                "HF_S3_SECRET_KEY" => Some("env-secret".into()),
                "HF_MOUNT" => Some("/tmp/env-mount".into()),
                _ => None,
            });

        // Fields the form alone controls are saved as edited.
        assert_eq!(saved.prefix, "/library/");
        assert!(saved.auto_sync);
        // Fields the environment supplies keep their stored values: the
        // overrides are transient and must not be copied into preferences.
        assert_eq!(saved.namespace, "stored-ns");
        assert_eq!(saved.bucket, "stored-bucket");
        assert_eq!(saved.access_key, "stored-key");
        assert_eq!(saved.secret_key, "stored-secret");
        assert!(!saved.mount);
        assert_eq!(saved.mount_path, "/tmp/stored-mount");

        // Without environment overrides the form is saved exactly as typed.
        let unchanged = form.clone().without_env_overrides_in(&stored, |_| None);
        assert_eq!(unchanged, form);

        // The GENESIS_* aliases override the same fields as HF_*.
        let genesis = form.clone().without_env_overrides_in(&stored, |name| {
            (name == "GENESIS_BUCKET").then(|| "genesis-ns/genesis-bucket".into())
        });
        assert_eq!(genesis.namespace, "stored-ns");
        assert_eq!(genesis.bucket, "stored-bucket");

        // A malformed HF_BUCKET is ignored by `apply_env`, so it must not
        // count as an override here either.
        let malformed = form.clone().without_env_overrides_in(&stored, |name| {
            (name == "HF_BUCKET").then(|| "no-slash".into())
        });
        assert_eq!(malformed, form);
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
        let mount = tempfile::tempdir().unwrap();
        let config = BucketConfig {
            namespace: "khai".into(),
            bucket: "books".into(),
            prefix: "library".into(),
            mount: true,
            mount_path: mount.path().display().to_string(),
            access_key: "HFAK".into(),
            secret_key: "secret".into(),
            auto_sync: true,
        };
        config.save(&prefs).unwrap();
        assert_eq!(BucketConfig::from_preferences(&prefs).unwrap(), config);
    }

    #[test]
    fn saving_mount_mode_without_a_folder_is_rejected_without_overwriting_settings() {
        let prefs = Preferences::open_in_memory().unwrap();

        let previous = BucketConfig {
            namespace: "khai".into(),
            bucket: "books".into(),
            access_key: "HFAK".into(),
            secret_key: "secret".into(),
            ..Default::default()
        };

        previous.save(&prefs).unwrap();

        let missing_mount = BucketConfig {
            namespace: "khai".into(),
            bucket: "books".into(),
            mount: true,
            ..Default::default()
        };

        assert!(missing_mount.save(&prefs).is_err());
        assert_eq!(BucketConfig::from_preferences(&prefs).unwrap(), previous);
    }
}
