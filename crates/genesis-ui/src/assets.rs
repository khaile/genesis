//! Application assets.

use rune::Pixels;

/// The application icon, shown in the About dialog.
pub(crate) const APP_ICON_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/logo/genesis-icon-256.png"
));

/// Decode the bundled icon into a GPU-ready bitmap.
pub(crate) fn app_icon() -> Option<Pixels> {
    let image = image::load_from_memory(APP_ICON_BYTES).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    Some(Pixels::from_rgba(width, height, image.into_raw()))
}
