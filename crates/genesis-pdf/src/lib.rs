#![warn(missing_docs)]

//! Genesis PDF work: page layout, rendering, text, and covers.
//!
//! The reader and the worker share [`page_layout`], and find and copy share
//! [`text_flow`], so geometry and text breaks are computed once.

use std::sync::Arc;

mod image_regions;
pub mod links;
pub mod page_layout;
pub mod pdf;
pub mod text_flow;
pub mod text_layer;
pub mod thumbnails;
pub mod toc;

/// A rendered RGBA bitmap, ready for any UI layer to upload.
///
/// The PDF worker produces these off the UI thread; the app turns them into
/// textures of whatever framework it runs on.
#[derive(Clone, Debug)]
pub struct RgbaImage {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Straight (non-premultiplied) RGBA, 4 bytes per pixel, row-major.
    pub rgba: Arc<[u8]>,
}

impl RgbaImage {
    /// Wrap a pixel buffer, rejecting sizes that do not match its length.
    #[must_use]
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
            return None;
        }
        Some(Self {
            width,
            height,
            rgba: rgba.into(),
        })
    }

    /// Height / width of the image.
    #[must_use]
    pub fn aspect(&self) -> f32 {
        self.height as f32 / self.width.max(1) as f32
    }
}
