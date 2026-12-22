//! Document category queries.
//!
//! A category is a name on the documents that carry it; there is no separate
//! category table, so a name exists exactly while some document has it. Names
//! compare case-insensitively through SQLite's `COLLATE NOCASE`, which folds
//! ASCII letters only: "Physics" and "physics" are one category and keep the
//! spelling they were first stored with, while non-ASCII case pairs ("Café",
//! "CAFÉ") stay distinct.
//!
//! Each category's display color lives in `category_colors`, keyed by name, so
//! renaming a category can carry its color over instead of rehashing the name.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::Db;

/// The starting hue of a category, derived from its name (FNV-1a) so the same
/// name starts the same color everywhere.
#[must_use]
pub fn default_category_hue(name: &str) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (hash % 360) as u32
}

impl Db {
    /// Every category in use, sorted case-insensitively.
    pub fn list_categories(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT category FROM document_categories ORDER BY category COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// A document's categories, sorted case-insensitively.
    pub fn document_categories(&self, document_id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT category FROM document_categories
             WHERE document_id = ?1 ORDER BY category COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([document_id], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Replace a document's categories with exactly `categories`. New names
    /// start with their default color.
    pub fn replace_document_categories(
        &self,
        document_id: &str,
        categories: &[String],
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM document_categories WHERE document_id = ?1",
            [document_id],
        )?;
        for category in categories {
            tx.execute(
                "INSERT INTO document_categories (document_id, category) VALUES (?1, ?2)
                 ON CONFLICT(document_id, category) DO NOTHING",
                params![document_id, category],
            )?;
            tx.execute(
                "INSERT INTO category_colors (category, hue) VALUES (?1, ?2)
                 ON CONFLICT(category) DO NOTHING",
                params![category, i64::from(default_category_hue(category))],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Rename a category everywhere, keeping its color. When `new` is already
    /// a category, the two merge onto the existing name (and its color).
    pub fn rename_category(&self, old: &str, new: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        if old.eq_ignore_ascii_case(new) {
            // Only the spelling changes, which the NOCASE primary keys see as
            // the same name, so plain updates cannot conflict.
            tx.execute(
                "UPDATE document_categories SET category = ?2 WHERE category = ?1",
                params![old, new],
            )?;
            tx.execute(
                "UPDATE category_colors SET category = ?2 WHERE category = ?1",
                params![old, new],
            )?;
        } else {
            let old_hue: Option<i64> = tx
                .query_row(
                    "SELECT hue FROM category_colors WHERE category = ?1",
                    [old],
                    |row| row.get(0),
                )
                .optional()?;
            let target_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM document_categories WHERE category = ?1)",
                [new],
                |row| row.get(0),
            )?;
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO document_categories (document_id, category)
                 SELECT document_id, ?2 FROM document_categories WHERE category = ?1",
                params![old, new],
            )?;
            let removed =
                tx.execute("DELETE FROM document_categories WHERE category = ?1", [old])?;
            // Carry the color only when the old category existed (a document
            // moved, or only its color row is left); renaming a stale name
            // must not plant a color for a category that never existed.
            if !target_exists && (old_hue.is_some() || inserted + removed > 0) {
                let hue = old_hue.unwrap_or_else(|| i64::from(default_category_hue(old)));
                tx.execute(
                    "INSERT INTO category_colors (category, hue) VALUES (?1, ?2)
                     ON CONFLICT(category) DO UPDATE SET hue = excluded.hue",
                    params![new, hue],
                )?;
            }
            tx.execute("DELETE FROM category_colors WHERE category = ?1", [old])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Every stored category color, keyed by the stored spelling. It also
    /// holds names no document uses any more, so a re-created category keeps
    /// the color it had.
    pub fn category_colors(&self) -> Result<HashMap<String, u32>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT category, hue FROM category_colors")?;
        let rows = stmt.query_map([], |row| {
            let hue: i64 = row.get(1)?;
            Ok((row.get(0)?, hue.max(0) as u32 % 360))
        })?;
        Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
    }

    /// Remove a category from every document that has it, forgetting its color.
    pub fn delete_category(&self, category: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM document_categories WHERE category = ?1",
            [category],
        )?;
        tx.execute(
            "DELETE FROM category_colors WHERE category = ?1",
            [category],
        )?;
        tx.commit()?;
        Ok(())
    }
}

/// Every document's categories, keyed by document id, for the library list.
pub(super) fn categories_by_document(conn: &Connection) -> Result<HashMap<String, Vec<String>>> {
    let mut stmt = conn.prepare(
        "SELECT document_id, category FROM document_categories
         ORDER BY document_id, category COLLATE NOCASE",
    )?;
    let mut rows = stmt.query([])?;
    let mut by_document: HashMap<String, Vec<String>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let document_id: String = row.get(0)?;
        let name: String = row.get(1)?;
        by_document.entry(document_id).or_default().push(name);
    }
    Ok(by_document)
}
