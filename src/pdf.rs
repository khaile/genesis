use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Instant,
};

use gpui_kit::RenderImage;
use hayro::{
    PixmapSettings, RenderCache, RenderSettings, hayro_interpret::InterpreterSettings,
    hayro_syntax::Pdf, vello_cpu::color::palette::css::WHITE,
};
use tokio::sync::mpsc as async_mpsc;

use crate::{
    text_layer::{TextGlyph, extract_text},
    toc::{TocEntry, extract_toc},
};

pub(crate) const MAX_RENDER_WIDTH: u32 = 3200;
const MAX_RENDER_HEIGHT: u32 = 4800;
/// Byte budget for cached page bitmaps. A full-width page is tens of
/// megabytes, so the cache is budgeted by bytes rather than entries.
const BITMAP_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// A finished (or failed) piece of PDF work.
#[derive(Clone)]
pub enum RenderOutcome {
    Loaded {
        doc_id: String,
        generation: u64,
        page_count: u32,
        toc: Vec<TocEntry>,
    },
    Rendered {
        doc_id: String,
        generation: u64,
        page: u32,
        width: u32,
        image: Arc<RenderImage>,
        text: Arc<Vec<TextGlyph>>,
        elapsed_ms: u64,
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

    pub fn render(&self, doc_id: &str, generation: u64, page: u32, width: u32) {
        let _ = self.tx.send(Command::Render {
            doc_id: doc_id.to_string(),
            generation,
            page,
            width,
        });
    }

    /// Warm the cache for a page the reader is likely to show next. Results
    /// are still delivered through the same event stream and are ignored by
    /// the UI unless they match the current page.
    pub fn prefetch(&self, doc_id: &str, generation: u64, page: u32, width: u32) {
        self.render(doc_id, generation, page, width);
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
    let mut render_ahead = RenderAhead::default();
    while let Ok(command) = commands.recv() {
        match command {
            Command::Open {
                doc_id,
                path,
                generation,
            } => {
                render_ahead = RenderAhead::default();
                if current.as_ref().is_some_and(|doc| doc.doc_id == doc_id) {
                    let doc = current.as_ref().unwrap();
                    let _ = events.send(RenderOutcome::Loaded {
                        doc_id,
                        generation,
                        page_count: doc.page_count(),
                        toc: doc.toc.clone(),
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
            Command::Render {
                doc_id,
                generation,
                page,
                width,
            } => {
                // Prefetches queued behind a page the reader is waiting for
                // are stale by the time they run: the UI only keeps one page
                // on screen, so skip them instead of rasterizing for nothing.
                if render_ahead.is_skippable(page) {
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
                render_ahead.requested(page);
                let outcome = doc.render(page, width);
                render_ahead.finished();
                match outcome {
                    Ok((image, text)) => {
                        let _ = events.send(RenderOutcome::Rendered {
                            doc_id,
                            generation,
                            page,
                            width,
                            image,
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
        }
    }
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

/// Decides whether a queued render is worth doing.
///
/// Requests arrive in order and the UI shows at most one page, so once a
/// render is pending for a page, a queued prefetch of a different page would
/// only be shown if the reader navigated there before the main render ran.
#[derive(Default)]
struct RenderAhead {
    pending: Option<u32>,
}

impl RenderAhead {
    fn requested(&mut self, page: u32) {
        self.pending = Some(page);
    }

    fn finished(&mut self) {
        self.pending = None;
    }

    fn is_skippable(&self, page: u32) -> bool {
        self.pending.is_some_and(|pending| pending != page)
    }
}

struct LoadedDoc {
    doc_id: String,
    pdf: Pdf,
    toc: Vec<TocEntry>,
    interpreter_settings: InterpreterSettings,
    render_settings: RenderSettings,
    cache_order: VecDeque<(u32, u32)>,
    bitmaps: HashMap<(u32, u32), CachedPage>,
    bitmap_bytes: usize,
    bitmap_budget: usize,
}

struct CachedPage {
    image: Arc<RenderImage>,
    text: Arc<Vec<TextGlyph>>,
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
        })
    }

    fn page_count(&self) -> u32 {
        self.pdf.pages().len() as u32
    }

    fn render(
        &mut self,
        page_index: u32,
        width: u32,
    ) -> Result<(Arc<RenderImage>, Arc<Vec<TextGlyph>>), String> {
        let key = (page_index, width);
        if let Some(cached) = self.bitmaps.get(&key) {
            let image = cached.image.clone();
            let text = cached.text.clone();
            self.touch_bitmap(key);
            return Ok((image, text));
        }

        // Text is width-independent: reuse it from another cached width of
        // the same page when possible.
        let cached_text = self
            .bitmaps
            .iter()
            .find(|((page, _), _)| *page == page_index)
            .map(|(_, cached)| cached.text.clone());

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
        let mut scale = width as f32 / page_width;
        if page_height * scale > MAX_RENDER_HEIGHT as f32 {
            scale = MAX_RENDER_HEIGHT as f32 / page_height;
        }
        let pixmap_settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };

        let extracted_text = if cached_text.is_some() {
            None
        } else {
            Some(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_text(page)))
                    .unwrap_or_default(),
            )
        };

        let pixmap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // `RenderCache` borrows with the page's lifetime, so it cannot be
            // stored alongside the `Pdf`. A fresh cache per render is cheap
            // relative to rasterization itself.
            let cache = RenderCache::new();
            hayro::render(
                page,
                &cache,
                interpreter_settings,
                render_settings,
                &pixmap_settings,
            )
        }))
        .map_err(|_| "the PDF renderer panicked on this page".to_string())?;

        let pixmap_width = u32::from(pixmap.width());
        let pixmap_height = u32::from(pixmap.height());
        let image = render_image_from_rgba(pixmap_width, pixmap_height, pixmap.data_as_u8_slice())
            .ok_or_else(|| "renderer produced an invalid pixel buffer".to_string())?;
        let text = match extracted_text {
            Some(glyphs) => Arc::new(glyphs),
            None => cached_text.unwrap_or_default(),
        };

        let bytes = pixmap_width as usize * pixmap_height as usize * 4;
        self.remember_bitmap(
            key,
            CachedPage {
                image: image.clone(),
                text: text.clone(),
                bytes,
            },
        );
        Ok((image, text))
    }

    /// Insert a rendered page, evicting least recently used pages while the
    /// cache is over budget.
    fn remember_bitmap(&mut self, key: (u32, u32), page: CachedPage) {
        self.bitmap_bytes += page.bytes;
        if let Some(previous) = self.bitmaps.insert(key, page) {
            self.bitmap_bytes -= previous.bytes;
        }
        self.touch_bitmap(key);
        while self.bitmap_bytes > self.bitmap_budget && self.bitmaps.len() > 1 {
            let Some(oldest) = self.cache_order.pop_front() else {
                break;
            };
            if let Some(page) = self.bitmaps.remove(&oldest) {
                self.bitmap_bytes -= page.bytes;
            }
        }
    }

    fn touch_bitmap(&mut self, key: (u32, u32)) {
        if let Some(index) = self.cache_order.iter().position(|cached| *cached == key) {
            self.cache_order.remove(index);
        }
        self.cache_order.push_back(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a one-page PDF with a valid cross-reference table.
    fn tiny_pdf() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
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
        let (image, text) = doc.render(0, 100).unwrap();
        assert!(text.is_empty(), "the synthetic page has no text");
        let size = image.size(0);
        assert_eq!(size.width.0, 100);
        assert_eq!(size.height.0, 150);
    }

    #[test]
    fn caches_rendered_pages() {
        let (mut doc, _dir) = loaded_doc();
        let (first, _) = doc.render(0, 100).unwrap();
        let (second, _) = doc.render(0, 100).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn reports_out_of_range_pages() {
        let (mut doc, _dir) = loaded_doc();
        assert!(doc.render(5, 100).is_err());
    }

    #[test]
    fn evicts_pages_past_the_byte_budget() {
        let (mut doc, _dir) = loaded_doc();
        doc.bitmap_budget = 1;
        doc.render(0, 100).unwrap();
        assert_eq!(doc.bitmaps.len(), 1);
        doc.render(0, 101).unwrap();
        assert_eq!(doc.bitmaps.len(), 1);
        assert!(doc.bitmaps.contains_key(&(0, 101)));
        let size = doc.bitmaps[&(0, 101)].image.size(0);
        assert_eq!(
            doc.bitmap_bytes,
            u32::from(size.width) as usize * u32::from(size.height) as usize * 4
        );
    }

    #[test]
    fn skips_prefetches_queued_behind_another_page() {
        let mut ahead = RenderAhead::default();
        assert!(!ahead.is_skippable(3));
        ahead.requested(3);
        assert!(!ahead.is_skippable(3));
        assert!(ahead.is_skippable(4));
        ahead.finished();
        assert!(!ahead.is_skippable(4));
    }
}
