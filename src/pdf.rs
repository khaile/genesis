use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Instant,
};

use gpui_kit::RenderImage;
use hayro::{
    RenderCache, RenderSettings,
    hayro_interpret::{InterpreterSettings, TransformExt},
    hayro_syntax::Pdf,
    kurbo::Affine,
};
// Direct dependency only to turn on its multithreading feature for hayro;
// importing the types here keeps the dependency honest.
use tokio::sync::mpsc as async_mpsc;
use vello_cpu::{
    Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit, color::palette::css::WHITE,
};

use crate::{
    text_layer::{TextGlyph, extract_text, find_matches},
    toc::{TocEntry, extract_toc},
};

pub(crate) const MAX_RENDER_WIDTH: u32 = 3200;
/// Target maximum bytes for one rendered tile. Tall pages are split into
/// tiles so a single page bitmap stays bounded.
const MAX_TILE_BYTES: usize = 32 * 1024 * 1024;

/// Tile height for a given render width: fewer, taller tiles on narrow pages,
/// where interpreting the page dominates anyway. Clamped to the `u16` height
/// supported by the rasterizer.
pub(crate) fn tile_height_for(width: u32) -> u32 {
    let pixels = MAX_TILE_BYTES / 4 / width.max(1) as usize;
    (pixels as u32).clamp(4800, u16::MAX as u32)
}
/// Pages searched per worker command. Small enough that a page render can
/// interleave between chunks.
const SEARCH_CHUNK_PAGES: u32 = 4;
/// Stop after this many matches so a common word cannot fill memory.
const MAX_SEARCH_MATCHES: usize = 2000;
/// Byte budget for cached page bitmaps. A full-width tile is tens of
/// megabytes, so the cache is budgeted by bytes rather than entries. It holds
/// a few tiles, so scrolling back through the visible region stays instant.
const BITMAP_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// One vertical slice of a rendered page, at full display width.
#[derive(Clone)]
pub struct PageTile {
    pub index: u32,
    pub count: u32,
    pub image: Arc<RenderImage>,
    /// Vertical span of this tile within the page, as fractions of its height.
    pub top: f32,
    pub bottom: f32,
}

/// One occurrence of a search query in a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub page: u32,
    /// Inclusive glyph range inside the page's text layer.
    pub start: usize,
    pub end: usize,
}

/// A finished (or failed) piece of PDF work.
#[derive(Clone)]
pub enum RenderOutcome {
    Loaded {
        doc_id: String,
        generation: u64,
        page_count: u32,
        toc: Vec<TocEntry>,
        /// Height / width of every page, in page order.
        aspects: Vec<f32>,
    },
    Rendered {
        doc_id: String,
        generation: u64,
        page: u32,
        width: u32,
        tile: PageTile,
        text: Arc<Vec<TextGlyph>>,
        elapsed_ms: u64,
    },
    Searched {
        doc_id: String,
        generation: u64,
        search_id: u64,
        query: String,
        matches: Vec<SearchMatch>,
        /// Page to continue from, or `None` when the document is covered.
        next_page: Option<u32>,
    },
    Failed {
        doc_id: String,
        generation: u64,
        page: Option<u32>,
        message: String,
    },
}

enum Command {
    Open {
        doc_id: String,
        path: PathBuf,
        generation: u64,
    },
    Render {
        doc_id: String,
        generation: u64,
        page: u32,
        width: u32,
        tile: u32,
    },
    /// The tiles the UI currently wants. Queued renders outside it are
    /// dropped instead of being rasterized for nothing.
    Viewport {
        doc_id: String,
        page: u32,
        width: u32,
        first: u32,
        last: u32,
    },
    /// Search a chunk of pages, starting at `from_page`.
    Search {
        doc_id: String,
        generation: u64,
        search_id: u64,
        query: String,
        from_page: u32,
    },
}

/// Handle used by the UI to ask the rendering thread for pages.
#[derive(Clone)]
pub struct PdfRenderer {
    tx: mpsc::Sender<Command>,
}

/// The receiving end of render results, owned by an async task.
pub struct PdfEvents {
    rx: async_mpsc::UnboundedReceiver<RenderOutcome>,
}

impl PdfRenderer {
    /// Start the rendering thread and return the command handle plus the event
    /// stream. Rendering happens on a dedicated thread because [`Pdf`] is not
    /// `Send` and because rasterization is CPU-heavy.
    pub fn start() -> (Self, PdfEvents) {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = async_mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("genesis-pdf".to_string())
            .spawn(move || worker_loop(command_rx, event_tx))
            .expect("failed to spawn PDF rendering thread");
        (Self { tx: command_tx }, PdfEvents { rx: event_rx })
    }

