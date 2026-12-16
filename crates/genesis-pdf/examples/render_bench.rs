//! Measure PDF rasterization time with and without a shared render cache.
//!
//! ```sh
//! cargo run -p genesis-pdf --release --example render_bench -- path/to/file.pdf
//! ```

use std::time::Instant;

use hayro::{
    PixmapSettings, RenderCache, RenderSettings, hayro_interpret::InterpreterSettings,
    hayro_syntax::Pdf, vello_cpu::color::palette::css::WHITE,
};

fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .expect("usage: cargo run --example render_bench -- <file.pdf>");
    let pdf = Pdf::new(std::fs::read(path)?)?;
    let settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let pages = pdf.pages();
    let count = pages.len().min(13);

    println!("fresh cache per page:");
    for page in pages.iter().take(count) {
        let (width, _) = page.render_dimensions();
        let scale = 1400.0 / width;
        let pixmap_settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        let started = Instant::now();
        let cache = RenderCache::new();
        let pixmap = hayro::render(page, &cache, &settings, &render_settings, &pixmap_settings);
        println!(
            "  page {}: {}ms ({}x{})",
            pixmap.width(),
            started.elapsed().as_millis(),
            pixmap.width(),
            pixmap.height()
        );
    }

    println!("shared cache:");
    let cache = RenderCache::new();
    for page in pages.iter().take(count) {
        let (width, _) = page.render_dimensions();
        let scale = 1400.0 / width;
        let pixmap_settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        let started = Instant::now();
        let pixmap = hayro::render(page, &cache, &settings, &render_settings, &pixmap_settings);
        println!(
            "  page {}: {}ms ({}x{})",
            pixmap.width(),
            started.elapsed().as_millis(),
            pixmap.width(),
            pixmap.height()
        );
    }
    Ok(())
}
