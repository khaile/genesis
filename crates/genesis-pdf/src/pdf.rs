//! The PDF rendering worker: page rasterization, search, and document loading.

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
    kurbo::{Affine, Point, Rect},
};
// Direct dependency only to turn on its multithreading feature for hayro;
// importing the types here keeps the dependency honest.
use tokio::sync::mpsc as async_mpsc;
use vello_cpu::{
    Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit, color::palette::css::WHITE,
    peniko::ImageAlphaType,
};

use crate::{
    image_regions,
    links::PageLink,
    page_layout::{DEFAULT_ASPECT, MAX_TILE_BYTES, PageLayout},
    text_flow::TextFlow,
    text_layer::{TextGlyph, extract_text},
    toc::{TocEntry, extract_toc},
};

pub use genesis_types::SearchMatch;

/// Widest page rasterization the worker will produce, in pixels.
pub const MAX_RENDER_WIDTH: u32 = 3200;
/// Pages searched per worker command. Small enough that a page render can
/// interleave between chunks.
const SEARCH_CHUNK_PAGES: u32 = 4;
/// Stop after this many matches so a common word cannot fill memory.
const MAX_SEARCH_MATCHES: usize = 2000;
/// Byte budget for cached page bitmaps. A full-width tile can reach the tile
/// byte budget (16 MiB), so the cache is budgeted by bytes rather than entries.
/// The viewport's tiles and a one-tile margin stay cached, so small scroll
/// adjustments hit the cache while memory stays bounded.
const BITMAP_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Extra tiles kept cached on each side of the visible range so scrolling back
/// and forth near the viewport edge does not re-rasterize them.
const VIEWPORT_CACHE_MARGIN_TILES: u32 = 1;
/// Page text layers kept cached. Extracting text is slow, but each dense page
/// can hold many glyphs, so the cache is bounded to a few recent pages.
const TEXT_CACHE_PAGES: usize = 4;

/// One vertical slice of a rendered page, at full display width.
#[derive(Clone)]
pub struct PageTile {
    /// Zero-based index of this slice within the page.
    pub index: u32,
    /// Total slices the page is split into.
    pub count: u32,
    /// The rasterized slice.
    pub image: Arc<RenderImage>,
    /// Vertical span of this tile within the page, as fractions of its height.
    /// Top edge as a fraction of the page height.
    pub top: f32,
    /// Bottom edge as a fraction of the page height.
    pub bottom: f32,
}

/// How a rasterized page is toned for the interface theme.
///
/// Pages rasterize onto opaque white, so a dark interface needs the pixels
/// remapped before they reach the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageTone {
    /// The document's own colors, as printed.
    #[default]
    Natural,
    /// Luminance mapped between two colors: the page's white paper becomes
    /// `background` and its black ink becomes `ink`. Colored content keeps
    /// its own color, so figures and charts stay readable in color.
    Recolor {
        /// What the page's white paper becomes.
        background: [u8; 3],
        /// What the page's black ink becomes.
        ink: [u8; 3],
    },
}

impl PageTone {
    /// Chroma, in 8-bit units, at which a pixel is treated as fully colored.
    /// Below it the pixel blends toward the toned result, so anti-aliased
    /// edges and faint color casts still follow the theme.
    const COLOR_CHROMA: f32 = 64.0;

    /// Tone RGBA pixels in place, leaving the pixels inside `protected` (in
    /// pixel coordinates) as they were. Alpha is left untouched.
    ///
    /// Channels are premultiplied by alpha, as the rasterizer produces them.
    /// Pages render onto opaque white, so alpha is always fully opaque and
    /// premultiplied equals straight color; the tone math is exact there. A
    /// translucent pixel would need un-premultiplying first.
    fn apply(self, rgba: &mut [u8], width: u32, protected: &[Rect]) {
        let Self::Recolor { background, ink } = self else {
            return;
        };
        let ink = ink.map(f32::from);
        let background = background.map(f32::from);
        let width = width as usize;
        for (index, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let position = Point::new((index % width) as f64 + 0.5, (index / width) as f64 + 0.5);
            if protected.iter().any(|region| region.contains(position)) {
                continue;
            }
            let [red, green, blue, _] = pixel.map(f32::from);
            let luma = (0.2126 * red + 0.7152 * green + 0.0722 * blue) / 255.0;
            let chroma = red.max(green).max(blue) - red.min(green).min(blue);
            let color = (chroma / Self::COLOR_CHROMA).clamp(0.0, 1.0);
            for channel in 0..3 {
                let toned = ink[channel] + (background[channel] - ink[channel]) * luma;
                let original = f32::from(pixel[channel]);
                pixel[channel] = (toned + (original - toned) * color).round() as u8;
            }
        }
    }
}

/// A finished (or failed) piece of PDF work.
#[derive(Clone)]
pub enum RenderOutcome {
    /// A document finished loading.
    Loaded {
        /// Document this outcome belongs to.
        doc_id: String,
        /// Request generation the outcome answers.
        generation: u64,
        /// Total pages in the document.
        page_count: u32,
        /// The document outline, when it has one.
        toc: Vec<TocEntry>,
        /// Height / width of every page, in page order.
        aspects: Vec<f32>,
    },
    /// One tile finished rasterizing.
    Rendered {
        /// Document this outcome belongs to.
        doc_id: String,
        /// Request generation the outcome answers.
        generation: u64,
        /// Zero-based page that was rendered.
        page: u32,
        /// Render width the tile was produced at.
        width: u32,
        /// Tone the tile was rendered in.
        tone: PageTone,
        /// The rasterized slice.
        tile: PageTile,
        /// Selectable text layer for the page.
        text: Arc<Vec<TextGlyph>>,
        /// Clickable link regions of the page.
        links: Arc<Vec<PageLink>>,
        /// Worker time spent on this tile, in milliseconds.
        elapsed_ms: u64,
    },
    /// One chunk of a document search finished.
    Searched {
        /// Document this outcome belongs to.
        doc_id: String,
        /// Request generation the outcome answers.
        generation: u64,
        /// Id of the search session this chunk belongs to.
        search_id: u64,
        /// Query the chunk searched for.
        query: String,
        /// Matches found in this chunk.
        matches: Vec<SearchMatch>,
        /// Page to continue from, or `None` when the document is covered.
        next_page: Option<u32>,
    },
    /// A document search could not run and produced no matches.
    SearchFailed {
        /// Document this outcome belongs to.
        doc_id: String,
        /// Request generation the outcome answers.
        generation: u64,
        /// Id of the search session that failed.
        search_id: u64,
        /// Human-readable failure detail.
        message: String,
    },
    /// Loading or rendering failed.
    Failed {
        /// Document this outcome belongs to.
        doc_id: String,
        /// Request generation the outcome answers.
        generation: u64,
        /// Page that failed, when the failure is page-scoped.
        page: Option<u32>,
        /// Human-readable failure detail.
        message: String,
    },
    /// The worker released the loaded document, its mapped file, and its
    /// cached tiles.
    Closed,
}

