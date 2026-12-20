//! Library view state: title search, paging, and covers.
//!
//! The library screen renders one page of rows. This module owns which rows are
//! visible, which covers have been requested, and which finished covers are
//! still wanted, so the view never sequences filter, prune, and request itself.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use anyhow::Result;
use gpui_kit::RenderImage;

use genesis_core::{db::LibraryEntry, library::Library, preferences::Preferences};
use genesis_pdf::thumbnails::{Thumbnail, ThumbnailEvents, ThumbnailService};

/// Documents shown on one library page in the list.
pub(crate) const PAGE_SIZE: usize = 10;
/// Preference key for the library layout.
const KEY_LAYOUT: &str = "ui.library_layout";

/// How the library shows documents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LibraryLayout {
    /// One document per row, with its details.
    #[default]
    List,
    /// Cover cards in a wrapping grid.
    Gallery,
}

impl LibraryLayout {
    /// The stored spelling of this layout.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Gallery => "gallery",
        }
    }

    /// Parse a stored value, accepting either case; `None` when unknown.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "list" => Some(Self::List),
            "gallery" => Some(Self::Gallery),
            _ => None,
        }
    }

    /// Read the stored layout, falling back to the list.
    pub(crate) fn load(prefs: &Preferences) -> Self {
        prefs
            .get(KEY_LAYOUT)
            .ok()
            .flatten()
            .and_then(|value| Self::parse(&value))
            .unwrap_or_default()
    }

    /// Persist this layout.
    pub(crate) fn save(self, prefs: &Preferences) -> Result<()> {
        prefs.set(KEY_LAYOUT, self.as_str())
    }
}

/// Where the view reads documents and asks for covers.
trait CoverSource {
    fn entries(&self) -> Vec<LibraryEntry>;
    fn cover_path(&self, document_id: &str) -> PathBuf;
    fn request_cover(&self, document_id: &str, path: PathBuf, cache_path: PathBuf);
}

/// The production cover source: the library and its thumbnail worker.
struct LibraryCovers {
    library: Library,
    service: ThumbnailService,
}

impl CoverSource for LibraryCovers {
    fn entries(&self) -> Vec<LibraryEntry> {
        self.library.entries().unwrap_or_default()
    }

    fn cover_path(&self, document_id: &str) -> PathBuf {
        self.library.cover_path(document_id)
    }

    fn request_cover(&self, document_id: &str, path: PathBuf, cache_path: PathBuf) {
        self.service.request(document_id, path, cache_path);
    }
}

/// Search, paging, and covers for the library screen.
pub(crate) struct LibraryView {
    source: Box<dyn CoverSource>,
    entries: Vec<LibraryEntry>,
    rows: Vec<LibraryEntry>,
    query: String,
    page: usize,
    /// Documents shown on one page; the gallery sizes it to the window.
    page_size: usize,
    layout: LibraryLayout,
    covers: HashMap<String, Arc<RenderImage>>,
    /// Covers requested from the worker and not delivered yet.
    requested: HashSet<String>,
}

impl LibraryView {
    /// Open the view and start the cover worker.
    pub(crate) fn start(library: Library) -> (Self, ThumbnailEvents) {
        let (service, events) = ThumbnailService::start();
        let mut view = Self::with_source(Box::new(LibraryCovers { library, service }));
        view.reload();
        (view, events)
    }

    fn with_source(source: Box<dyn CoverSource>) -> Self {
        Self {
            source,
            entries: Vec::new(),
            rows: Vec::new(),
            query: String::new(),
            page: 0,
            page_size: PAGE_SIZE,
            layout: LibraryLayout::default(),
            covers: HashMap::new(),
            requested: HashSet::new(),
        }
    }

    /// Every row matching the current search, across all pages.
    pub(crate) fn rows(&self) -> &[LibraryEntry] {
        &self.rows
    }

