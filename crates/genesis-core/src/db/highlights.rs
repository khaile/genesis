//! Highlight queries.

use anyhow::{Result, bail};
use genesis_types::{AnnotationStyle, Highlight, HighlightColor, ranges_cover};
use rusqlite::params;

use super::{Db, now_unix};

/// What one highlight toggle did.
#[derive(Clone, Debug, PartialEq)]
pub enum HighlightChange {
    /// An annotation was stored. Overlapping annotations of the same style
    /// kept every glyph outside the selection; only the selected glyphs took
    /// this color and style.
    Added(Highlight),
    /// Overlapping annotations of the same color and style were removed.
    Removed(usize),
}

/// Build a [`Highlight`] from a row in the column order [`Db::highlights`]
/// selects.
fn highlight_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Highlight> {
    let color: String = row.get(5)?;
    let style: String = row.get(8)?;
    Ok(Highlight {
        id: row.get(0)?,
        document_id: row.get(1)?,
        page: row.get::<_, i64>(2)?.max(0) as u32,
        start: row.get::<_, i64>(3)?.max(0) as usize,
        end: row.get::<_, i64>(4)?.max(0) as usize,
        // An unknown color (a newer version's palette, a hand-edited row)
        // still reads as a highlight, in the default color.
        color: HighlightColor::parse(&color).unwrap_or_default(),
        style: AnnotationStyle::parse(&style).unwrap_or_default(),
        text: row.get(6)?,
        created_at: row.get(7)?,
    })
}