    pub fn open(&self, doc_id: &str, path: PathBuf, generation: u64) {
        let _ = self.tx.send(Command::Open {
            doc_id: doc_id.to_string(),
            path,
            generation,
        });
    }

    pub fn render(&self, doc_id: &str, generation: u64, page: u32, width: u32, tile: u32) {
        let _ = self.tx.send(Command::Render {
            doc_id: doc_id.to_string(),
            generation,
            page,
            width,
            tile,
        });
    }

    /// Tell the worker which tiles are on screen, so queued renders for tiles
    /// that scrolled away are skipped.
    pub fn viewport(&self, doc_id: &str, page: u32, width: u32, first: u32, last: u32) {
        let _ = self.tx.send(Command::Viewport {
            doc_id: doc_id.to_string(),
            page,
            width,
            first,
            last,
        });
    }

    /// Search a chunk of pages. The worker answers with `Searched` and the
    /// caller sends the next chunk while the query is still current.
    pub fn search(
        &self,
        doc_id: &str,
        generation: u64,
        search_id: u64,
        query: String,
        from_page: u32,
    ) {
        let _ = self.tx.send(Command::Search {
            doc_id: doc_id.to_string(),
            generation,
            search_id,
            query,
            from_page,
        });
    }
}

impl PdfEvents {
    pub async fn next(&mut self) -> Option<RenderOutcome> {
        self.rx.recv().await
    }
}

fn worker_loop(
    commands: mpsc::Receiver<Command>,
    events: async_mpsc::UnboundedSender<RenderOutcome>,
) {
    let mut current: Option<LoadedDoc> = None;
    // The tiles the UI last asked for. Renders queued before a scroll or page
    // change are dropped instead of being rasterized for nothing.
    let mut wanted: Option<(String, u32, u32, u32, u32)> = None;
    while let Ok(command) = commands.recv() {
        match command {
            Command::Open {
                doc_id,
                path,
                generation,
            } => {
                wanted = None;
                if current.as_ref().is_some_and(|doc| doc.doc_id == doc_id) {
                    let doc = current.as_ref().unwrap();
                    let _ = events.send(RenderOutcome::Loaded {
                        doc_id,
                        generation,
                        page_count: doc.page_count(),
                        toc: doc.toc.clone(),
                        aspects: doc.aspects(),
                    });
                    continue;
                }
                current = None;
                match LoadedDoc::load(&doc_id, &path) {
                    Ok(doc) => {
                        let _ = events.send(RenderOutcome::Loaded {
                            doc_id,
                            generation,
                            page_count: doc.page_count(),
                            toc: doc.toc.clone(),
                            aspects: doc.aspects(),
                        });
                        current = Some(doc);
                    }
                    Err(message) => {
                        let _ = events.send(RenderOutcome::Failed {
                            doc_id,
                            generation,
                            page: None,
                            message,
                        });
                    }
                }
            }
            Command::Viewport {
                doc_id,
                page,
                width,
                first,
                last,
            } => {
                wanted = Some((doc_id, page, width, first, last));
            }
            Command::Render {
                doc_id,
                generation,
                page,
                width,
                tile,
            } => {
                if let Some((wanted_doc, wanted_page, wanted_width, first, last)) = &wanted
                    && (*wanted_doc != doc_id
                        || *wanted_page != page
                        || *wanted_width != width
                        || tile < *first
                        || tile > *last)
                {
                    continue;
                }
                let Some(doc) = current.as_mut().filter(|doc| doc.doc_id == doc_id) else {
                    let _ = events.send(RenderOutcome::Failed {
                        doc_id,
                        generation,
                        page: Some(page),
                        message: "document is not open".to_string(),
                    });
                    continue;
                };
                let width = width.clamp(64, MAX_RENDER_WIDTH);
                let started = Instant::now();
                match doc.render_tile(page, width, tile) {
                    Ok((tile, text)) => {
                        let _ = events.send(RenderOutcome::Rendered {
                            doc_id,
                            generation,
                            page,
                            width,
                            tile,
                            text,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        });
                    }
                    Err(message) => {
                        let _ = events.send(RenderOutcome::Failed {
                            doc_id,
                            generation,
                            page: Some(page),
                            message,
                        });
                    }
                }
            }
            Command::Search {
                doc_id,
                generation,
                search_id,
                query,
                from_page,
            } => {
                let Some(doc) = current.as_ref().filter(|doc| doc.doc_id == doc_id) else {
                    let _ = events.send(RenderOutcome::Failed {
                        doc_id,
                        generation,
                        page: None,
                        message: "document is not open".to_string(),
                    });
                    continue;
                };
                let (matches, next_page) = doc.search(&query, from_page);
                let _ = events.send(RenderOutcome::Searched {
                    doc_id,
                    generation,
                    search_id,
                    query,
                    matches,
                    next_page,
                });
            }
        }
    }
}

