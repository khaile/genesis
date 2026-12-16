use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::BaseDirs;

/// Filesystem locations owned by the application.
///
/// Everything lives under the platform's data/cache directories:
///
/// - macOS: `~/Library/Application Support/Genesis` and `~/Library/Caches/Genesis`
/// - Linux: `$XDG_DATA_HOME/genesis` and `$XDG_CACHE_HOME/genesis`
#[derive(Clone, Debug)]
pub struct AppPaths {
    /// Root for durable application state (database, imported PDFs).
    pub data_dir: PathBuf,
    /// Where imported and synced PDFs are stored.
    pub library_dir: PathBuf,
    /// Cached cover thumbnails, one PNG per document.
    pub covers_dir: PathBuf,
    /// SQLite database with documents and reading positions.
    pub db_path: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        let base = BaseDirs::new().context("could not determine the home directory")?;
        let data_dir = base.data_dir().join("genesis");
        let library_dir = data_dir.join("library");
        let covers_dir = base.cache_dir().join("genesis").join("covers");
        let db_path = data_dir.join("genesis.db");

        std::fs::create_dir_all(&library_dir)
            .with_context(|| format!("creating {}", library_dir.display()))?;
        std::fs::create_dir_all(&covers_dir)
            .with_context(|| format!("creating {}", covers_dir.display()))?;
        migrate_legacy_db(&data_dir, &db_path)?;
        restrict_permissions(&data_dir)?;

        Ok(Self {
            data_dir,
            library_dir,
            covers_dir,
            db_path,
        })
    }
}

/// Older builds stored the library in `genesis.sqlite3`. Rename it, with any
/// SQLite sidecar files, so upgrading keeps the existing library.
fn migrate_legacy_db(data_dir: &Path, db_path: &Path) -> Result<()> {
    let legacy = data_dir.join("genesis.sqlite3");
    if db_path.exists() || !legacy.exists() {
        return Ok(());
    }
    std::fs::rename(&legacy, db_path)
        .with_context(|| format!("renaming {} to {}", legacy.display(), db_path.display()))?;
    for suffix in ["-wal", "-shm"] {
        let from = data_dir.join(format!("genesis.sqlite3{suffix}"));
        if from.exists() {
            let to = data_dir.join(format!("genesis.db{suffix}"));
            std::fs::rename(&from, &to)
                .with_context(|| format!("renaming {} to {}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

/// The database stores bucket credentials, so keep it private to the user.
fn restrict_permissions(path: &std::path::Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("securing {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::migrate_legacy_db;

    #[test]
    fn migrates_the_legacy_database_name() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("genesis.sqlite3");
        std::fs::write(&legacy, b"library").unwrap();
        std::fs::write(dir.path().join("genesis.sqlite3-wal"), b"wal").unwrap();
        let db = dir.path().join("genesis.db");

        migrate_legacy_db(dir.path(), &db).unwrap();

        assert!(!legacy.exists());
        assert_eq!(std::fs::read(&db).unwrap(), b"library");
        assert!(dir.path().join("genesis.db-wal").exists());
    }

    #[test]
    fn keeps_an_existing_database() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("genesis.sqlite3"), b"old").unwrap();
        std::fs::write(dir.path().join("genesis.db"), b"new").unwrap();
        let db = dir.path().join("genesis.db");

        migrate_legacy_db(dir.path(), &db).unwrap();

        assert_eq!(std::fs::read(&db).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dir.path().join("genesis.sqlite3")).unwrap(),
            b"old"
        );
    }
}
