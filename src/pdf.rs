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
const BITMAP_CACHE_ENTRIES: usize = 10;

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
    while let Ok(command) = commands.recv() {
        match command {
            Command::Open {
                doc_id,
                path,
                generation,
            } => {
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
                match doc.render(page, width) {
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
    let mut bgra = Vec::with_capacity(rgba.len());
    for pixel in rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

struct LoadedDoc {
    doc_id: String,
    pdf: Pdf,
    toc: Vec<TocEntry>,
    interpreter_settings: InterpreterSettings,
    render_settings: RenderSettings,
    cache_order: VecDeque<(u32, u32)>,
    bitmaps: HashMap<(u32, u32), Arc<RenderImage>>,
    text_layers: HashMap<u32, Arc<Vec<TextGlyph>>>,
}

impl LoadedDoc {
    fn load(doc_id: &str, path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path)
            .map_err(|err| format!("could not read {}: {err}", path.display()))?;
        let pdf = Pdf::new(bytes).map_err(|err| format!("could not parse PDF: {err}"))?;
        let toc = extract_toc(&pdf);
        Ok(Self {
            doc_id: doc_id.to_string(),
            pdf,
            toc,
            interpreter_settings: InterpreterSettings::default(),
            render_settings: RenderSettings::default(),
            cache_order: VecDeque::new(),
            bitmaps: HashMap::new(),
            text_layers: HashMap::new(),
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
            let text = self
                .text_layers
                .get(&page_index)
                .cloned()
                .unwrap_or_else(|| Arc::new(Vec::new()));
            return Ok((cached.clone(), text));
        }

        let Self {
            pdf,
            interpreter_settings,
            render_settings,
            text_layers,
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

        let extracted_text = if text_layers.contains_key(&page_index) {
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

        let image = render_image_from_rgba(
            pixmap.width() as u32,
            pixmap.height() as u32,
            pixmap.data_as_u8_slice(),
        )
        .ok_or_else(|| "renderer produced an invalid pixel buffer".to_string())?;
        let text = match extracted_text {
            Some(glyphs) => {
                let text = Arc::new(glyphs);
                text_layers.insert(page_index, text.clone());
                text
            }
            None => text_layers
                .get(&page_index)
                .cloned()
                .unwrap_or_else(|| Arc::new(Vec::new())),
        };

        self.bitmaps.insert(key, image.clone());
        self.cache_order.push_back(key);
        while self.cache_order.len() > BITMAP_CACHE_ENTRIES {
            if let Some(oldest) = self.cache_order.pop_front() {
                self.bitmaps.remove(&oldest);
            }
        }
        Ok((image, text))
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
}