    /// Whether the library has any documents at all, before filtering.
    pub(crate) fn has_entries(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    pub(crate) fn page(&self) -> usize {
        self.page
    }

    pub(crate) fn page_count(&self) -> usize {
        self.rows.len().div_ceil(self.page_size).max(1)
    }

    /// Show `size` documents per page, keeping the page in range and the
    /// visible covers requested.
    pub(crate) fn set_page_size(&mut self, size: usize) {
        let size = size.max(1);
        if size == self.page_size {
            return;
        }
        self.page_size = size;
        self.page = self.page.min(self.page_count() - 1);
        self.sync_covers();
    }

    /// How the library shows documents.
    pub(crate) fn layout(&self) -> LibraryLayout {
        self.layout
    }

    /// Switch the library between the list and the cover gallery.
    pub(crate) fn set_layout(&mut self, layout: LibraryLayout) {
        self.layout = layout;
    }

    /// Row indices `[start, end)` shown on the current page.
    pub(crate) fn page_bounds(&self) -> (usize, usize) {
        let start = (self.page * self.page_size).min(self.rows.len());
        let end = (start + self.page_size).min(self.rows.len());
        (start, end)
    }

    pub(crate) fn cover(&self, document_id: &str) -> Option<&Arc<RenderImage>> {
        self.covers.get(document_id)
    }

    /// Apply the title search, returning to the first page.
    pub(crate) fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.refill_rows();
        self.page = 0;
        self.sync_covers();
    }

    /// Reload the library, keeping the query and clamping the page.
    pub(crate) fn reload(&mut self) {
        self.entries = self.source.entries();
        self.refill_rows();
        self.page = self.page.min(self.page_count() - 1);
        self.sync_covers();
    }

    /// Reload the library and return to its first page. Used when leaving the
    /// reader, since the document just closed is now the most recently opened
    /// one and has moved to the front of the list.
    pub(crate) fn reload_at_first_page(&mut self) {
        self.page = 0;
        self.reload();
    }

    /// Move by `delta` pages, clamped to the existing pages. Returns whether
    /// the page changed.
    pub(crate) fn change_page(&mut self, delta: isize) -> bool {
        let last = self.page_count() as isize - 1;
        let next = (self.page as isize + delta).clamp(0, last) as usize;
        if next == self.page {
            return false;
        }
        self.page = next;
        self.sync_covers();
        true
    }

    /// Keep a finished cover when its document is still on the visible page.
    pub(crate) fn accept_cover(&mut self, thumbnail: Thumbnail) -> bool {
        if !self.is_visible(&thumbnail.document_id) {
            return false;
        }
        self.requested.remove(&thumbnail.document_id);
        self.covers.insert(thumbnail.document_id, thumbnail.image);
        true
    }

    fn refill_rows(&mut self) {
        self.rows = filter_entries(&self.entries, &self.query);
    }

    fn is_visible(&self, document_id: &str) -> bool {
        let (start, end) = self.page_bounds();
        self.rows[start..end]
            .iter()
            .any(|entry| entry.document.id == document_id)
    }

    /// Drop covers for rows that left the page, then request the missing ones.
    fn sync_covers(&mut self) {
        let (start, end) = self.page_bounds();
        let visible: HashSet<&str> = self.rows[start..end]
            .iter()
            .map(|entry| entry.document.id.as_str())
            .collect();
        self.covers.retain(|id, _| visible.contains(id.as_str()));
        self.requested.retain(|id| visible.contains(id.as_str()));

        for entry in &self.rows[start..end] {
            let document_id = entry.document.id.clone();
            if self.covers.contains_key(&document_id) || !self.requested.insert(document_id.clone())
            {
                continue;
            }
            tracing::debug!(%document_id, "queueing cover thumbnail");
            self.source.request_cover(
                &document_id,
                PathBuf::from(&entry.document.local_path),
                self.source.cover_path(&document_id),
            );
        }
    }
}

