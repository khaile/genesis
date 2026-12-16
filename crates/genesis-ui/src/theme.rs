//! Visual language for Genesis: warm paper, ink, and a single rust accent.

use rune::tok::Family;
use rune::{Color, TextStyle};

/// Interface sans serif: every label, control, and body text in the app chrome.
pub const SANS: &str = "Inter";
/// Reading serif: document titles, display headings, and the reading view.
pub const SERIF: &str = "Literata";

/// The interface size every design length below was drawn against.
pub const BASE_REM: f32 = 16.0;

pub const WEIGHT_REGULAR: f32 = 400.0;
pub const WEIGHT_MEDIUM: f32 = 500.0;
pub const WEIGHT_SEMIBOLD: f32 = 600.0;

/// The interface scale for a chosen font size: 1.0 at the 16px default.
pub fn scale(font_size: f32) -> f32 {
    font_size / BASE_REM
}

/// A design size in pixels, scaled by the interface font size.
pub fn rem(scale: f32, design_px: f32) -> f32 {
    design_px * scale
}

/// The body (interface) text style, in the user's chosen family.
pub fn body(scale: f32, design_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(rem(scale, design_px), weight).family(Family::Named(SANS))
}

/// The body text style in a user-picked family.
pub fn body_in(family: &str, scale: f32, design_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(rem(scale, design_px), weight).family(Family::intern(family))
}

/// The display serif used for headings and document titles.
pub fn serif(scale: f32, design_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(rem(scale, design_px), weight).family(Family::Named(SERIF))
}

fn ink_color(alpha: f32) -> Color {
    Color::srgb(0x47443c).alpha(alpha)
}

/// Main window background.
pub fn paper() -> Color {
    Color::srgb(0xf5f2ea)
}

/// Slightly lighter surface for cards and inputs.
pub fn surface() -> Color {
    Color::srgb(0xfbf9f3)
}

/// Recessed reading canvas behind a page.
pub fn canvas() -> Color {
    Color::srgb(0xe7e1d5)
}

/// Primary text.
pub fn ink() -> Color {
    Color::srgb(0x201e19)
}

/// Secondary text.
pub fn muted() -> Color {
    ink_color(0.62)
}

/// Tertiary text, hints and metadata.
pub fn faint() -> Color {
    ink_color(0.38)
}

/// The single accent used for primary actions and focus.
pub fn accent() -> Color {
    Color::srgb(0xb44a2b)
}

/// Accent at low alpha, for selections and tints.
pub fn accent_soft(alpha: f32) -> Color {
    Color::srgb(0xb44a2b).alpha(alpha)
}

/// Hairline borders.
pub fn border() -> Color {
    Color::srgb(0x38362f).alpha(0.14)
}

/// Stronger border for focused inputs.
pub fn border_strong() -> Color {
    accent_soft(0.65)
}

pub fn success() -> Color {
    Color::srgb(0x3f6b52)
}

pub fn danger() -> Color {
    Color::srgb(0xa3342a)
}

/// Subtle elevation for white cards.
pub fn card_shadow() -> Color {
    Color::srgb(0x2a251c).alpha(0.12)
}
