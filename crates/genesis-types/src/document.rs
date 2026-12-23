//! Documents, reading progress, and bookmarks.

/// A PDF known to the app.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// Content hash, also used as the on-disk file stem.
    pub id: String,
    /// Display title, derived from the PDF metadata or the file name.
    pub title: String,
    /// File name on disk.
    pub file_name: String,
    /// Absolute path of the local PDF file.
    pub local_path: String,
    /// Size of the PDF in bytes.
    pub size_bytes: u64,
    /// Number of pages, once known.
    pub page_count: Option<u32>,
    /// Object key in the Hugging Face bucket, when the file is synced.
    pub remote_key: Option<String>,
    /// Bucket this document belongs to (`s3:<namespace>/<bucket>` or
    /// `mount:<folder>`), so one library can hold several buckets without
    /// mixing them. `None` for documents imported before any bucket was set.
    pub bucket: Option<String>,
    /// Creation time as a Unix timestamp.
    pub created_at: i64,
    /// Last-modified time as a Unix timestamp.
    pub updated_at: i64,
    /// When the document was last opened, if ever.
    pub last_opened_at: Option<i64>,
}

/// Where the reader left off in a document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReadingState {
    /// Zero-based page the reader is on.
    pub page: u32,
    /// Zoom multiplier of the page-area width.
    pub zoom: f32,
    /// When this progress was saved, as a Unix timestamp.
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
    /// The document itself.
    pub document: Document,
    /// Its saved reading progress.
    pub reading: ReadingState,
    /// Category names assigned to the document, sorted case-insensitively.
    pub categories: Vec<String>,
}

/// A page bookmarked by the reader.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    /// The bookmarked document's id.
    pub document_id: String,
    /// Zero-based bookmarked page.
    pub page: u32,
    /// Optional user label; unused by the current UI.
    pub label: Option<String>,
    /// When the bookmark was created, as a Unix timestamp.
    pub created_at: i64,
}
