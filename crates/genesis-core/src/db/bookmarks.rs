//! Bookmark queries.

use super::now_unix;
use anyhow::{Result, bail};

use super::Db;
use genesis_types::Bookmark;
use rusqlite::params;

impl Db {
    /// All bookmarks of a document, ordered by page.
    pub fn bookmarks(&self, document_id: &str) -> Result<Vec<Bookmark>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT document_id, page, label, created_at
             FROM bookmarks WHERE document_id = ?1 ORDER BY page ASC",
        )?;
        let rows = stmt.query_map([document_id], |row| {
            Ok(Bookmark {
                document_id: row.get(0)?,
                page: row.get::<_, i64>(1)?.max(0) as u32,
                label: row.get(2)?,
                created_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Whether `page` of a document is bookmarked.
    pub fn is_bookmarked(&self, document_id: &str, page: u32) -> Result<bool> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM bookmarks WHERE document_id = ?1 AND page = ?2",
            params![document_id, page as i64],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Add or remove a bookmark on a page. Returns `true` if it was added.
    pub fn toggle_bookmark(&self, document_id: &str, page: u32) -> Result<bool> {
        let conn = self.lock();
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM bookmarks WHERE document_id = ?1 AND page = ?2)",
            params![document_id, page as i64],
            |row| row.get(0),
        )?;
        if exists {
            conn.execute(
                "DELETE FROM bookmarks WHERE document_id = ?1 AND page = ?2",
                params![document_id, page as i64],
            )?;
            Ok(false)
        } else {
            conn.execute(
                "INSERT INTO bookmarks (document_id, page, label, created_at)
                 VALUES (?1, ?2, NULL, ?3)",
                params![document_id, page as i64, now_unix()],
            )?;
            Ok(true)
        }
    }

    /// Remove any bookmark on a page.
    pub fn remove_bookmark(&self, document_id: &str, page: u32) -> Result<()> {
        self.lock().execute(
            "DELETE FROM bookmarks WHERE document_id = ?1 AND page = ?2",
            params![document_id, page as i64],
        )?;
        Ok(())
    }

    /// Replace every bookmark of a document with `bookmarks`, as one step.
    /// Used to undo a change.
    pub fn replace_bookmarks(&self, document_id: &str, bookmarks: &[Bookmark]) -> Result<()> {
        if let Some(foreign) = bookmarks
            .iter()
            .find(|bookmark| bookmark.document_id != document_id)
        {
            bail!(
                "bookmark on page {} belongs to {}, not {document_id}",
                foreign.page + 1,
                foreign.document_id
            );
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM bookmarks WHERE document_id = ?1",
            [document_id],
        )?;
        for bookmark in bookmarks {
            tx.execute(
                "INSERT INTO bookmarks (document_id, page, label, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    document_id,
                    bookmark.page as i64,
                    bookmark.label,
                    bookmark.created_at
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
