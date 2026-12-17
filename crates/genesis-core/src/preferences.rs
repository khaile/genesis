//! Durable application preferences.
//!
//! Preferences are the small, user-editable configuration values that are not
//! part of the library: the bucket connection and the interface font. They live
//! in the same SQLite file as the library, but behind their own handle so the
//! app never has to see the database adapter.

use anyhow::Result;

use crate::db::Db;

/// Handle for reading and writing durable preferences.
#[derive(Clone)]
pub struct Preferences {
    db: Db,
}

impl Preferences {
    /// Wrap a database handle as the preferences store.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Read a stored preference, or `None` when unset.
    pub fn get(&self, key: &str) -> Result<Option<String>> {
        self.db.setting(key)
    }

    /// Store a preference value, replacing any previous one.
    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db.set_setting(key, value)
    }

    /// Preferences backed by a private in-memory database, for tests.
    pub fn open_in_memory() -> Result<Self> {
        Ok(Self::new(Db::open_in_memory()?))
    }
}
