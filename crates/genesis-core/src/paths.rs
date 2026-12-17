//! Application data and cache directories.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::brand;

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
    /// Locate the app directories for this platform, creating them.
    pub fn discover() -> Result<Self> {
        let data = dirs::data_dir().context("could not determine the data directory")?;
        let cache = dirs::cache_dir().context("could not determine the cache directory")?;
        let data_dir = data.join(brand::NAME);
        let library_dir = data_dir.join("library");
        let covers_dir = cache.join(brand::NAME).join("covers");
        let db_path = data_dir.join(format!("{}.db", brand::NAME));

        std::fs::create_dir_all(&library_dir)
            .with_context(|| format!("creating {}", library_dir.display()))?;
        std::fs::create_dir_all(&covers_dir)
            .with_context(|| format!("creating {}", covers_dir.display()))?;
        restrict_permissions(&data_dir)?;

        Ok(Self {
            data_dir,
            library_dir,
            covers_dir,
            db_path,
        })
    }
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
