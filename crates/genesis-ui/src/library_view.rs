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

/// Percent of a document read through `page` (inclusive), rounded to the
/// nearest whole percent; `None` until the page count is known.
pub(crate) fn reading_percent(page: u32, page_count: u32) -> Option<u32> {
    if page_count == 0 {
        return None;
    }
    let read = page.saturating_add(1).min(page_count) as f32;
    Some((read / page_count as f32 * 100.0).round() as u32)
}

/// Where the view reads documents and asks for covers.
trait CoverSource {
    fn entries(&self) -> Vec<LibraryEntry>;
    fn category_colors(&self) -> HashMap<String, u32>;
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

    fn category_colors(&self) -> HashMap<String, u32> {
        self.library.category_colors().unwrap_or_default()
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
    /// The category filter, when one is selected.
    category: Option<String>,
    /// Stored category colors, keyed by the stored spelling.
    colors: HashMap<String, u32>,
    page: usize,
    /// Documents shown on one page; the gallery sizes it to the window.
    page_size: usize,
    layout: LibraryLayout,
    covers: HashMap<String, Arc<RenderImage>>,
    /// Covers requested from the worker and not delivered yet.
    requested: HashSet<String>,
    /// Whether the library is on screen. The reader hides it, and covers are
    /// released and not requested again until it is shown.
    visible: bool,
}

impl LibraryView {
    /// Open the view and start the cover worker.
    pub(crate) fn start(library: Library) -> (Self, ThumbnailEvents) {
        let (service, events) =
            ThumbnailService::start_for_library(library.library_dir().to_path_buf());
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
            category: None,
            colors: HashMap::new(),
            page: 0,
            page_size: PAGE_SIZE,
            layout: LibraryLayout::default(),
            covers: HashMap::new(),
            requested: HashSet::new(),
            visible: true,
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

    /// The selected category filter, if any.
    pub(crate) fn category(&self) -> Option<&str> {
        self.category.as_deref()
    }

    /// Every category in the library, sorted case-insensitively. Derived from
    /// the documents, so a category exists exactly while one has it.
    pub(crate) fn categories(&self) -> Vec<String> {
        let mut categories: Vec<String> = Vec::new();
        for entry in &self.entries {
            for category in &entry.categories {
                if !categories
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(category))
                {
                    categories.push(category.clone());
                }
            }
        }
        categories.sort_by_key(|name| name.to_lowercase());
        categories
    }

    /// The color of a category: its stored hue, or the default hue of its
    /// name when it was never stored.
    pub(crate) fn hue(&self, name: &str) -> u32 {
        self.colors
            .iter()
            .find(|(category, _)| category.eq_ignore_ascii_case(name))
            .map_or_else(
                || genesis_core::db::default_category_hue(name),
                |(_, hue)| *hue,
            )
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

    /// Show or hide the library. Hiding it (the reader is open) releases every
    /// cover image and ignores thumbnails still in flight, so they do not stay
    /// resident (CPU and GPU) behind the page. Showing it again requests the
    /// visible covers anew.
    pub(crate) fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }

        self.visible = visible;
        if visible {
            self.sync_covers();
        } else {
            self.covers.clear();
            self.requested.clear();
        }
    }

