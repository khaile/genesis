//! Durable application preferences.
//!
//! Preferences are the small, user-editable configuration values that are not
//! part of the library: the bucket connection and the interface font. They live
//! in the same SQLite file as the library, but behind their own handle so the
//! app never has to see the database adapter.

use anyhow::Result;
use rusqlite::Connection;

use crate::db::{self, Db};

/// Handle for reading and writing durable preferences.
#[derive(Clone)]
pub struct Preferences {
    db: Db,
}

/// A target for preference writes: the live store ([`Preferences`]) or an
/// atomic batch ([`PreferencesBatch`]) handed to [`Preferences::write_batch`].
pub trait PreferenceWriter {
    /// Store a preference value, replacing any previous one.
    fn set(&self, key: &str, value: &str) -> Result<()>;
}

impl PreferenceWriter for Preferences {
    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db.set_setting(key, value)
    }
}

/// The write handle of one [`Preferences::write_batch`] call.
///
/// Every write goes into that batch's transaction, and none of it is visible
/// to readers until the whole batch commits.
pub struct PreferencesBatch<'a> {
    conn: &'a Connection,
}

impl PreferenceWriter for PreferencesBatch<'_> {
    fn set(&self, key: &str, value: &str) -> Result<()> {
        db::set_setting_on(self.conn, key, value)
    }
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

    /// Run `write` as one atomic unit: every preference it writes through the
    /// batch is committed in a single `BEGIN IMMEDIATE ... COMMIT` transaction
    /// on one connection.
    ///
    /// If `write` fails, or a write or the commit fails (an I/O error or a
    /// full disk, for example), the transaction is rolled back and none of the
    /// batch's values become visible. Readers see either all of it or none.
    pub fn write_batch<T>(
        &self,
        write: impl FnOnce(&PreferencesBatch<'_>) -> Result<T>,
    ) -> Result<T> {
        self.db
            .transaction(|conn| write(&PreferencesBatch { conn }))
    }

    /// Preferences backed by a private in-memory database, for tests.
    pub fn open_in_memory() -> Result<Self> {
        Ok(Self::new(Db::open_in_memory()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_commits_every_value_together() {
        let prefs = Preferences::open_in_memory().unwrap();
        prefs
            .write_batch(|batch| {
                batch.set("one", "1")?;
                batch.set("two", "2")?;
                batch.set("one", "updated")?;
                Ok(())
            })
            .unwrap();

        assert_eq!(prefs.get("one").unwrap().as_deref(), Some("updated"));
        assert_eq!(prefs.get("two").unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn a_failed_batch_leaves_no_partial_writes() {
        let prefs = Preferences::open_in_memory().unwrap();
        prefs.set("existing", "before").unwrap();

        let result: Result<()> = prefs.write_batch(|batch| {
            batch.set("existing", "after")?;
            batch.set("fresh", "written")?;
            anyhow::bail!("simulated mid-batch write failure")
        });

        assert!(result.is_err(), "the batch failure must surface");
        assert_eq!(
            prefs.get("existing").unwrap().as_deref(),
            Some("before"),
            "a rolled-back batch must not keep its overwrite"
        );
        assert_eq!(
            prefs.get("fresh").unwrap(),
            None,
            "a rolled-back batch must not leave new keys behind"
        );
    }

    #[test]
    fn a_sql_write_error_mid_batch_rolls_back_the_earlier_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prefs.db");
        let prefs = Preferences::new(Db::open(&path).unwrap());
        prefs.set("existing", "before").unwrap();

        // Make the second write of the batch fail inside SQLite itself, the
        // way a full disk or an I/O error would.
        let other = Connection::open(&path).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER fail_mid_batch BEFORE INSERT ON settings
                 WHEN NEW.key = 'second'
                 BEGIN SELECT RAISE(ABORT, 'simulated mid-batch write failure'); END;",
            )
            .unwrap();

        let result = prefs.write_batch(|batch| {
            batch.set("existing", "after")?;
            batch.set("first", "written")?;
            batch.set("second", "boom")?;
            Ok(())
        });

        assert!(result.is_err(), "the SQLite write error must surface");
        assert_eq!(
            prefs.get("existing").unwrap().as_deref(),
            Some("before"),
            "the earlier overwrite must be rolled back"
        );
        assert_eq!(
            prefs.get("first").unwrap(),
            None,
            "an earlier insert in the failed batch must be rolled back"
        );
    }
}
