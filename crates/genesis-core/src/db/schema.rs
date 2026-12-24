//! Schema migrations, one version at a time.

use anyhow::Result;
use rusqlite::Connection;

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
    if version < 5 {
        let tx = conn.transaction()?;
        // One library can hold documents from several buckets. `bucket` is the
        // scope id (`s3:<namespace>/<bucket>` or `mount:<folder>`); the journal
        // tables carry it too so retries never touch another bucket's objects.
        tx.execute_batch(
            "ALTER TABLE documents ADD COLUMN bucket TEXT;
            CREATE INDEX IF NOT EXISTS documents_bucket ON documents (bucket);

            CREATE TABLE sync_state_v5 (
                bucket TEXT NOT NULL,
                object_key TEXT NOT NULL,
                etag TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                local_path TEXT,
                synced_at INTEGER NOT NULL,
                PRIMARY KEY (bucket, object_key)
            );
            INSERT INTO sync_state_v5
                (bucket, object_key, etag, size_bytes, local_path, synced_at)
                SELECT '', object_key, etag, size_bytes, local_path, synced_at
                FROM sync_state;
            DROP TABLE sync_state;
            ALTER TABLE sync_state_v5 RENAME TO sync_state;

            CREATE TABLE deleted_objects_v5 (
                bucket TEXT NOT NULL,
                object_key TEXT NOT NULL,
                deleted_at INTEGER NOT NULL,
                PRIMARY KEY (bucket, object_key)
            );
            INSERT INTO deleted_objects_v5 (bucket, object_key, deleted_at)
                SELECT '', object_key, deleted_at FROM deleted_objects;
            DROP TABLE deleted_objects;
            ALTER TABLE deleted_objects_v5 RENAME TO deleted_objects;

            PRAGMA user_version = 5;",
        )?;
        tx.commit()?;
    }
    if version < 6 {
        let tx = conn.transaction()?;
        // Bucket views and sync-record checks join on `local_path`.
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS documents_local_path ON documents (local_path);
            CREATE INDEX IF NOT EXISTS sync_state_bucket_local_path
                ON sync_state (bucket, local_path);
            PRAGMA user_version = 6;",
        )?;
        tx.commit()?;
    }
    if version < 7 {
        let tx = conn.transaction()?;
        // A highlight is a colored glyph range on one page. The passage text
        // is kept so the highlight survives a text layer that shifts.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS highlights (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                page INTEGER NOT NULL,
                start_glyph INTEGER NOT NULL,
                end_glyph INTEGER NOT NULL,
                color TEXT NOT NULL,
                text TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS highlights_document_page
                ON highlights (document_id, page);
            PRAGMA user_version = 7;",
        )?;
        tx.commit()?;
    }
    if version < 8 {
        let tx = conn.transaction()?;
        // Local labels grouping documents. A category is just a name on the
        // documents that carry it (NOCASE, so spellings differ only in case
        // are one category); it disappears when its last document loses it.
        // Kept in the database only: categories are not synced to the bucket.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS document_categories (
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                category TEXT NOT NULL COLLATE NOCASE,
                PRIMARY KEY (document_id, category)
            );
            CREATE INDEX IF NOT EXISTS document_categories_category
                ON document_categories (category);
            PRAGMA user_version = 8;",
        )?;
        tx.commit()?;
    }
    if version < 9 {
        let tx = conn.transaction()?;
        // A category's color, kept apart from its name so renaming a category
        // does not recolor it. Names compare case-insensitively, like the
        // categories themselves. Rows are created with the category and
        // carried over on rename.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS category_colors (
                category TEXT PRIMARY KEY COLLATE NOCASE,
                hue INTEGER NOT NULL
            );
            PRAGMA user_version = 9;",
        )?;
        tx.commit()?;
    }
    if version < 10 {
        let tx = conn.transaction()?;
        // An annotation is drawn as a filled highlight or as an underline;
        // older rows are all filled highlights.
        tx.execute_batch(
            "ALTER TABLE highlights ADD COLUMN style TEXT NOT NULL DEFAULT 'highlight';
            PRAGMA user_version = 10;",
        )?;
        tx.commit()?;
    }
    if version < 11 {
        let tx = conn.transaction()?;
        // A bucket key names one live document. Drop the binding from every
        // extra row before enforcing it. Keep the latest registration because
        // it is the one that observed the current bytes at the object key.
        tx.execute_batch(
            "UPDATE documents
             SET remote_key = NULL
             WHERE remote_key IS NOT NULL
               AND rowid NOT IN (
                   SELECT MAX(rowid) FROM documents
                   WHERE remote_key IS NOT NULL
                   GROUP BY IFNULL(bucket, ''), remote_key
               );
            CREATE UNIQUE INDEX IF NOT EXISTS documents_bucket_remote_key
                ON documents (bucket, remote_key)
                WHERE remote_key IS NOT NULL;
            PRAGMA user_version = 11;",
        )?;
        tx.commit()?;
    }
    if version < 12 {
        let tx = conn.transaction()?;
        // A queued deletion remembers the document that queued it and the
        // etag that document recorded for the object, so the worker can keep
        // an object another live document owns or one that was replaced.
        // SQLite has no `ADD COLUMN IF NOT EXISTS`, so inspect first: tests
        // and half-migrated databases can reach here with the columns present.
        let mut has_document_id = false;
        let mut has_expected_etag = false;
        {
            let mut stmt = tx.prepare("PRAGMA table_info(deleted_objects)")?;
            let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for column in columns {
                match column?.as_str() {
                    "document_id" => has_document_id = true,
                    "expected_etag" => has_expected_etag = true,
                    _ => {}
                }
            }
        }
        if !has_document_id {
            tx.execute_batch("ALTER TABLE deleted_objects ADD COLUMN document_id TEXT;")?;
        }
        if !has_expected_etag {
            tx.execute_batch("ALTER TABLE deleted_objects ADD COLUMN expected_etag TEXT;")?;
        }
        tx.execute_batch("PRAGMA user_version = 12;")?;
        tx.commit()?;
    }
    Ok(())
}
