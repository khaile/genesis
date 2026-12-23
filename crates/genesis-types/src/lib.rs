//! Shared domain types for Genesis.
//!
//! The common vocabulary between the library, the PDF worker, and the UI.
//! This crate has no dependencies, so every layer can agree on the shape of a
//! document or a text glyph without pulling in SQLite, GPUI, or the rasterizer.

mod document;
mod highlight;
mod pdf;

pub use document::{Bookmark, Document, LibraryEntry, ReadingState};
pub use highlight::{AnnotationStyle, Highlight, HighlightColor, ranges_cover};
pub use pdf::{LinkTarget, PageLink, PageRect, SearchMatch, TextGlyph, TocEntry};
