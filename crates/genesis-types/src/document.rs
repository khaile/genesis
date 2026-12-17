//! Documents, reading progress, and bookmarks.

/// A PDF known to the app.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// Content hash, also used as the on-disk file stem.
    pub id: String,
    pub title: String,
    pub file_name: String,
    pub local_path: String,
    pub size_bytes: u64,
    pub page_count: Option<u32>,
    /// Object key in the Hugging Face bucket, when the file is synced.
    pub remote_key: Option<String>,
    /// Bucket this document belongs to (`s3:<namespace>/<bucket>` or
    /// `mount:<folder>`), so one library can hold several buckets without
    /// mixing them. `None` for documents imported before any bucket was set.
    pub bucket: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_opened_at: Option<i64>,
}

/// Where the reader left off in a document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadingState {
    pub page: u32,
    pub zoom: f32,
    pub updated_at: i64,
}

impl Default for ReadingState {
    fn default() -> Self {
        Self {
            page: 0,
            zoom: 1.0,
            updated_at: 0,
        }
    }
}

/// A document together with its reading progress, for the library list.
#[derive(Clone, Debug)]
pub struct LibraryEntry {
    pub document: Document,
    pub reading: ReadingState,
}

/// A page bookmarked by the reader.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub document_id: String,
    pub page: u32,
    pub label: Option<String>,
    pub created_at: i64,
}