/// Rasterize the horizontal slice `[top, top + height)` (in pixels at `scale`)
/// of a page into a fresh pixmap `width` pixels wide.
pub(crate) fn render_page_slice<'a>(
    page: &'a hayro::hayro_syntax::page::Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    scale: f32,
    (width, height): (u16, u16),
    top: f32,
) -> Pixmap {
    let mut ctx = RenderContext::new(width, height);
    let transform = Affine::translate((0.0, -f64::from(top)))
        * Affine::scale(f64::from(scale))
        * page.initial_transform(true).to_kurbo();
    hayro::render_into(
        page,
        cache,
        interpreter_settings,
        render_settings,
        &mut ctx,
        transform,
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    pixmap
}

/// Convert vello's premultiplied RGBA pixels into the BGRA `RenderImage` GPUI
/// uploads to the GPU.
pub(crate) fn render_image_from_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Option<Arc<RenderImage>> {
    // GPUI uploads BGRA. Copy once, then swap R and B in place: a second
    // full-size buffer would double the transient memory of every render.
    let mut bgra = rgba.to_vec();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Memory-map a PDF file.
///
/// Library files are immutable, content-addressed blobs, so the mapping stays
/// valid for as long as it is held; the OS can page it out instead of the
/// process keeping the whole file resident.
pub(crate) fn map_pdf(path: &Path) -> std::io::Result<memmap2::Mmap> {
    let file = std::fs::File::open(path)?;
    // SAFETY: the file is never rewritten or truncated while open, and a
    // deleted file keeps its inode alive through the open descriptor.
    unsafe { memmap2::Mmap::map(&file) }
}

struct LoadedDoc {
    doc_id: String,
    pdf: Pdf,
    toc: Vec<TocEntry>,
    interpreter_settings: InterpreterSettings,
    render_settings: RenderSettings,
    cache_order: VecDeque<(u32, u32, u32)>,
    bitmaps: HashMap<(u32, u32, u32), CachedTile>,
    bitmap_bytes: usize,
    bitmap_budget: usize,
    /// Text layers by page. Extracting text is far slower than a tile render,
    /// so it is done once per page and shared by every width.
    texts: HashMap<u32, Arc<Vec<TextGlyph>>>,
}

struct CachedTile {
    image: Arc<RenderImage>,
    bytes: usize,
}

impl LoadedDoc {
    fn load(doc_id: &str, path: &Path) -> Result<Self, String> {
        let bytes =
            map_pdf(path).map_err(|err| format!("could not read {}: {err}", path.display()))?;
        let pdf = Pdf::new(Arc::new(bytes)).map_err(|err| format!("could not parse PDF: {err}"))?;
        let toc = extract_toc(&pdf);
        Ok(Self {
            doc_id: doc_id.to_string(),
            pdf,
            toc,
            interpreter_settings: InterpreterSettings::default(),
            render_settings: RenderSettings::default(),
            cache_order: VecDeque::new(),
            bitmaps: HashMap::new(),
            bitmap_bytes: 0,
            bitmap_budget: BITMAP_CACHE_BYTES,
            texts: HashMap::new(),
        })
    }

    fn page_count(&self) -> u32 {
        self.pdf.pages().len() as u32
    }

    /// Height / width of every page, so the UI can lay a page out before any
    /// tile has been rendered.
    fn aspects(&self) -> Vec<f32> {
        let pages = self.pdf.pages();
        (0..pages.len())
            .map(|index| {
                pages
                    .get(index)
                    .map(|page| {
                        let (width, height) = page.render_dimensions();
                        if width > 0.0 { height / width } else { 1.32 }
                    })
                    .unwrap_or(1.32)
            })
            .collect()
    }

    /// Render one tile of a page at `width` device pixels.
    fn render_tile(
        &mut self,
        page_index: u32,
        width: u32,
        tile_index: u32,
    ) -> Result<(PageTile, Arc<Vec<TextGlyph>>), String> {
        let key = (page_index, width, tile_index);
        if let Some(cached) = self.bitmaps.get(&key) {
            let image = cached.image.clone();
            let text = self.texts.get(&page_index).cloned().unwrap_or_default();
            self.touch_bitmap(key);
            let (top, bottom, count) = tile_span(&self.pdf, page_index, width, tile_index)?;
            return Ok((
                PageTile {
                    index: tile_index,
                    count,
                    image,
                    top,
                    bottom,
                },
                text,
            ));
        }

        let text = self.text_for(page_index);

        let Self {
            pdf,
            interpreter_settings,
            render_settings,
            ..
        } = self;
        let pages = pdf.pages();
        let page = pages
            .get(page_index as usize)
            .ok_or_else(|| format!("page {} does not exist", page_index + 1))?;
        let (page_width, page_height) = page.render_dimensions();
        if page_width <= 0.0 || page_height <= 0.0 {
            return Err("page has an empty size".to_string());
        }
        let scale = width as f32 / page_width;
        let scaled_height = page_height * scale;
        let tile_height = tile_height_for(width) as f32;
        let count = (scaled_height / tile_height).ceil().max(1.0) as u32;
        if tile_index >= count {
            return Err(format!(
                "tile {tile_index} does not exist on page {}",
                page_index + 1
            ));
        }
        let top = tile_index as f32 * tile_height;
        let bottom = ((tile_index + 1) as f32 * tile_height).min(scaled_height);
        let height = (bottom - top).ceil().max(1.0) as u16;

        let pixmap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            render_page_slice(
                page,
                &RenderCache::new(),
                interpreter_settings,
                render_settings,
                scale,
                (width as u16, height),
                top,
            )
        }))
        .map_err(|_| "the PDF renderer panicked on this page".to_string())?;

        let pixmap_width = u32::from(pixmap.width());
        let pixmap_height = u32::from(pixmap.height());
        let image = render_image_from_rgba(pixmap_width, pixmap_height, pixmap.data_as_u8_slice())
            .ok_or_else(|| "renderer produced an invalid pixel buffer".to_string())?;
        let bytes = pixmap_width as usize * pixmap_height as usize * 4;
        self.remember_bitmap(
            key,
            CachedTile {
                image: image.clone(),
                bytes,
            },
        );
        Ok((
            PageTile {
                index: tile_index,
                count,
                image,
                top: top / scaled_height,
                bottom: bottom / scaled_height,
            },
            text,
        ))
    }

    /// Search a chunk of pages. Text is extracted without caching it: a
    /// full-document scan must not keep every page's glyphs in memory.
    fn search(&self, query: &str, from_page: u32) -> (Vec<SearchMatch>, Option<u32>) {
        let count = self.pdf.pages().len() as u32;
        let end = (from_page + SEARCH_CHUNK_PAGES).min(count);
        let mut matches = Vec::new();
        for page in from_page..end {
            let glyphs = page_text(&self.pdf, page);
            for (start, glyph_end) in find_matches(&glyphs, query) {
                matches.push(SearchMatch {
                    page,
                    start,
                    end: glyph_end,
                });
                if matches.len() >= MAX_SEARCH_MATCHES {
                    return (matches, None);
                }
            }
        }
        (matches, (end < count).then_some(end))
    }

    /// The page's text layer, extracted on first use.
    fn text_for(&mut self, page_index: u32) -> Arc<Vec<TextGlyph>> {
        if let Some(text) = self.texts.get(&page_index) {
            return text.clone();
        }
        let pages = self.pdf.pages();
        let text = pages
            .get(page_index as usize)
            .map(|page| {
                Arc::new(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_text(page)))
                        .unwrap_or_default(),
                )
            })
            .unwrap_or_default();
        self.texts.insert(page_index, text.clone());
        text
    }

    /// Insert a rendered tile, evicting least recently used tiles while the
    /// cache is over budget.
    fn remember_bitmap(&mut self, key: (u32, u32, u32), tile: CachedTile) {
        self.bitmap_bytes += tile.bytes;
        if let Some(previous) = self.bitmaps.insert(key, tile) {
            self.bitmap_bytes -= previous.bytes;
        }
        self.touch_bitmap(key);
        while self.bitmap_bytes > self.bitmap_budget && self.bitmaps.len() > 1 {
            let Some(oldest) = self.cache_order.pop_front() else {
                break;
            };
            if let Some(tile) = self.bitmaps.remove(&oldest) {
                self.bitmap_bytes -= tile.bytes;
            }
        }
    }

    fn touch_bitmap(&mut self, key: (u32, u32, u32)) {
        if let Some(index) = self.cache_order.iter().position(|cached| *cached == key) {
            self.cache_order.remove(index);
        }
        self.cache_order.push_back(key);
    }
}