enum Command {
    Open {
        doc_id: String,
        path: PathBuf,
        generation: u64,
    },
    /// Release the loaded document, its mapped file, and its cached tiles.
    Close,
    Render {
        doc_id: String,
        generation: u64,
        page: u32,
        width: u32,
        tile: u32,
        tone: PageTone,
    },
    /// The tiles the UI currently wants. Queued renders outside it are
    /// dropped instead of being rasterized for nothing, and cached tiles
    /// outside it are released.
    Viewport {
        doc_id: String,
        page: u32,
        width: u32,
        first: u32,
        last: u32,
        tone: PageTone,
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
    ///
    /// Opened documents are read into memory. Use
    /// [`PdfRenderer::start_for_library`] to memory-map the library's own
    /// immutable files instead.
    #[must_use]
    pub fn start() -> (Self, PdfEvents) {
        Self::start_with_library(None)
    }

    /// Start the rendering thread for a library whose PDFs live directly in
    /// `library_dir`.
    ///
    /// A document whose file is the library's content-addressed copy
    /// (`<library_dir>/<doc_id>.pdf`) is memory-mapped, so the OS can page it
    /// in and out instead of the process keeping the whole PDF resident. Any
    /// other file — a mounted bucket object registered in place at
    /// `<mount>/<key>` — is read into memory instead: the mount client or
    /// another process can truncate or rewrite it at any time, and reading a
    /// stale mapping past the new end of file raises `SIGBUS`, which takes
    /// down the whole process.
    #[must_use]
    pub fn start_for_library(library_dir: PathBuf) -> (Self, PdfEvents) {
        Self::start_with_library(Some(library_dir))
    }

    fn start_with_library(library_dir: Option<PathBuf>) -> (Self, PdfEvents) {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = async_mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("genesis-pdf".to_string())
            .spawn(move || worker_loop(command_rx, event_tx, library_dir))
            .expect("failed to spawn PDF rendering thread");
        (Self { tx: command_tx }, PdfEvents { rx: event_rx })
    }

    /// Load a document from its current file, replacing any previously loaded
    /// one, and report its shape via `Loaded`.
    pub fn open(&self, doc_id: &str, path: PathBuf, generation: u64) {
        let _ = self.tx.send(Command::Open {
            doc_id: doc_id.to_string(),
            path,
            generation,
        });
    }

    /// Release the currently loaded document and all of its cached tiles.
    /// The worker reports [`RenderOutcome::Closed`] once they are dropped.
    pub fn close(&self) {
        let _ = self.tx.send(Command::Close);
    }

    /// Rasterize one tile of one page at `width` pixels, toned for the theme.
    pub fn render(
        &self,
        doc_id: &str,
        generation: u64,
        page: u32,
        width: u32,
        tile: u32,
        tone: PageTone,
    ) {
        let _ = self.tx.send(Command::Render {
            doc_id: doc_id.to_string(),
            generation,
            page,
            width,
            tile,
            tone,
        });
    }

    /// Tell the worker which tiles are on screen, so queued renders for tiles
    /// that scrolled away are skipped.
    pub fn viewport(
        &self,
        doc_id: &str,
        page: u32,
        width: u32,
        first: u32,
        last: u32,
        tone: PageTone,
    ) {
        let _ = self.tx.send(Command::Viewport {
            doc_id: doc_id.to_string(),
            page,
            width,
            first,
            last,
            tone,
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
    /// Wait for the next render outcome, or `None` when the stream ends.
    pub async fn next(&mut self) -> Option<RenderOutcome> {
        self.rx.recv().await
    }
}

fn worker_loop(
    commands: mpsc::Receiver<Command>,
    events: async_mpsc::UnboundedSender<RenderOutcome>,
    library_dir: Option<PathBuf>,
) {
    let mut current: Option<LoadedDoc> = None;
    // The tiles the UI last asked for. Renders queued before a scroll or page
    // change are dropped instead of being rasterized for nothing.
    let mut wanted: Option<(String, u32, u32, u32, u32, PageTone)> = None;
    while let Ok(command) = commands.recv() {
        match command {
            Command::Open {
                doc_id,
                path,
                generation,
            } => {
                wanted = None;
                // Always read the file again: the document at `path` may have
                // changed since it was last loaded (a mounted bucket object
                // refreshed in place, or a PDF repaired on disk), so replaying
                // an existing parse under the same id would serve stale pages,
                // text, and outline.
                current = None;
                let immutable = library_dir
                    .as_deref()
                    .is_some_and(|dir| is_library_file(dir, &doc_id, &path));
                match LoadedDoc::load(&doc_id, &path, immutable) {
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
            Command::Close => {
                current = None;
                wanted = None;
                let _ = events.send(RenderOutcome::Closed);
            }
            Command::Viewport {
                doc_id,
                page,
                width,
                first,
                last,
                tone,
            } => {
                if let Some(doc) = current.as_mut().filter(|doc| doc.doc_id == doc_id) {
                    doc.retain_viewport(page, width.clamp(64, MAX_RENDER_WIDTH), first, last, tone);
                }
                wanted = Some((doc_id, page, width, first, last, tone));
            }
            Command::Render {
                doc_id,
                generation,
                page,
                width,
                tile,
                tone,
            } => {
                if let Some((wanted_doc, wanted_page, wanted_width, first, last, wanted_tone)) =
                    &wanted
                    && (*wanted_doc != doc_id
                        || *wanted_page != page
                        || *wanted_width != width
                        || tile < *first
                        || tile > *last
                        || *wanted_tone != tone)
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
                match doc.render_tile(page, width, tile, tone) {
                    Ok((tile, text, links)) => {
                        let _ = events.send(RenderOutcome::Rendered {
                            doc_id,
                            generation,
                            page,
                            width,
                            tone,
                            tile,
                            text,
                            links,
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
                    let _ = events.send(RenderOutcome::SearchFailed {
                        doc_id,
                        generation,
                        search_id,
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

/// The transform from PDF user space to slice pixels for `page` rendered at
/// `scale`, starting `top` pixels down the page.
fn page_slice_transform(
    page: &hayro::hayro_syntax::page::Page<'_>,
    scale: f32,
    top: f32,
) -> Affine {
    Affine::translate((0.0, -f64::from(top)))
        * Affine::scale(f64::from(scale))
        * page.initial_transform(true).to_kurbo()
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
    let transform = page_slice_transform(page, scale, top);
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

/// Turn a white-backed pixmap into a GPU image, toning it for the theme while
/// leaving the pixels inside `protected` as printed.
fn render_image(pixmap: Pixmap, tone: PageTone, protected: &[Rect]) -> Option<Arc<RenderImage>> {
    if tone == PageTone::Natural {
        return render_image_from_pixmap(pixmap);
    }
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    let mut rgba = pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
    tone.apply(&mut rgba, width, protected);
    render_image_from_rgba_buffer(width, height, rgba)
}

/// Consume a vello pixmap and turn its premultiplied RGBA pixels into the BGRA
/// `RenderImage` GPUI uploads to the GPU, reusing the pixmap's pixel buffer.
pub(crate) fn render_image_from_pixmap(pixmap: Pixmap) -> Option<Arc<RenderImage>> {
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    let rgba = pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
    render_image_from_rgba_buffer(width, height, rgba)
}

/// Turn an owned RGBA image into the BGRA `RenderImage` GPUI uploads, swapping
/// red and blue in place.
pub(crate) fn render_image_from_rgba_image(rgba: image::RgbaImage) -> Option<Arc<RenderImage>> {
    let (width, height) = rgba.dimensions();
    render_image_from_rgba_buffer(width, height, rgba.into_raw())
}

fn render_image_from_rgba_buffer(
    width: u32,
    height: u32,
    mut bgra: Vec<u8>,
) -> Option<Arc<RenderImage>> {
    // GPUI uploads BGRA, so swap R and B in place rather than allocating a
    // second full-size buffer.
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Whether `path` is the library's immutable, content-addressed copy of
/// `doc_id`: `<library_dir>/<doc_id>.pdf`.
///
/// The library writes such files under a staging name and publishes them with
/// a rename, and never rewrites or truncates them in place, so a mapping of
/// one stays valid for as long as it is held (a removed or replaced file keeps
/// its old inode alive through the open descriptor). Everything else the
/// worker can open — a mounted bucket object registered in place at
/// `<mount>/<key>` — is owned by the mount client or another process, which
/// can truncate or rewrite it at any time.
pub(crate) fn is_library_file(library_dir: &Path, doc_id: &str, path: &Path) -> bool {
    path.parent() == Some(library_dir)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".pdf"))
            == Some(doc_id)
}

/// The bytes backing an open PDF file.
///
/// Immutable library copies are memory-mapped, so the OS pages them in and out
/// instead of the process keeping the whole file resident. Files outside the
/// library are copied into memory: a mapped file that another process
/// truncates raises `SIGBUS` on the next access past the new end of file, and
/// a signal cannot be caught by `catch_unwind` — it kills the whole process.
pub(crate) enum PdfBytes {
    Mapped(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl AsRef<[u8]> for PdfBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Mapped(mapped) => mapped,
            Self::Owned(owned) => owned,
        }
    }
}

/// Read a PDF's bytes, memory-mapping the file only when it is known to be
/// immutable. Callers must pass `immutable = true` only for library copies
/// (see [`is_library_file`]).
pub(crate) fn read_pdf(path: &Path, immutable: bool) -> std::io::Result<PdfBytes> {
    if immutable {
        let file = std::fs::File::open(path)?;
        // SAFETY: only content-addressed library files are mapped. The library
        // publishes them by rename and never changes them in place, so the
        // bytes stay valid for as long as the map — and the document that
        // holds it — is alive.
        unsafe { memmap2::Mmap::map(&file) }.map(PdfBytes::Mapped)
    } else {
        // Copy the bytes out of the file instead of mapping it. A mounted
        // bucket object can be truncated or rewritten by the mount client at
        // any moment; reading through a mapping of a shortened file would
        // raise SIGBUS.
        std::fs::read(path).map(PdfBytes::Owned)
    }
}

/// Cache key of a rendered page tile: page, render width, tile index, and the
/// tone it was rendered in.
type TileKey = (u32, u32, u32, PageTone);

struct LoadedDoc {
    doc_id: String,
    pdf: Pdf,
    toc: Vec<TocEntry>,
    interpreter_settings: InterpreterSettings,
    render_settings: RenderSettings,
    cache_order: VecDeque<TileKey>,
    bitmaps: HashMap<TileKey, CachedTile>,
    bitmap_bytes: usize,
    bitmap_budget: usize,
    /// Text and image regions by page, in least-recently-used order.
    /// Extracting them is far slower than a tile render, so recent pages stay
    /// cached across widths, but old pages are evicted to bound memory.
    artifacts: HashMap<u32, PageArtifacts>,
    artifact_order: VecDeque<u32>,
}

/// What a page yields on first use: its selectable text, clickable links,
/// and the regions its images cover.
#[derive(Clone)]
struct PageArtifacts {
    text: Arc<Vec<TextGlyph>>,
    /// Clickable link regions, in normalized page coordinates.
    links: Arc<Vec<PageLink>>,
    /// Regions covered by images that should keep their printed colors, in
    /// PDF user space. Filled on first use by a themed render: natural-color
    /// pages never need them.
    image_regions: Option<Arc<Vec<Rect>>>,
}

struct CachedTile {
    image: Arc<RenderImage>,
    bytes: usize,
}

/// A rasterized tile plus the page's text layer and link regions.
type RenderedTile = (PageTile, Arc<Vec<TextGlyph>>, Arc<Vec<PageLink>>);

impl LoadedDoc {
    fn load(doc_id: &str, path: &Path, immutable: bool) -> Result<Self, String> {
        let bytes = read_pdf(path, immutable)
            .map_err(|err| format!("could not read {}: {err}", path.display()))?;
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
            artifacts: HashMap::new(),
            artifact_order: VecDeque::new(),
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
                        if width > 0.0 {
                            height / width
                        } else {
                            DEFAULT_ASPECT
                        }
                    })
                    .unwrap_or(DEFAULT_ASPECT)
            })
            .collect()
    }

    /// Render one tile of a page at `width` device pixels, toned for the
    /// interface theme.
    fn render_tile(
        &mut self,
        page_index: u32,
        width: u32,
        tile_index: u32,
        tone: PageTone,
    ) -> Result<RenderedTile, String> {
        let layout = PageLayout::new(width, page_aspect(&self.pdf, page_index)?);
        let span = layout.tile(tile_index).ok_or_else(|| {
            format!(
                "tile {tile_index} does not exist on page {}",
                page_index + 1
            )
        })?;
        let key = (page_index, width, tile_index, tone);
        if let Some(cached) = self.bitmaps.get(&key) {
            let image = cached.image.clone();
            self.touch_bitmap(key);
            let artifacts = self.artifacts_for(page_index, false);
            return Ok((
                PageTile {
                    index: tile_index,
                    count: layout.tile_count(),
                    image,
                    top: span.top,
                    bottom: span.bottom,
                },
                artifacts.text,
                artifacts.links,
            ));
        }

        let artifacts = self.artifacts_for(page_index, tone != PageTone::Natural);
        let text = artifacts.text;
        let links = artifacts.links;
        let image_regions = artifacts.image_regions.unwrap_or_default();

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
        let (page_width, _) = page.render_dimensions();
        let scale = width as f32 / page_width;
        let height = (span.bottom_px - span.top_px).ceil().max(1.0) as u16;
        // The shared layout already bounds every tile to the byte budget; keep
        // the allocation site honest and trim the few rows f32 rounding can
        // add on pathologically tall pages.
        let max_rows = MAX_TILE_BYTES / 4 / width.max(1) as usize;
        debug_assert!(
            usize::from(height) <= max_rows,
            "tile {tile_index} of page {}: {width}x{height} exceeds the {MAX_TILE_BYTES}-byte tile budget",
            page_index + 1
        );
        let height = height.min(u16::try_from(max_rows).unwrap_or(u16::MAX));
        // Image regions are in user space; map them onto this slice's pixels.
        let transform = page_slice_transform(page, scale, span.top_px);
        let protected: Vec<Rect> = image_regions
            .iter()
            .map(|region| transform.transform_rect_bbox(*region))
            .collect();

        let pixmap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            render_page_slice(
                page,
                &RenderCache::new(),
                interpreter_settings,
                render_settings,
                scale,
                (width as u16, height),
                span.top_px,
            )
        }))
        .map_err(|_| "the PDF renderer panicked on this page".to_string())?;

        let pixmap_width = u32::from(pixmap.width());
        let pixmap_height = u32::from(pixmap.height());
        let image = render_image(pixmap, tone, &protected)
            .ok_or_else(|| "renderer produced an invalid pixel buffer".to_string())?;
        let bytes = pixmap_width as usize * pixmap_height as usize * 4;
        debug_assert!(
            bytes <= MAX_TILE_BYTES,
            "tile {tile_index} of page {}: {pixmap_width}x{pixmap_height} is {bytes} bytes",
            page_index + 1
        );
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
                count: layout.tile_count(),
                image,
                top: span.top,
                bottom: span.bottom,
            },
            text,
            links,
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
            for (start, glyph_end) in TextFlow::new(&glyphs).find(query) {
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

    /// The page's text layer and, when `with_regions` asks for them, image
    /// regions, extracted on first use and kept among the most recently used
    /// pages.
    fn artifacts_for(&mut self, page_index: u32, with_regions: bool) -> PageArtifacts {
        if let Some(artifacts) = self.artifacts.get_mut(&page_index) {
            if with_regions && artifacts.image_regions.is_none() {
                artifacts.image_regions = Some(Arc::new(image_regions::protected_regions(
                    &self.pdf, page_index,
                )));
            }
            let artifacts = artifacts.clone();
            self.touch_artifacts(page_index);
            return artifacts;
        }
        let text = page_text(&self.pdf, page_index);
        let artifacts = PageArtifacts {
            links: page_links(&self.pdf, page_index, &text),
            text,
            image_regions: with_regions
                .then(|| Arc::new(image_regions::protected_regions(&self.pdf, page_index))),
        };
        self.artifacts.insert(page_index, artifacts.clone());
        self.touch_artifacts(page_index);
        while self.artifacts.len() > TEXT_CACHE_PAGES {
            let Some(oldest) = self.artifact_order.pop_front() else {
                break;
            };
            self.artifacts.remove(&oldest);
        }
        artifacts
    }

    fn touch_artifacts(&mut self, page_index: u32) {
        if let Some(index) = self
            .artifact_order
            .iter()
            .position(|cached| *cached == page_index)
        {
            self.artifact_order.remove(index);
        }
        self.artifact_order.push_back(page_index);
    }

    /// Drop cached tiles outside the visible range (plus a small margin):
    /// other pages, render widths, tones, or tiles far offscreen. The UI
    /// keeps only the visible tiles too, so holding the rest here would pin
    /// their bitmaps and GPU atlas textures after a scroll, page turn, zoom,
    /// or theme switch.
    fn retain_viewport(&mut self, page: u32, width: u32, first: u32, last: u32, tone: PageTone) {
        let first = first.saturating_sub(VIEWPORT_CACHE_MARGIN_TILES);
        let last = last.saturating_add(VIEWPORT_CACHE_MARGIN_TILES);
        let mut dropped = 0;
        self.bitmaps.retain(|key, tile| {
            let keep =
                key.0 == page && key.1 == width && key.3 == tone && key.2 >= first && key.2 <= last;
            if !keep {
                dropped += tile.bytes;
            }
            keep
        });
        if dropped > 0 {
            self.bitmap_bytes -= dropped;
            let bitmaps = &self.bitmaps;
            self.cache_order.retain(|key| bitmaps.contains_key(key));
        }
    }

    /// Insert a rendered tile, evicting least recently used tiles while the
    /// cache is over budget.
    fn remember_bitmap(&mut self, key: TileKey, tile: CachedTile) {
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

    fn touch_bitmap(&mut self, key: TileKey) {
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

/// Extract a page's link regions (annotations plus URL-looking text),
/// dropping links that fail to parse rather than failing the page.
fn page_links(pdf: &Pdf, page_index: u32, glyphs: &[TextGlyph]) -> Arc<Vec<PageLink>> {
    Arc::new(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::links::page_links(pdf, page_index, glyphs)
        }))
        .unwrap_or_default(),
    )
}

/// Height / width of one page, rejecting pages with no drawable size.
fn page_aspect(pdf: &Pdf, page_index: u32) -> Result<f32, String> {
    let pages = pdf.pages();
    let page = pages
        .get(page_index as usize)
        .ok_or_else(|| format!("page {} does not exist", page_index + 1))?;
    let (width, height) = page.render_dimensions();
    if width <= 0.0 || height <= 0.0 {
        return Err("page has an empty size".to_string());
    }
    Ok(height / width)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a one-page PDF with a valid cross-reference table.
    fn tiny_pdf() -> Vec<u8> {
        pdf_with_size(200.0, 300.0)
    }

    fn pdf_with_size(width: f32, height: f32) -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] >>"),
        ])
    }

    /// A one-page PDF with `width` x `height` user-space units and one content
    /// stream.
    fn pdf_with_content(width: f32, height: f32, content: &str) -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents 4 0 R >>"
            ),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ])
    }

    fn pdf_with_pages(page_count: usize) -> Vec<u8> {
        let kids: Vec<String> = (0..page_count)
            .map(|index| format!("{} 0 R", index + 3))
            .collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
                kids.join(" ")
            ),
        ];
        for _ in 0..page_count {
            objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string());
        }
        build_pdf(&objects)
    }

    fn build_pdf(objects: &[String]) -> Vec<u8> {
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
        (LoadedDoc::load("tiny", &path, true).unwrap(), dir)
    }

    /// A one-page PDF whose outline entry targets the named destination
    /// `chapter`, served by a `/Names /Dests` name tree that is a chain of
    /// `chain_len` nodes (`<< /Kids [next 0 R] >>`) ending in the `/Names`
    /// entry.
    fn pdf_with_name_tree(chain_len: usize) -> Vec<u8> {
        let first_node = 6;
        let last_node = first_node + chain_len - 1;
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names << /Dests 6 0 R >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>".to_string(),
            "<< /Type /Outlines /First 5 0 R /Last 5 0 R /Count 1 >>".to_string(),
            "<< /Title (Chapter One) /Parent 4 0 R /Dest (chapter) >>".to_string(),
        ];
        for node in first_node..=last_node {
            if node < last_node {
                objects.push(format!("<< /Kids [{} 0 R] >>", node + 1));
            } else {
                objects.push("<< /Names [(chapter) [3 0 R /Fit]] >>".to_string());
            }
        }
        build_pdf(&objects)
    }

    /// CR-D-34: opening a document whose `/Names /Dests` name tree is a deep
    /// chain of `/Kids` overflowed the worker thread's stack while its outline
    /// was extracted.
    #[test]
    fn opening_a_document_with_a_deep_name_tree_reports_its_outline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep-name-tree.pdf");
        std::fs::write(&path, pdf_with_name_tree(100_000)).unwrap();

        let (renderer, mut events) = PdfRenderer::start();
        renderer.open("deep", path, 1);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        match runtime.block_on(events.next()) {
            Some(RenderOutcome::Loaded { toc, .. }) => {
                assert_eq!(toc.len(), 1);
                assert_eq!(toc[0].title, "Chapter One");
                assert_eq!(toc[0].page, Some(0));
            }
            Some(RenderOutcome::Failed { message, .. }) => {
                panic!("worker could not load the document: {message}");
            }
            Some(_) => panic!("unexpected outcome before the load finished"),
            None => panic!("worker ended without reporting the load"),
        }
    }

    #[test]
    fn renders_a_page_at_the_requested_width() {
        let (mut doc, _dir) = loaded_doc();
        assert_eq!(doc.page_count(), 1);
        let layout = PageLayout::new(100, 1.5);
        assert_eq!(layout.tile_count(), 1);
        let (tile, text, _links) = doc.render_tile(0, 100, 0, PageTone::Natural).unwrap();
        assert!(text.is_empty(), "the synthetic page has no text");
        assert_eq!(tile.count, layout.tile_count());
        assert_eq!(tile.index, 0);
        let size = tile.image.size(0);
        assert_eq!(size.width.0, 100);
        assert_eq!(size.height.0, 150);
        let span = layout.tile(0).unwrap();
        assert_eq!(tile.top, span.top);
        assert_eq!(tile.bottom, span.bottom);
        assert_eq!((tile.top, tile.bottom), (0.0, 1.0));
    }

    #[test]
    fn caches_rendered_tiles() {
        let (mut doc, _dir) = loaded_doc();
        let first = doc
            .render_tile(0, 100, 0, PageTone::Natural)
            .unwrap()
            .0
            .image;
        let second = doc
            .render_tile(0, 100, 0, PageTone::Natural)
            .unwrap()
            .0
            .image;
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn keeps_a_tile_per_tone() {
        let (mut doc, _dir) = loaded_doc();
        let natural = doc
            .render_tile(0, 100, 0, PageTone::Natural)
            .unwrap()
            .0
            .image;
        let recolored = doc
            .render_tile(
                0,
                100,
                0,
                PageTone::Recolor {
                    background: [28, 26, 23],
                    ink: [235, 229, 216],
                },
            )
            .unwrap()
            .0
            .image;
        assert!(!Arc::ptr_eq(&natural, &recolored));
        assert_eq!(doc.bitmaps.len(), 2);
    }

    #[test]
    fn computes_image_regions_only_for_themed_renders() {
        let (mut doc, _dir) = loaded_doc();
        doc.render_tile(0, 100, 0, PageTone::Natural).unwrap();
        assert!(doc.artifacts[&0].image_regions.is_none());
        doc.render_tile(
            0,
            100,
            0,
            PageTone::Recolor {
                background: [28, 26, 23],
                ink: [235, 229, 216],
            },
        )
        .unwrap();
        assert!(doc.artifacts[&0].image_regions.is_some());
    }

    #[test]
    fn reports_out_of_range_pages() {
        let (mut doc, _dir) = loaded_doc();
        assert!(doc.render_tile(5, 100, 0, PageTone::Natural).is_err());
    }

    #[test]
    fn bounds_the_page_text_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.pdf");
        let page_count = TEXT_CACHE_PAGES + 4;
        std::fs::write(&path, pdf_with_pages(page_count)).unwrap();
        let mut doc = LoadedDoc::load("many", &path, true).unwrap();

        // Visit pages 0 through 6, leaving pages 3..=6 cached.
        let newest = (TEXT_CACHE_PAGES + 3) as u32;
        for page in 0..newest {
            doc.artifacts_for(page, false);
        }
        assert_eq!(doc.artifacts.len(), TEXT_CACHE_PAGES);
        assert!(!doc.artifacts.contains_key(&0));
        assert!(!doc.artifacts.contains_key(&1));
        assert!(!doc.artifacts.contains_key(&2));
        assert!(doc.artifacts.contains_key(&(TEXT_CACHE_PAGES as u32 - 1)));

        // Reusing the oldest cached page keeps it in cache, so the next insert
        // evicts the page that became least recent instead.
        let touched = TEXT_CACHE_PAGES as u32 - 1;
        doc.artifacts_for(touched, false);
        let next = newest;
        doc.artifacts_for(next, false);
        assert!(doc.artifacts.contains_key(&touched));
        assert!(!doc.artifacts.contains_key(&(touched + 1)));
        assert!(doc.artifacts.contains_key(&next));
    }

    #[test]
    fn tones_a_page_between_ink_and_background() {
        // White paper becomes the background, black ink the ink color, and
        // alpha is left alone.
        let mut pixels = vec![255, 255, 255, 255, 0, 0, 0, 128];
        PageTone::Recolor {
            background: [28, 26, 23],
            ink: [235, 229, 216],
        }
        .apply(&mut pixels, 2, &[]);
        assert_eq!(&pixels[0..4], &[28, 26, 23, 255]);
        assert_eq!(&pixels[4..8], &[235, 229, 216, 128]);
    }

    #[test]
    fn keeps_colored_content_in_color() {
        // A saturated figure stays as printed while the white paper around
        // it still becomes the background.
        let mut pixels = vec![200, 60, 40, 255, 255, 255, 255, 255];
        PageTone::Recolor {
            background: [28, 26, 23],
            ink: [235, 229, 216],
        }
        .apply(&mut pixels, 2, &[]);
        assert_eq!(&pixels[0..4], &[200, 60, 40, 255]);
        assert_eq!(&pixels[4..8], &[28, 26, 23, 255]);
    }

    #[test]
    fn leaves_protected_pixels_as_printed() {
        // The first pixel lies inside the protected image region, the second
        // outside it.
        let mut pixels = vec![255, 255, 255, 255, 255, 255, 255, 255];
        PageTone::Recolor {
            background: [28, 26, 23],
            ink: [235, 229, 216],
        }
        .apply(&mut pixels, 2, &[Rect::new(0.0, 0.0, 1.0, 1.0)]);
        assert_eq!(&pixels[0..4], &[255, 255, 255, 255]);
        assert_eq!(&pixels[4..8], &[28, 26, 23, 255]);
    }

    #[test]
    fn natural_tone_keeps_the_documents_colors() {
        let mut pixels = vec![12, 200, 90, 255];
        PageTone::Natural.apply(&mut pixels, 1, &[]);
        assert_eq!(pixels, vec![12, 200, 90, 255]);
    }

    #[test]
    fn drops_cached_tiles_the_viewport_cannot_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two.pdf");
        std::fs::write(&path, pdf_with_pages(2)).unwrap();
        let mut doc = LoadedDoc::load("two", &path, true).unwrap();

        // Seed tiles on two pages and several indices of the current page
        // with tiny images; only the retained range plus its margin survives.
        let mut add = |key: TileKey| {
            let image = render_image_from_rgba_buffer(1, 1, vec![0, 0, 0, 255]).unwrap();
            doc.remember_bitmap(key, CachedTile { image, bytes: 4 });
        };
        add((0, 100, 0, PageTone::Natural));
        add((0, 100, 1, PageTone::Natural));
        add((0, 100, 2, PageTone::Natural));
        add((0, 100, 3, PageTone::Natural));
        add((1, 100, 0, PageTone::Natural));
        assert_eq!(doc.bitmaps.len(), 5);
        assert_eq!(doc.bitmap_bytes, 20);

        doc.retain_viewport(0, 100, 1, 1, PageTone::Natural);
        assert_eq!(doc.bitmaps.len(), 3);
        for index in [0, 1, 2] {
            assert!(
                doc.bitmaps
                    .contains_key(&(0, 100, index, PageTone::Natural))
            );
        }
        assert_eq!(doc.cache_order.len(), 3);
        assert_eq!(doc.bitmap_bytes, 12);

        // Changing width or tone drops the visible tile too.
        doc.retain_viewport(0, 101, 1, 1, PageTone::Natural);
        assert!(doc.bitmaps.is_empty());
        assert_eq!(doc.bitmap_bytes, 0);
        assert!(doc.cache_order.is_empty());

        let recolor = PageTone::Recolor {
            background: [28, 26, 23],
            ink: [235, 229, 216],
        };
        let image = render_image_from_rgba_buffer(1, 1, vec![0, 0, 0, 255]).unwrap();
        doc.remember_bitmap(
            (0, 100, 1, PageTone::Natural),
            CachedTile { image, bytes: 4 },
        );
        doc.retain_viewport(0, 100, 1, 1, recolor);
        assert!(doc.bitmaps.is_empty());
        assert_eq!(doc.bitmap_bytes, 0);
    }

    #[test]
    fn closing_the_document_releases_it_for_later_renders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tiny.pdf");
        std::fs::write(&path, tiny_pdf()).unwrap();

        let (renderer, mut events) = PdfRenderer::start();
        renderer.open("tiny", path, 1);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(matches!(
            runtime.block_on(events.next()),
            Some(RenderOutcome::Loaded { .. })
        ));

        renderer.close();
        assert!(matches!(
            runtime.block_on(events.next()),
            Some(RenderOutcome::Closed)
        ));
        renderer.render("tiny", 1, 0, 100, 0, PageTone::Natural);
        match runtime.block_on(events.next()) {
            Some(RenderOutcome::Failed { page, message, .. }) => {
                assert_eq!(page, Some(0));
                assert!(
                    message.contains("not open"),
                    "unexpected failure: {message}"
                );
            }
            Some(_) => panic!("a closed document should not render"),
            None => panic!("worker ended without reporting the failure"),
        }
    }

    #[test]
    fn only_the_librarys_own_copy_is_safe_to_map() {
        let dir = tempfile::tempdir().unwrap();
        let library_dir = dir.path().join("library");
        let mount_dir = dir.path().join("mount");
        std::fs::create_dir_all(&library_dir).unwrap();
        std::fs::create_dir_all(&mount_dir).unwrap();

        assert!(is_library_file(
            &library_dir,
            "abc123",
            &library_dir.join("abc123.pdf")
        ));
        // A mounted bucket object registered in place, an unrelated library
        // file, another document's copy, and a nested file are all external.
        assert!(!is_library_file(
            &library_dir,
            "abc123",
            &mount_dir.join("abc123.pdf")
        ));
        assert!(!is_library_file(
            &library_dir,
            "abc123",
            &mount_dir.join("book.pdf")
        ));
        assert!(!is_library_file(
            &library_dir,
            "abc123",
            &library_dir.join("book.pdf")
        ));
        assert!(!is_library_file(
            &library_dir,
            "abc123",
            &library_dir.join("nested").join("abc123.pdf")
        ));
    }

    #[test]
    fn external_files_are_copied_while_library_copies_are_mapped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.pdf");
        let bytes = tiny_pdf();
        std::fs::write(&path, &bytes).unwrap();

        let copied = read_pdf(&path, false).unwrap();
        assert!(matches!(copied, PdfBytes::Owned(_)));
        assert_eq!(copied.as_ref(), bytes.as_slice());

        let mapped = read_pdf(&path, true).unwrap();
        assert!(matches!(mapped, PdfBytes::Mapped(_)));
        assert_eq!(mapped.as_ref(), bytes.as_slice());
    }

    #[test]
    fn a_copied_document_survives_the_file_being_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mounted-book.pdf");
        std::fs::write(&path, tiny_pdf()).unwrap();

        // The worker opens a mounted object as a private copy; truncating the
        // file underneath it must not invalidate the open document.
        let mut doc = LoadedDoc::load("mounted-book", &path, false).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);

        if let Err(error) = doc.render_tile(0, 100, 0, PageTone::Natural) {
            panic!("the private copy should still render: {error}");
        }
    }

    #[test]
    fn evicts_tiles_past_the_byte_budget() {
        let (mut doc, _dir) = loaded_doc();
        doc.bitmap_budget = 1;
        doc.render_tile(0, 100, 0, PageTone::Natural).unwrap();
        assert_eq!(doc.bitmaps.len(), 1);
        doc.render_tile(0, 101, 0, PageTone::Natural).unwrap();
        assert_eq!(doc.bitmaps.len(), 1);
        assert!(doc.bitmaps.contains_key(&(0, 101, 0, PageTone::Natural)));
        let size = doc.bitmaps[&(0, 101, 0, PageTone::Natural)].image.size(0);
        assert_eq!(
            doc.bitmap_bytes,
            u32::from(size.width) as usize * u32::from(size.height) as usize * 4
        );
    }

    /// CR-D-40: a tall page at a wide render width used to clamp the tile
    /// height up to a 4800-row floor, so a single 3200px-wide tile allocated
    /// 3200x4800x4 = 61,440,000 bytes instead of staying inside the tile byte
    /// budget. The tile must be budget-sized and cover exactly its layout span.
    #[test]
    fn wide_tall_page_tiles_stay_within_the_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tall.pdf");
        // 200x3000 user units: aspect 15 -> 48,000 rendered px at 3200 wide.
        std::fs::write(&path, pdf_with_size(200.0, 3000.0)).unwrap();
        let mut doc = LoadedDoc::load("tall", &path, true).unwrap();

        let width = MAX_RENDER_WIDTH;
        let layout = PageLayout::new(width, 15.0);
        let count = layout.tile_count();
        assert!(count > 1, "the tall page must split into several tiles");
        let last = count - 1;
        let budget_rows = MAX_TILE_BYTES / 4 / width as usize;

        // First, one middle, and the partial last tile: enough to cover full
        // and clipped spans without rasterizing every tile of the page.
        let mut cached_bytes = 0;
        for index in [0, count / 2, last] {
            let span = layout.tile(index).unwrap();
            let expected_rows = (span.bottom_px - span.top_px).ceil().max(1.0) as usize;
            let (tile, _, _) = doc.render_tile(0, width, index, PageTone::Natural).unwrap();

            assert_eq!(tile.index, index);
            assert_eq!(tile.count, count);
            // The tile reports exactly the span the layout asked for.
            assert_eq!((tile.top, tile.bottom), (span.top, span.bottom));

            let size = tile.image.size(0);
            assert_eq!(size.width.0, width as i32);
            assert_eq!(
                size.height.0 as usize, expected_rows,
                "tile {index} must cover its requested span exactly"
            );
            let bytes = width as usize * expected_rows * 4;
            assert!(
                bytes <= MAX_TILE_BYTES,
                "tile {index} allocated {bytes} bytes, over the {MAX_TILE_BYTES}-byte budget"
            );
            if index == last {
                assert!(
                    expected_rows <= budget_rows && expected_rows > 0,
                    "last tile {index} has {expected_rows} rows"
                );
            } else {
                assert_eq!(
                    expected_rows, budget_rows,
                    "full tile {index} should use the whole budget"
                );
            }
            // The worker's cache records the bytes of the pixmap it allocated.
            let recorded = doc.bitmaps[&(0, width, index, PageTone::Natural)].bytes;
            assert_eq!(recorded, bytes, "tile {index} recorded a different size");
            cached_bytes += bytes;
        }
        assert_eq!(doc.bitmap_bytes, cached_bytes);
        assert!(doc.bitmap_bytes <= BITMAP_CACHE_BYTES);

        // Accounting for all tiles: rows run from 0 to the page bottom with no
        // gaps, overlaps, or rows beyond the budget.
        assert_eq!(count, 37);
        assert_eq!(budget_rows, 1310);
        let last_rows = (layout.tile(last).unwrap().bottom_px - layout.tile(last).unwrap().top_px)
            .ceil() as usize;
        assert_eq!(last_rows, 840);
        let page_rows = (15.0 * width as f32).ceil() as usize;
        let mut next_row = 0.0;
        let mut total_rows = 0;
        for index in 0..count {
            let span = layout.tile(index).unwrap();
            assert_eq!(
                span.top_px, next_row,
                "tile {index} leaves a gap or overlap"
            );
            let rows = (span.bottom_px - span.top_px).ceil().max(1.0) as usize;
            assert!(rows <= budget_rows, "tile {index} wants {rows} rows");
            total_rows += rows;
            next_row = span.bottom_px;
        }
        assert_eq!(total_rows, page_rows);
        assert_eq!(layout.tile(last).unwrap().bottom, 1.0);
    }

    /// CR-D-40 boundary: 1747/1748 rendered px is where the old 4800-row floor
    /// first pushed a tile past the budget. The height must instead shrink
    /// smoothly with the budget on both sides of the boundary.
    #[test]
    fn tile_height_stays_budget_derived_across_the_1747_px_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tall.pdf");
        std::fs::write(&path, pdf_with_size(200.0, 3000.0)).unwrap();
        let mut doc = LoadedDoc::load("tall", &path, true).unwrap();

        // width -> rows the 16 MiB budget allows for a full tile.
        for (width, full_rows) in [(1746u32, 2402usize), (1747, 2400), (1748, 2399)] {
            assert_eq!(
                full_rows,
                MAX_TILE_BYTES / 4 / width as usize,
                "width {width} row table is stale"
            );
            let layout = PageLayout::new(width, 15.0);
            assert!(layout.tile_count() > 1, "width {width} must split the page");
            let span = layout.tile(0).unwrap();
            assert_eq!((span.top_px, span.top), (0.0, 0.0));

            let expected_rows = (span.bottom_px - span.top_px).ceil() as usize;
            assert_eq!(expected_rows, full_rows, "width {width}");

            // These widths exercise the old floor: 4800 rows would have
            // allocated more than the whole 16 MiB (or old 32 MiB) budget.
            let old_floor_bytes = width as usize * 4800 * 4;
            assert!(
                old_floor_bytes > MAX_TILE_BYTES,
                "width {width} no longer exceeds the budget at the old floor"
            );

            let (tile, _, _) = doc.render_tile(0, width, 0, PageTone::Natural).unwrap();
            assert_eq!((tile.top, tile.bottom), (span.top, span.bottom));
            let size = tile.image.size(0);
            assert_eq!(size.width.0, width as i32);
            assert_eq!(size.height.0 as usize, full_rows, "width {width}");
            let bytes = width as usize * full_rows * 4;
            assert!(
                bytes <= MAX_TILE_BYTES,
                "width {width} allocated {bytes} bytes, over the {MAX_TILE_BYTES}-byte budget"
            );
            assert_eq!(doc.bitmaps[&(0, width, 0, PageTone::Natural)].bytes, bytes);
        }
    }

    /// The new tile sizing still lines up at every seam: a page of 10px
    /// horizontal stripes rendered at 3200px wide as four tiles must show the
    /// expected stripe phase on every row, so a missing or duplicated row at a
    /// tile boundary would flip the stripe color.
    #[test]
    fn tiles_join_at_seams_without_missing_or_duplicated_rows() {
        // The page is 200x300 user units at 16x scale: 3200x4800 px. Each
        // stripe is 10 px = 0.625 user units, odd stripes are black ink and
        // even stripes are white paper. 1310 % 10 == 0, so every tile seam
        // (1310, 2620, 3930) lands exactly on a stripe transition.
        let scale = 16.0f32;
        let stripe_user = 10.0 / scale;
        let mut content = String::new();
        for stripe in 0..480 {
            if stripe % 2 == 1 {
                let y = 300.0 - (stripe + 1) as f32 * stripe_user;
                content.push_str(&format!("0 {y} 200 {stripe_user} re f\n"));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("striped.pdf");
        std::fs::write(&path, pdf_with_content(200.0, 300.0, &content)).unwrap();
        let mut doc = LoadedDoc::load("striped", &path, true).unwrap();

        let width = MAX_RENDER_WIDTH;
        let layout = PageLayout::new(width, 1.5);
        assert_eq!(
            layout.tile_count(),
            4,
            "the striped page must split into four tiles"
        );

        let mut first_page_row = 0usize;
        for index in 0..layout.tile_count() {
            let span = layout.tile(index).unwrap();
            let rows = (span.bottom_px - span.top_px).ceil() as usize;
            let (tile, _, _) = doc.render_tile(0, width, index, PageTone::Natural).unwrap();
            let size = tile.image.size(0);
            assert_eq!(size.width.0, width as i32);
            assert_eq!(size.height.0 as usize, rows);
            let pixels = tile.image.as_bytes(0).unwrap();
            let stride = width as usize * 4;
            assert_eq!(pixels.len(), stride * rows);
            for local_row in 0..rows {
                let page_row = first_page_row + local_row;
                let expected = if (page_row / 10) % 2 == 1 {
                    [0u8, 0, 0, 255]
                } else {
                    [255, 255, 255, 255]
                };
                for x in [0usize, 1, width as usize / 2, width as usize - 1] {
                    let pixel = &pixels[local_row * stride + x * 4..][..4];
                    assert_eq!(
                        pixel, expected,
                        "page row {page_row} x {x} (tile {index}, local row {local_row})"
                    );
                }
            }
            first_page_row += rows;
        }
        assert_eq!(
            first_page_row, 4800,
            "tiles must cover the whole page height"
        );
    }
}