    /// Apply the title search, returning to the first page.
    pub(crate) fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.refill_rows();
        self.page = 0;
        self.sync_covers();
    }

    /// Apply a category filter (or clear it with `None`), returning to the
    /// first page.
    pub(crate) fn set_category_filter(&mut self, category: Option<String>) {
        if self.category == category {
            return;
        }
        self.category = category;
        self.refill_rows();
        self.page = 0;
        self.sync_covers();
    }

    /// Reload the library, keeping the query and clamping the page.
    pub(crate) fn reload(&mut self) {
        self.entries = self.source.entries();
        self.colors = self.source.category_colors();
        // A category filter whose category no longer exists would hide
        // everything while its chip is gone; clear it instead.
        if let Some(category) = &self.category
            && !self.entries.iter().any(|entry| {
                entry
                    .categories
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(category))
            })
        {
            self.category = None;
        }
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
        if !self.visible || !self.is_visible(&thumbnail.document_id) {
            return false;
        }
        self.requested.remove(&thumbnail.document_id);
        self.covers.insert(thumbnail.document_id, thumbnail.image);
        true
    }

    fn refill_rows(&mut self) {
        self.rows = filter_entries(&self.entries, &self.query, self.category.as_deref());
    }

    fn is_visible(&self, document_id: &str) -> bool {
        let (start, end) = self.page_bounds();
        self.rows[start..end]
            .iter()
            .any(|entry| entry.document.id == document_id)
    }

    /// Drop covers for rows that left the page, then request the missing ones.
    fn sync_covers(&mut self) {
        if !self.visible {
            return;
        }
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

fn filter_entries(
    entries: &[LibraryEntry],
    query: &str,
    category: Option<&str>,
) -> Vec<LibraryEntry> {
    let query = query.trim().to_lowercase();
    entries
        .iter()
        .filter(|entry| query.is_empty() || entry.document.title.to_lowercase().contains(&query))
        .filter(|entry| {
            category.is_none_or(|category| {
                entry
                    .categories
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(category))
            })
        })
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
        colors: RefCell<HashMap<String, u32>>,
        requests: RefCell<Vec<String>>,
    }

    impl CoverSource for Rc<FakeCovers> {
        fn entries(&self) -> Vec<LibraryEntry> {
            self.entries.borrow().clone()
        }

        fn category_colors(&self) -> HashMap<String, u32> {
            self.colors.borrow().clone()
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
            categories: Vec::new(),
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
        assert_eq!(filter_entries(&entries, "", None).len(), 3);
        assert_eq!(filter_entries(&entries, "   ", None).len(), 3);
        assert_eq!(filter_entries(&entries, "quantum", None).len(), 1);
        assert_eq!(filter_entries(&entries, "ALL", None).len(), 1);
        assert_eq!(filter_entries(&entries, "art", None).len(), 1);
        assert!(filter_entries(&entries, "nothing", None).is_empty());
    }

    #[test]
    fn category_filter_narrows_rows_and_combines_with_search() {
        let (mut view, covers) = view(&["Quantum Computation", "The Art of Statistics"]);
        {
            let mut entries = covers.entries.borrow_mut();
            entries[0].categories = vec!["Physics".to_string(), "Research".to_string()];
            entries[1].categories = vec!["Statistics".to_string()];
        }
        covers
            .colors
            .borrow_mut()
            .insert("Physics".to_string(), 123);
        view.reload();
        assert_eq!(
            view.categories(),
            vec![
                "Physics".to_string(),
                "Research".to_string(),
                "Statistics".to_string()
            ]
        );
        // A stored color is found whatever its spelling; an unseen name keeps
        // its default hue.
        assert_eq!(view.hue("physics"), 123);
        assert_eq!(
            view.hue("Unstored"),
            genesis_core::db::default_category_hue("Unstored")
        );

        view.set_category_filter(Some("physics".to_string()));
        assert_eq!(view.rows().len(), 1);
        assert_eq!(view.rows()[0].document.title, "Quantum Computation");
        assert_eq!(view.page(), 0);

        // Search applies on top of the category.
        view.set_query("art");
        assert!(view.rows().is_empty());
        view.set_query("quantum");
        assert_eq!(view.rows().len(), 1);

        // Clearing the category brings the other document back.
        view.set_category_filter(None);
        assert_eq!(view.rows().len(), 1, "the search is still applied");
        view.set_query("");

        // A reload that removes the selected category clears the filter.
        view.set_category_filter(Some("Research".to_string()));
        assert_eq!(view.rows().len(), 1);
        covers.entries.borrow_mut()[0].categories.clear();
        view.reload();
        assert_eq!(view.category(), None);
        assert_eq!(view.rows().len(), 2);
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
    fn hiding_the_library_drops_covers_and_ignores_thumbnails_in_flight() {
        let (mut view, covers) = view(&["Book 0", "Book 1"]);
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]));
        assert!(view.accept_cover(Thumbnail {
            document_id: "book-0".into(),
            image,
        }));
        assert!(view.cover("book-0").is_some());

        // Opening the reader hides the library; its covers are released.
        view.set_visible(false);
        assert!(view.cover("book-0").is_none());

        // A thumbnail that finishes while the reader is open is dropped, not
        // stored behind the page.
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]));
        assert!(!view.accept_cover(Thumbnail {
            document_id: "book-0".into(),
            image,
        }));
        assert!(view.cover("book-0").is_none());

        // Returning to the library requests the visible covers again.
        view.set_visible(true);
        assert!(view.cover("book-0").is_none());
        assert!(
            covers
                .requests
                .borrow()
                .iter()
                .filter(|id| id.as_str() == "book-0")
                .count()
                >= 2
        );
    }

    #[test]
    fn reloading_while_hidden_defers_cover_requests_until_shown() {
        let titles: Vec<String> = (0..25).map(|index| format!("Book {index}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut view, covers) = view(&titles);
        assert!(view.change_page(1));
        let before = covers.requests.borrow().len();

        view.set_visible(false);
        view.reload_at_first_page();
        assert_eq!(covers.requests.borrow().len(), before);

        view.set_visible(true);
        let requests = covers.requests.borrow();
        let after = &requests[before..];
        assert_eq!(after.len(), 10);
        assert!(after.iter().all(|id| {
            id.strip_prefix("book-")
                .and_then(|number| number.parse::<usize>().ok())
                .is_some_and(|number| number < 10)
        }));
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
    #[test]
    fn reading_percent_rounds_the_current_page() {
        assert_eq!(reading_percent(0, 10), Some(10));
        assert_eq!(reading_percent(4, 10), Some(50));
        assert_eq!(reading_percent(9, 10), Some(100));
        // Page counts beyond the document clamp to 100%.
        assert_eq!(reading_percent(12, 10), Some(100));
        assert_eq!(reading_percent(0, 0), None);
    }
}
