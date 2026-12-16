//! Schema migrations, one version at a time.

use super::*;

pub(super) fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS documents (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                file_name TEXT NOT NULL,
                local_path TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                page_count INTEGER,
                remote_key TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                last_opened_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS documents_last_opened
                ON documents (last_opened_at DESC);
            CREATE INDEX IF NOT EXISTS documents_remote_key
                ON documents (remote_key);

            CREATE TABLE IF NOT EXISTS reading_state (
                document_id TEXT PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
                page INTEGER NOT NULL DEFAULT 0,
                zoom REAL NOT NULL DEFAULT 1.0,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sync_state (
                object_key TEXT PRIMARY KEY,
                etag TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                local_path TEXT,
                synced_at INTEGER NOT NULL
            );

            PRAGMA user_version = 1;",
        )?;
        tx.commit()?;
    }
    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS bookmarks (
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                page INTEGER NOT NULL,
                label TEXT,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (document_id, page)
            );
            CREATE INDEX IF NOT EXISTS bookmarks_document
                ON bookmarks (document_id, page);
            PRAGMA user_version = 2;",
        )?;
        tx.commit()?;
    }
    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS deleted_objects (
                object_key TEXT PRIMARY KEY,
                deleted_at INTEGER NOT NULL
            );
            PRAGMA user_version = 3;",
        )?;
        tx.commit()?;
    }
    if version < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS pending_renames (
                document_id TEXT PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
                old_key TEXT NOT NULL,
                new_key TEXT NOT NULL
            );
            PRAGMA user_version = 4;",
        )?;
        tx.commit()?;
    }
    Ok(())
}