fn filter_entries(entries: &[LibraryEntry], query: &str) -> Vec<LibraryEntry> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return entries.to_vec();
    }
    entries
        .iter()
        .filter(|entry| entry.document.title.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{cell::RefCell, rc::Rc};

    use genesis_core::db::{Document, ReadingState};

    #[derive(Default)]
    struct FakeCovers {
        entries: RefCell<Vec<LibraryEntry>>,
        requests: RefCell<Vec<String>>,
    }

    impl CoverSource for Rc<FakeCovers> {
        fn entries(&self) -> Vec<LibraryEntry> {
            self.entries.borrow().clone()
        }

        fn cover_path(&self, document_id: &str) -> PathBuf {
            PathBuf::from(format!("/covers/{document_id}.png"))
        }

        fn request_cover(&self, document_id: &str, _path: PathBuf, _cache_path: PathBuf) {
            self.requests.borrow_mut().push(document_id.to_string());
        }
    }

    fn entry(title: &str) -> LibraryEntry {
        LibraryEntry {
            document: Document {
                id: title.to_lowercase().replace(' ', "-"),
                title: title.to_string(),
                file_name: format!("{title}.pdf"),
                local_path: format!("/tmp/{title}.pdf"),
                size_bytes: 1,
                page_count: None,
                remote_key: None,
                bucket: None,
                created_at: 0,
                updated_at: 0,
                last_opened_at: None,
            },
            reading: ReadingState::default(),
        }
    }

    fn view(titles: &[&str]) -> (LibraryView, Rc<FakeCovers>) {
        let covers = Rc::new(FakeCovers::default());
        for title in titles {
            covers.entries.borrow_mut().push(entry(title));
        }
        let mut view = LibraryView::with_source(Box::new(covers.clone()));
        view.reload();
        (view, covers)
    }

    #[test]
    fn search_matches_titles_case_insensitively() {
        let entries = vec![
            entry("Quantum Computation"),
            entry("The Art of Statistics"),
            entry("All About Books"),
        ];
        assert_eq!(filter_entries(&entries, "").len(), 3);
        assert_eq!(filter_entries(&entries, "   ").len(), 3);
        assert_eq!(filter_entries(&entries, "quantum").len(), 1);
        assert_eq!(filter_entries(&entries, "ALL").len(), 1);
        assert_eq!(filter_entries(&entries, "art").len(), 1);
        assert!(filter_entries(&entries, "nothing").is_empty());
    }

    #[test]
    fn paging_walks_pages_and_requests_only_visible_covers() {
        let titles: Vec<String> = (0..25).map(|index| format!("Book {index}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut view, covers) = view(&titles);

        assert_eq!(view.page_count(), 3);
        assert_eq!(view.page_bounds(), (0, 10));
        assert_eq!(covers.requests.borrow().len(), 10);

        assert!(view.change_page(1));
        assert_eq!(view.page_bounds(), (10, 20));
        assert_eq!(covers.requests.borrow().len(), 20);

        assert!(view.change_page(1));
        assert_eq!(view.page_bounds(), (20, 25));
        assert_eq!(covers.requests.borrow().len(), 25);

        assert!(!view.change_page(1));
        assert!(view.change_page(-5));
        assert_eq!(view.page(), 0);
        assert_eq!(view.page_bounds(), (0, 10));
        assert_eq!(covers.requests.borrow().len(), 35);
    }

    #[test]
    fn page_size_repages_and_clamps() {
        let titles: Vec<String> = (0..25).map(|index| format!("Book {index}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut view, covers) = view(&titles);
        assert!(view.change_page(2));
        assert_eq!(view.page_bounds(), (20, 25));

        // A gallery-sized page shows everything at once and returns to page 0.
        view.set_page_size(25);
        assert_eq!(view.page_count(), 1);
        assert_eq!(view.page(), 0);
        assert_eq!(view.page_bounds(), (0, 25));
        assert!(covers.requests.borrow().iter().any(|id| id == "book-0"));

        // Shrinking back to the list page keeps the page in range.
        view.set_page_size(PAGE_SIZE);
        assert_eq!(view.page_count(), 3);
        assert_eq!(view.page_bounds(), (0, 10));
    }

    #[test]
    fn search_resets_paging_and_filters_rows() {
        let titles: Vec<String> = (0..25).map(|index| format!("Book {index}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut view, _covers) = view(&titles);
        assert!(view.change_page(2));

        view.set_query("book 2");
        assert_eq!(view.page(), 0);
        assert_eq!(view.rows().len(), 6);
        assert_eq!(view.page_bounds(), (0, 6));
        assert_eq!(view.page_count(), 1);
    }

    #[test]
    fn reload_clamps_the_page_when_rows_disappear() {
        let titles: Vec<String> = (0..25).map(|index| format!("Book {index}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut view, covers) = view(&titles);
        assert!(view.change_page(2));

        covers.entries.borrow_mut().truncate(2);
        view.reload();
        assert_eq!(view.page(), 0);
        assert_eq!(view.rows().len(), 2);
        assert_eq!(view.page_bounds(), (0, 2));
    }

    #[test]
    fn reload_at_first_page_returns_to_the_first_page() {
        let titles: Vec<String> = (0..25).map(|index| format!("Book {index}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut view, covers) = view(&titles);
        assert!(view.change_page(2));
        assert_eq!(view.page(), 2);

        // Reordering the most recently opened document to the front moves it
        // to the first page, which the reset makes visible.
        let mut entries = covers.entries.borrow_mut();
        let newest = entries.remove(22);
        entries.insert(0, newest);
        drop(entries);

        view.reload_at_first_page();
        assert_eq!(view.page(), 0);
        assert_eq!(view.page_bounds(), (0, 10));
        assert_eq!(view.rows()[0].document.title, "Book 22");
    }
}
