//! First-page cover thumbnails for the library.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use anyhow::{Context, Result, anyhow};
use gpui_kit::RenderImage;
use hayro::{RenderCache, RenderSettings, hayro_interpret::InterpreterSettings, hayro_syntax::Pdf};
use tokio::sync::mpsc as async_mpsc;

use crate::pdf::{render_image_from_rgba_image, render_page_slice};

/// Rendered width of a cover. Displayed at ~46×56 logical pixels, so this
/// leaves room for 2× displays.
const THUMBNAIL_WIDTH: u32 = 160;

/// A rendered first-page cover for one document.
#[derive(Clone)]
pub struct Thumbnail {
    /// Document this cover belongs to.
    pub document_id: String,
    /// The rendered first-page image.
    pub image: Arc<RenderImage>,
}

enum Request {
    Load {
        document_id: String,
        path: PathBuf,
        cache_path: PathBuf,
    },
}

/// Handle for asking the thumbnail worker for covers.
#[derive(Clone)]
pub struct ThumbnailService {
    tx: mpsc::Sender<Request>,
}

/// Results produced by the thumbnail worker.
pub struct ThumbnailEvents {
    rx: async_mpsc::UnboundedReceiver<Thumbnail>,
}

impl ThumbnailService {
    /// Start the thumbnail thread. Covers are rendered from a private copy of
    /// each PDF; use [`ThumbnailService::start_for_library`] to memory-map the
    /// library's own immutable files instead.
    #[must_use]
    pub fn start() -> (Self, ThumbnailEvents) {
        Self::start_with_library(None)
    }

    /// Start the thumbnail thread for a library whose PDFs live directly in
    /// `library_dir`: content-addressed library copies are memory-mapped, and
    /// any other file — a mounted bucket object that the mount client can
    /// truncate or rewrite underneath the worker — is read into memory.
    #[must_use]
    pub fn start_for_library(library_dir: PathBuf) -> (Self, ThumbnailEvents) {
        Self::start_with_library(Some(library_dir))
    }

    fn start_with_library(library_dir: Option<PathBuf>) -> (Self, ThumbnailEvents) {
        let (request_tx, request_rx) = mpsc::channel();
        let (event_tx, event_rx) = async_mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("genesis-thumbnails".to_string())
            .spawn(move || worker(request_rx, event_tx, library_dir))
            .expect("failed to spawn the thumbnail thread");
        (Self { tx: request_tx }, ThumbnailEvents { rx: event_rx })
    }

    /// Ask for a document's cover, rendering and caching it if needed.
    pub fn request(&self, document_id: &str, path: PathBuf, cache_path: PathBuf) {
        let _ = self.tx.send(Request::Load {
            document_id: document_id.to_string(),
            path,
            cache_path,
        });
    }
}

impl ThumbnailEvents {
    /// Wait for the next finished cover, or `None` when the stream ends.
    pub async fn next(&mut self) -> Option<Thumbnail> {
        self.rx.recv().await
    }
}

fn worker(
    requests: mpsc::Receiver<Request>,
    events: async_mpsc::UnboundedSender<Thumbnail>,
    library_dir: Option<PathBuf>,
) {
    while let Ok(Request::Load {
        document_id,
        path,
        cache_path,
    }) = requests.recv()
    {
        let immutable = library_dir
            .as_deref()
            .is_some_and(|dir| crate::pdf::is_library_file(dir, &document_id, &path));
        tracing::debug!(%document_id, path = %path.display(), "rendering cover thumbnail");
        // The PDF renderer can panic on malformed input. The page worker
        // catches those panics per tile; a panic here must not unwind the
        // only thumbnail worker and silently end every later cover request.
        let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            load_thumbnail(&path, &cache_path, immutable)
        }));
        match rendered {
            Ok(Ok(image)) => {
                tracing::debug!(%document_id, "cover thumbnail ready");
                let _ = events.send(Thumbnail { document_id, image });
            }
            Ok(Err(error)) => {
                tracing::warn!(%document_id, %error, "could not render a cover thumbnail");
            }
            Err(_) => {
                tracing::warn!(
                    %document_id,
                    path = %path.display(),
                    "the PDF renderer panicked while rendering a cover thumbnail"
                );
            }
        }
    }
}

fn load_thumbnail(path: &Path, cache_path: &Path, immutable: bool) -> Result<Arc<RenderImage>> {
    if cache_path.exists()
        && let Ok(cached) = load_cached(cache_path)
    {
        let size = cached.size(0);
        let aspect = u32::from(size.height) as f32 / u32::from(size.width).max(1) as f32;
        // Covers cached by older builds for a very tall first page are a
        // sliver; regenerate those.
        if aspect <= 8.0 {
            return Ok(cached);
        }
    }

    let bytes = crate::pdf::read_pdf(path, immutable)
        .with_context(|| format!("reading {}", path.display()))?;
    let pdf = Pdf::new(Arc::new(bytes)).map_err(|error| anyhow!("parsing PDF: {error}"))?;
    let pages = pdf.pages();
    let page = pages
        .first()
        .ok_or_else(|| anyhow!("the PDF has no pages"))?;
    let (page_width, page_height) = page.render_dimensions();
    if page_width <= 0.0 || page_height <= 0.0 {
        return Err(anyhow!("the first page has an empty size"));
    }
    let scale = THUMBNAIL_WIDTH as f32 / page_width;
    let full_height = page_height * scale;
    // A whole book exported as one very tall page would shrink to a sliver
    // in the cover box; show its top instead.
    let visible_height = if full_height / THUMBNAIL_WIDTH as f32 > 2.0 {
        (THUMBNAIL_WIDTH as f32 * 4.0 / 3.0).min(full_height)
    } else {
        full_height
    };
    let settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let cache = RenderCache::new();
    let pixmap = render_page_slice(
        page,
        &cache,
        &settings,
        &render_settings,
        scale,
        (
            THUMBNAIL_WIDTH as u16,
            visible_height.ceil().max(1.0) as u16,
        ),
        0.0,
    );
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    // Cache the RGBA pixels as PNG. The page is opaque (white background), so
    // premultiplied alpha is not a problem here.
    let rgba = pixmap.take_rgba8(vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied);
    let Some(buffer) = image::RgbaImage::from_raw(width, height, rgba) else {
        return Err(anyhow!("invalid thumbnail pixels"));
    };
    if let Err(error) = buffer.save_with_format(cache_path, image::ImageFormat::Png) {
        tracing::warn!(%error, "could not cache the cover thumbnail");
    }
    let image =
        render_image_from_rgba_image(buffer).ok_or_else(|| anyhow!("invalid thumbnail pixels"))?;
    Ok(image)
}

fn load_cached(path: &Path) -> Result<Arc<RenderImage>> {
    let bytes = std::fs::read(path)?;
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?;
    let rgba = decoded.to_rgba8();
    render_image_from_rgba_image(rgba).ok_or_else(|| anyhow!("invalid cached thumbnail"))
}