impl Db {
    /// Every highlight of a document, ordered by page and position.
    pub fn highlights(&self, document_id: &str) -> Result<Vec<Highlight>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, document_id, page, start_glyph, end_glyph, color, text, created_at, style
             FROM highlights WHERE document_id = ?1
             ORDER BY page ASC, start_glyph ASC, end_glyph ASC",
        )?;
        let rows = stmt.query_map([document_id], highlight_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Toggle an annotation over `start..=end` on a page, drawn as `style`.
    ///
    /// If annotations of `color` and `style` already cover the whole range,
    /// they are removed. Otherwise the range is stored with them. An
    /// overlapping annotation of the same style keeps every glyph outside the
    /// range, so recoloring a sentence does not drop the rest of the
    /// paragraph; one of another style is left untouched, since a filled
    /// highlight and an underline can share glyphs. `text_for` supplies the
    /// passage of each range that is written, including a piece trimmed off an
    /// old annotation.
    #[expect(
        clippy::too_many_arguments,
        reason = "a toggle names its target, the glyph range, the look, and how to read the text"
    )]
    pub fn toggle_highlight(
        &self,
        document_id: &str,
        page: u32,
        start: usize,
        end: usize,
        color: HighlightColor,
        style: AnnotationStyle,
        text_for: impl Fn(usize, usize) -> String,
    ) -> Result<HighlightChange> {
        let (start, end) = (start.min(end), start.max(end));
        let created_at = now_unix();
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        let overlapping = {
            let mut stmt = tx.prepare(
                "SELECT id, color, style, start_glyph, end_glyph, created_at FROM highlights
                 WHERE document_id = ?1 AND page = ?2
                   AND start_glyph <= ?4 AND end_glyph >= ?3",
            )?;
            let rows = stmt.query_map(
                params![document_id, page as i64, start as i64, end as i64],
                |row| {
                    let stored: String = row.get(1)?;
                    let style: String = row.get(2)?;
                    Ok(StoredHighlight {
                        id: row.get(0)?,
                        // An unknown color reads as the default, so a click on
                        // the swatch it is drawn as removes or recolors it.
                        color: HighlightColor::parse(&stored).unwrap_or_default(),
                        style: AnnotationStyle::parse(&style).unwrap_or_default(),
                        start: row.get::<_, i64>(3)?.max(0) as usize,
                        end: row.get::<_, i64>(4)?.max(0) as usize,
                        created_at: row.get(5)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        // Only annotations of the same style are consumed by this toggle: a
        // filled highlight and an underline draw differently, so they can
        // cover the same glyphs.
        let overlapping: Vec<StoredHighlight> = overlapping
            .into_iter()
            .filter(|stored| stored.style == style)
            .collect();

        // Remove only when this color and style already cover the whole
        // selection. Selecting a paragraph that contains an annotation and
        // picking its color extends it instead of dropping it.
        let same_annotation = !overlapping.is_empty()
            && overlapping
                .iter()
                .all(|stored| stored.matches(color, style));
        if same_annotation {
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

        // Keep the glyphs the selection did not cover, then fold a piece of the
        // same color and style that touches the selection into it so an
        // extension is one row.
        let mut kept = Vec::new();
        let mut new_start = start;
        let mut new_end = end;
        for stored in &overlapping {
            for piece in stored.outside(start, end) {
                if piece.matches(color, style)
                    && ranges_touch(piece.start, piece.end, new_start, new_end)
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
                if piece.matches(color, style)
                    && ranges_touch(piece.start, piece.end, new_start, new_end)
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
            style,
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
            style,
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

    /// Replace every annotation of a document with `highlights`, as one step.
    ///
    /// Row ids are kept, so the restored rows are the same annotations they
    /// were saved from. Used to undo a change.
    pub fn replace_highlights(&self, document_id: &str, highlights: &[Highlight]) -> Result<()> {
        if let Some(foreign) = highlights
            .iter()
            .find(|highlight| highlight.document_id != document_id)
        {
            bail!(
                "annotation {} belongs to {}, not {document_id}",
                foreign.id,
                foreign.document_id
            );
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM highlights WHERE document_id = ?1",
            [document_id],
        )?;
        for highlight in highlights {
            tx.execute(
                "INSERT INTO highlights
                    (id, document_id, page, start_glyph, end_glyph, color, style, text, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    highlight.id,
                    document_id,
                    highlight.page as i64,
                    highlight.start as i64,
                    highlight.end as i64,
                    highlight.color.as_str(),
                    highlight.style.as_str(),
                    highlight.text,
                    highlight.created_at
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// One stored annotation while a toggle decides what to keep.
struct StoredHighlight {
    id: i64,
    color: HighlightColor,
    style: AnnotationStyle,
    start: usize,
    end: usize,
    created_at: i64,
}

impl StoredHighlight {
    /// Whether this annotation is drawn exactly as `color` in `style`.
    fn matches(&self, color: HighlightColor, style: AnnotationStyle) -> bool {
        self.color == color && self.style == style
    }

    /// The parts of this annotation that lie outside `start..=end`.
    fn outside(&self, start: usize, end: usize) -> Vec<KeptRange> {
        let mut pieces = Vec::new();
        if self.start < start {
            pieces.push(KeptRange {
                start: self.start,
                end: start - 1,
                color: self.color,
                style: self.style,
                created_at: self.created_at,
            });
        }
        if self.end > end {
            pieces.push(KeptRange {
                start: end.saturating_add(1),
                end: self.end,
                color: self.color,
                style: self.style,
                created_at: self.created_at,
            });
        }
        pieces
    }
}

/// A glyph range split off an overlapping annotation, still in its old color
/// and style.
struct KeptRange {
    start: usize,
    end: usize,
    color: HighlightColor,
    style: AnnotationStyle,
    created_at: i64,
}

impl KeptRange {
    /// Whether this piece is drawn exactly as `color` in `style`.
    fn matches(&self, color: HighlightColor, style: AnnotationStyle) -> bool {
        self.color == color && self.style == style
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
            (document_id, page, start_glyph, end_glyph, color, style, text, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            document_id,
            page as i64,
            range.start as i64,
            range.end as i64,
            range.color.as_str(),
            range.style.as_str(),
            text,
            range.created_at
        ],
    )?;
    Ok(())
}
