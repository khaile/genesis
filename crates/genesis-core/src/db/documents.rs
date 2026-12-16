//! Document, reading-state, and settings queries.

use super::*;

impl Db {
    pub fn list_library(&self) -> Result<Vec<LibraryEntry>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT d.id, d.title, d.file_name, d.local_path, d.size_bytes, d.page_count,
                    d.remote_key, d.created_at, d.updated_at, d.last_opened_at,
                    COALESCE(r.page, 0), COALESCE(r.zoom, 1.0), COALESCE(r.updated_at, 0)
             FROM documents d
             LEFT JOIN reading_state r ON r.document_id = d.id
             ORDER BY COALESCE(d.last_opened_at, 0) DESC, d.title COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(LibraryEntry {
                document: document_from_row(row)?,
                reading: ReadingState {
                    page: row.get::<_, i64>(10)?.max(0) as u32,
                    zoom: row.get(11)?,
                    updated_at: row.get(12)?,
                },
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_document(&self, id: &str) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at
             FROM documents WHERE id = ?1",
        )?;
        Ok(stmt.query_row([id], document_from_row).optional()?)
    }

    pub fn find_document_by_remote_key(&self, key: &str) -> Result<Option<Document>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, title, file_name, local_path, size_bytes, page_count, remote_key,
                    created_at, updated_at, last_opened_at
             FROM documents WHERE remote_key = ?1",
        )?;
        Ok(stmt.query_row([key], document_from_row).optional()?)
    }

    /// Insert a document, or refresh the metadata of an existing one while
    /// preserving its last-opened timestamp.
    pub fn upsert_document(&self, doc: &Document) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO documents
                (id, title, file_name, local_path, size_bytes, page_count, remote_key,
                 created_at, updated_at, last_opened_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                file_name = excluded.file_name,
                local_path = excluded.local_path,
                size_bytes = excluded.size_bytes,
                page_count = COALESCE(excluded.page_count, documents.page_count),
                remote_key = COALESCE(excluded.remote_key, documents.remote_key),
                updated_at = excluded.updated_at",
            params![
                doc.id,
                doc.title,
                doc.file_name,
                doc.local_path,
                doc.size_bytes as i64,
                doc.page_count.map(|p| p as i64),
                doc.remote_key,
                doc.created_at,
                doc.updated_at,
                doc.last_opened_at,
            ],
        )?;
        Ok(())
    }

    pub fn set_page_count(&self, id: &str, page_count: u32) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET page_count = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, page_count as i64, now_unix()],
        )?;
        Ok(())
    }

    pub fn set_remote_key(&self, id: &str, remote_key: Option<&str>) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET remote_key = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, remote_key, now_unix()],
        )?;
        Ok(())
    }

    pub fn touch_opened(&self, id: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE documents SET last_opened_at = ?2 WHERE id = ?1",
            params![id, now_unix()],
        )?;
        Ok(())
    }

    pub fn reading_state(&self, id: &str) -> Result<ReadingState> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT page, zoom, updated_at FROM reading_state WHERE document_id = ?1")?;
        Ok(stmt
            .query_row([id], |row| {
                Ok(ReadingState {
                    page: row.get::<_, i64>(0)?.max(0) as u32,
                    zoom: row.get(1)?,
                    updated_at: row.get(2)?,
                })
            })
            .optional()?
            .unwrap_or_default())
    }

    pub fn save_reading_state(&self, id: &str, page: u32, zoom: f32) -> Result<()> {
        let now = now_unix();
        self.lock().execute(
            "INSERT INTO reading_state (document_id, page, zoom, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(document_id) DO UPDATE SET
                page = excluded.page,
                zoom = excluded.zoom,
                updated_at = excluded.updated_at",
            params![id, page as i64, zoom, now],
        )?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        Ok(stmt.query_row([key], |row| row.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}
