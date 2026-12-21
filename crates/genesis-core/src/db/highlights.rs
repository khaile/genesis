//! Highlight queries.

use anyhow::Result;
use genesis_types::{Highlight, HighlightColor, ranges_cover};
use rusqlite::params;

use super::{Db, now_unix};

/// What one highlight toggle did.
#[derive(Clone, Debug, PartialEq)]
pub enum HighlightChange {
    /// A highlight was stored. Overlapping highlights kept every glyph outside
    /// the selection; only the selected glyphs took this color.
    Added(Highlight),
    /// Overlapping highlights of the same color were removed.
    Removed(usize),
}

/// Build a [`Highlight`] from a row in the column order [`Db::highlights`]
/// selects.
fn highlight_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Highlight> {
    let color: String = row.get(5)?;
    Ok(Highlight {
        id: row.get(0)?,
        document_id: row.get(1)?,
        page: row.get::<_, i64>(2)?.max(0) as u32,
        start: row.get::<_, i64>(3)?.max(0) as usize,
        end: row.get::<_, i64>(4)?.max(0) as usize,
        // An unknown color (a newer version's palette, a hand-edited row)
        // still reads as a highlight, in the default color.
        color: HighlightColor::parse(&color).unwrap_or_default(),
        text: row.get(6)?,
        created_at: row.get(7)?,
    })
}

impl Db {
    /// Every highlight of a document, ordered by page and position.
    pub fn highlights(&self, document_id: &str) -> Result<Vec<Highlight>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, document_id, page, start_glyph, end_glyph, color, text, created_at
             FROM highlights WHERE document_id = ?1
             ORDER BY page ASC, start_glyph ASC, end_glyph ASC",
        )?;
        let rows = stmt.query_map([document_id], highlight_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Toggle a highlight over `start..=end` on a page.
    ///
    /// If highlights of `color` already cover the whole range, they are
    /// removed. Otherwise the range is stored in `color`. An overlapping
    /// highlight keeps every glyph outside the range, so recoloring a sentence
    /// does not drop the rest of the paragraph. `text_for` supplies the passage
    /// of each range that is written, including a piece trimmed off an old
    /// highlight.
    pub fn toggle_highlight(
        &self,
        document_id: &str,
        page: u32,
        start: usize,
        end: usize,
        color: HighlightColor,
        text_for: impl Fn(usize, usize) -> String,
    ) -> Result<HighlightChange> {
        let (start, end) = (start.min(end), start.max(end));
        let created_at = now_unix();
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        let overlapping = {
            let mut stmt = tx.prepare(
                "SELECT id, color, start_glyph, end_glyph, created_at FROM highlights
                 WHERE document_id = ?1 AND page = ?2
                   AND start_glyph <= ?4 AND end_glyph >= ?3",
            )?;
            let rows = stmt.query_map(
                params![document_id, page as i64, start as i64, end as i64],
                |row| {
                    let stored: String = row.get(1)?;
                    Ok(StoredHighlight {
                        id: row.get(0)?,
                        // An unknown color reads as the default, so a click on
                        // the swatch it is drawn as removes or recolors it.
                        color: HighlightColor::parse(&stored).unwrap_or_default(),
                        start: row.get::<_, i64>(2)?.max(0) as usize,
                        end: row.get::<_, i64>(3)?.max(0) as usize,
                        created_at: row.get(4)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        // Remove only when this color already covers the whole selection.
        // Selecting a paragraph that contains a highlight and picking its
        // color extends the highlight instead of dropping it.
        let same_color =
            !overlapping.is_empty() && overlapping.iter().all(|stored| stored.color == color);
        if same_color {
            let ranges: Vec<(usize, usize)> = overlapping
                .iter()
                .map(|stored| (stored.start, stored.end))
                .collect();
            if ranges_cover(&ranges, start, end) {
                for stored in &overlapping {
                    tx.execute("DELETE FROM highlights WHERE id = ?1", [stored.id])?;
                }
                tx.commit()?;
                return Ok(HighlightChange::Removed(overlapping.len()));
            }
        }

        for stored in &overlapping {
            tx.execute("DELETE FROM highlights WHERE id = ?1", [stored.id])?;
        }

        // Keep the glyphs the selection did not cover, then fold a same-color
        // piece that touches the selection into it so an extension is one row.
        let mut kept = Vec::new();
        let mut new_start = start;
        let mut new_end = end;
        for stored in &overlapping {
            for piece in stored.outside(start, end) {
                if piece.color == color && ranges_touch(piece.start, piece.end, new_start, new_end)
                {
                    new_start = new_start.min(piece.start);
                    new_end = new_end.max(piece.end);
                } else {
                    kept.push(piece);
                }
            }
        }
        let mut folded = true;
        while folded {
            folded = false;
            kept.retain(|piece| {
                if piece.color == color && ranges_touch(piece.start, piece.end, new_start, new_end)
                {
                    new_start = new_start.min(piece.start);
                    new_end = new_end.max(piece.end);
                    folded = true;
                    false
                } else {
                    true
                }
            });
        }

        for piece in &kept {
            insert_highlight(
                &tx,
                document_id,
                page,
                piece,
                &text_for(piece.start, piece.end),
            )?;
        }
        let added = KeptRange {
            start: new_start,
            end: new_end,
            color,
            created_at,
        };
        let added_text = text_for(new_start, new_end);
        insert_highlight(&tx, document_id, page, &added, &added_text)?;
        let highlight = Highlight {
            id: tx.last_insert_rowid(),
            document_id: document_id.to_string(),
            page,
            start: new_start,
            end: new_end,
            color,
            text: added_text,
            created_at,
        };
        tx.commit()?;
        Ok(HighlightChange::Added(highlight))
    }

    /// Remove one highlight by id; returns whether a row was removed.
    pub fn remove_highlight(&self, id: i64) -> Result<bool> {
        let removed = self
            .lock()
            .execute("DELETE FROM highlights WHERE id = ?1", [id])?;
        Ok(removed > 0)
    }
}

/// One stored highlight while a toggle decides what to keep.
struct StoredHighlight {
    id: i64,
    color: HighlightColor,
    start: usize,
    end: usize,
    created_at: i64,
}

/// A glyph range split off an overlapping highlight, still in its old color.
struct KeptRange {
    start: usize,
    end: usize,
    color: HighlightColor,
    created_at: i64,
}

impl StoredHighlight {
    /// The parts of this highlight that lie outside `start..=end`.
    fn outside(&self, start: usize, end: usize) -> Vec<KeptRange> {
        let mut pieces = Vec::new();
        if self.start < start {
            pieces.push(KeptRange {
                start: self.start,
                end: start - 1,
                color: self.color,
                created_at: self.created_at,
            });
        }
        if self.end > end {
            pieces.push(KeptRange {
                start: end.saturating_add(1),
                end: self.end,
                color: self.color,
                created_at: self.created_at,
            });
        }
        pieces
    }
}

/// Whether two inclusive ranges overlap or sit on adjacent glyphs.
fn ranges_touch(start: usize, end: usize, other_start: usize, other_end: usize) -> bool {
    start <= other_end.saturating_add(1) && other_start <= end.saturating_add(1)
}

fn insert_highlight(
    tx: &rusqlite::Transaction<'_>,
    document_id: &str,
    page: u32,
    range: &KeptRange,
    text: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO highlights
            (document_id, page, start_glyph, end_glyph, color, text, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            document_id,
            page as i64,
            range.start as i64,
            range.end as i64,
            range.color.as_str(),
            text,
            range.created_at
        ],
    )?;
    Ok(())
}
