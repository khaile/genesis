//! Visual language for Genesis: warm paper, ink, and a single rust accent.

use gpui::{FontWeight, Hsla, Rgba, hsla, rgb};

pub const MONO: &str = "IBM Plex Mono";
pub const SERIF: &str = "Instrument Serif";

pub const WEIGHT_REGULAR: FontWeight = FontWeight::NORMAL;
pub const WEIGHT_MEDIUM: FontWeight = FontWeight::MEDIUM;
pub const WEIGHT_SEMIBOLD: FontWeight = FontWeight::SEMIBOLD;

/// Main window background.
pub fn paper() -> Rgba {
    rgb(0xf5f2ea)
}

/// Slightly lighter surface for cards and inputs.
pub fn surface() -> Rgba {
    rgb(0xfbf9f3)
}

/// Recessed reading canvas behind a page.
pub fn canvas() -> Rgba {
    rgb(0xe7e1d5)
}

/// Primary text.
pub fn ink() -> Rgba {
    rgb(0x201e19)
}

/// Secondary text.
pub fn muted() -> Hsla {
    hsla(42.0 / 360.0, 0.08, 0.28, 0.62)
}

/// Tertiary text, hints and metadata.
pub fn faint() -> Hsla {
    hsla(42.0 / 360.0, 0.08, 0.28, 0.38)
}

/// The single accent used for primary actions and focus.
pub fn accent() -> Rgba {
    rgb(0xb44a2b)
}

/// Accent at low alpha, for selections and tints.
pub fn accent_soft(alpha: f32) -> Hsla {
    hsla(14.0 / 360.0, 0.62, 0.44, alpha)
}

/// Hairline borders.
pub fn border() -> Hsla {
    hsla(42.0 / 360.0, 0.1, 0.2, 0.14)
}

/// Stronger border for focused inputs.
pub fn border_strong() -> Hsla {
    hsla(14.0 / 360.0, 0.62, 0.44, 0.65)
}

pub fn success() -> Rgba {
    rgb(0x3f6b52)
}

pub fn danger() -> Rgba {
    rgb(0xa3342a)
}

/// Subtle elevation for white cards.
pub fn card_shadow() -> Hsla {
    hsla(42.0 / 360.0, 0.12, 0.12, 0.12)
}