/// Extract a page's text layer without keeping it.
fn page_text(pdf: &Pdf, page_index: u32) -> Arc<Vec<TextGlyph>> {
    let pages = pdf.pages();
    pages
        .get(page_index as usize)
        .map(|page| {
            Arc::new(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_text(page)))
                    .unwrap_or_default(),
            )
        })
        .unwrap_or_default()
}

/// Vertical span of a tile as fractions of the page height, plus the page's
/// tile count.
fn tile_span(
    pdf: &Pdf,
    page_index: u32,
    width: u32,
    tile_index: u32,
) -> Result<(f32, f32, u32), String> {
    let pages = pdf.pages();
    let page = pages
        .get(page_index as usize)
        .ok_or_else(|| format!("page {} does not exist", page_index + 1))?;
    let (page_width, page_height) = page.render_dimensions();
    if page_width <= 0.0 || page_height <= 0.0 {
        return Err("page has an empty size".to_string());
    }
    let scaled_height = page_height * (width as f32 / page_width);
    let tile_height = tile_height_for(width) as f32;
    let count = (scaled_height / tile_height).ceil().max(1.0) as u32;
    if tile_index >= count {
        return Err(format!(
            "tile {tile_index} does not exist on page {}",
            page_index + 1
        ));
    }
    let top = tile_index as f32 * tile_height;
    let bottom = ((tile_index + 1) as f32 * tile_height).min(scaled_height);
    Ok((top / scaled_height, bottom / scaled_height, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a one-page PDF with a valid cross-reference table.
    fn tiny_pdf() -> Vec<u8> {
        pdf_with_size(200.0, 300.0)
    }

    fn pdf_with_size(width: f32, height: f32) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] >>"),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        let xref_offset = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn loaded_doc() -> (LoadedDoc, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tiny.pdf");
        std::fs::write(&path, tiny_pdf()).unwrap();
        (LoadedDoc::load("tiny", &path).unwrap(), dir)
    }

    #[test]
    fn renders_a_page_at_the_requested_width() {
        let (mut doc, _dir) = loaded_doc();
        assert_eq!(doc.page_count(), 1);
        let (tile, text) = doc.render_tile(0, 100, 0).unwrap();
        assert!(text.is_empty(), "the synthetic page has no text");
        assert_eq!(tile.count, 1);
        let size = tile.image.size(0);
        assert_eq!(size.width.0, 100);
        assert_eq!(size.height.0, 150);
        assert_eq!((tile.top, tile.bottom), (0.0, 1.0));
    }

    #[test]
    fn tall_pages_are_split_by_tile_height() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tall.pdf");
        std::fs::write(&path, pdf_with_size(200.0, 30000.0)).unwrap();
        let doc = LoadedDoc::load("tall", &path).unwrap();

        let width = 964;
        let scaled = 30000.0 * (width as f32 / 200.0);
        let tile_height = tile_height_for(width) as f32;
        let count = (scaled / tile_height).ceil() as u32;

        let (top, bottom, reported) = tile_span(&doc.pdf, 0, width, 0).unwrap();
        assert_eq!(reported, count);
        assert_eq!(top, 0.0);
        assert!((bottom - tile_height / scaled).abs() < 1e-6);

        let (last_top, last_bottom, _) = tile_span(&doc.pdf, 0, width, count - 1).unwrap();
        assert!(last_top < 1.0);
        assert_eq!(last_bottom, 1.0);
        assert!(tile_span(&doc.pdf, 0, width, count).is_err());

        // A normal page stays a single tile.
        let (_, _, tiny_count) = tile_span(&doc.pdf, 0, 100, 0).unwrap();
        assert_eq!(tiny_count, 1);
    }

    #[test]
    fn caches_rendered_tiles() {
        let (mut doc, _dir) = loaded_doc();
        let first = doc.render_tile(0, 100, 0).unwrap().0.image;
        let second = doc.render_tile(0, 100, 0).unwrap().0.image;
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn reports_out_of_range_pages() {
        let (mut doc, _dir) = loaded_doc();
        assert!(doc.render_tile(5, 100, 0).is_err());
    }

    #[test]
    fn evicts_tiles_past_the_byte_budget() {
        let (mut doc, _dir) = loaded_doc();
        doc.bitmap_budget = 1;
        doc.render_tile(0, 100, 0).unwrap();
        assert_eq!(doc.bitmaps.len(), 1);
        doc.render_tile(0, 101, 0).unwrap();
        assert_eq!(doc.bitmaps.len(), 1);
        assert!(doc.bitmaps.contains_key(&(0, 101, 0)));
        let size = doc.bitmaps[&(0, 101, 0)].image.size(0);
        assert_eq!(
            doc.bitmap_bytes,
            u32::from(size.width) as usize * u32::from(size.height) as usize * 4
        );
    }
}
