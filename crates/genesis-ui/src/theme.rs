//! Visual language for Genesis: warm paper, ink, and a single rust accent.
//!
//! The palette comes in a light and a dark variant. Which one is active is a
//! process global set by [`set_mode`], so a view can ask for a color without
//! holding a context.

use std::sync::atomic::{AtomicU8, Ordering};

use genesis_core::db::HighlightColor;
use rune::tok::Family;
use rune::{Color, TextStyle};

/// Interface sans serif: every label, control, and body text in the app chrome.
pub const SANS: &str = "Inter";
/// Reading serif: document titles, display headings, and the reading view.
pub const SERIF: &str = "Literata";

/// The interface size every design length below was drawn against.
pub const BASE_REM: f32 = 16.0;

/// Regular text weight.
pub const WEIGHT_REGULAR: f32 = 400.0;
/// Medium text weight.
pub const WEIGHT_MEDIUM: f32 = 500.0;
/// Semibold text weight.
pub const WEIGHT_SEMIBOLD: f32 = 600.0;

/// The interface scale for a chosen font size: 1.0 at the 16px default.
#[must_use]
pub fn scale(font_size: f32) -> f32 {
    font_size / BASE_REM
}

/// A design size in pixels, scaled by the interface font size.
#[must_use]
pub fn rem(scale: f32, design_px: f32) -> f32 {
    design_px * scale
}

/// The body (interface) text style, in the user's chosen family.
#[must_use]
pub fn body(scale: f32, design_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(rem(scale, design_px), weight).family(Family::Named(SANS))
}

/// The body text style in a user-picked family.
#[must_use]
pub fn body_in(family: &str, scale: f32, design_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(rem(scale, design_px), weight).family(Family::intern(family))
}

/// The display serif used for headings and document titles.
#[must_use]
pub fn serif(scale: f32, design_px: f32, weight: f32) -> TextStyle {
    TextStyle::new(rem(scale, design_px), weight).family(Family::Named(SERIF))
}

/// Whether the interface is drawn in its light or dark palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Warm paper with dark ink.
    #[default]
    Light,
    /// Warm charcoal with light ink.
    Dark,
}

/// The active [`Mode`], shared by every view in the process.
static ACTIVE_MODE: AtomicU8 = AtomicU8::new(0);

/// The palette currently in use.
pub fn mode() -> Mode {
    if ACTIVE_MODE.load(Ordering::Relaxed) == 1 {
        Mode::Dark
    } else {
        Mode::Light
    }
}

/// Switch the whole interface to `mode`.
pub fn set_mode(mode: Mode) {
    ACTIVE_MODE.store(
        match mode {
            Mode::Light => 0,
            Mode::Dark => 1,
        },
        Ordering::Relaxed,
    );
}

/// Every color the interface draws with, in one active variant.
#[derive(Clone, Copy)]
struct Palette {
    paper: Color,
    surface: Color,
    canvas: Color,
    ink: Color,
    muted: Color,
    faint: Color,
    accent: Color,
    accent_hover: Color,
    accent_active: Color,
    border: Color,
    border_strong: Color,
    success: Color,
    danger: Color,
    danger_hover: Color,
    danger_active: Color,
    warning: Color,
    info: Color,
    card_shadow: Color,
    overlay: Color,
}

fn rgb(hex: u32) -> Color {
    Color::srgb(hex)
}

impl Palette {
    /// Neutral paper, dark ink, rust accent.
    fn light() -> Self {
        Self {
            paper: rgb(0xfafafa),
            surface: rgb(0xffffff),
            canvas: rgb(0xf2f2f2),
            ink: rgb(0x1a1a1a),
            muted: rgb(0x525252).alpha(0.62),
            faint: rgb(0x525252).alpha(0.38),
            accent: rgb(0xb44a2b),
            accent_hover: rgb(0x9e3f24),
            accent_active: rgb(0x8a361e),
            border: Color::BLACK.alpha(0.12),
            border_strong: rgb(0xb44a2b).alpha(0.65),
            success: rgb(0x3f6b52),
            danger: rgb(0xa3342a),
            danger_hover: rgb(0x8f2c24),
            danger_active: rgb(0x7a251e),
            warning: rgb(0xb07a2a),
            info: rgb(0x4a6b7a),
            card_shadow: Color::BLACK.alpha(0.12),
            overlay: Color::BLACK.alpha(0.35),
        }
    }

    /// Warm charcoal, light ink, a slightly brighter rust accent.
    fn dark() -> Self {
        let ink = rgb(0xebe5d8);
        Self {
            paper: rgb(0x1c1a17),
            surface: rgb(0x24211d),
            canvas: rgb(0x131210),
            ink,
            muted: rgb(0xccc9c1).alpha(0.62),
            faint: rgb(0xccc9c1).alpha(0.38),
            accent: rgb(0xcf6b48),
            accent_hover: rgb(0xdc7d5a),
            accent_active: rgb(0xe68f6e),
            border: rgb(0xd1cec7).alpha(0.16),
            border_strong: rgb(0xcf6b48).alpha(0.7),
            success: rgb(0x77b491),
            danger: rgb(0xdf7565),
            danger_hover: rgb(0xe98a7b),
            danger_active: rgb(0xf09f92),
            warning: rgb(0xd6a04e),
            info: rgb(0x82a9b9),
            card_shadow: Color::BLACK.alpha(0.45),
            overlay: Color::BLACK.alpha(0.6),
        }
    }
}

/// The palette for the active mode.
fn palette() -> Palette {
    match mode() {
        Mode::Light => Palette::light(),
        Mode::Dark => Palette::dark(),
    }
}

/// Main window background.
#[must_use]
pub fn paper() -> Color {
    palette().paper
}

/// Slightly lifted surface for cards and inputs.
#[must_use]
pub fn surface() -> Color {
    palette().surface
}

/// Recessed reading canvas behind a page.
#[must_use]
pub fn canvas() -> Color {
    palette().canvas
}

/// Primary text.
#[must_use]
pub fn ink() -> Color {
    palette().ink
}

/// Secondary text.
#[must_use]
pub fn muted() -> Color {
    palette().muted
}

/// Tertiary text, hints and metadata.
#[must_use]
pub fn faint() -> Color {
    palette().faint
}

/// The single accent used for primary actions and focus.
#[must_use]
pub fn accent() -> Color {
    palette().accent
}

/// The accent darkened for hover.
#[must_use]
pub fn accent_hover() -> Color {
    palette().accent_hover
}

/// The accent darkened for a pressed control.
#[must_use]
pub fn accent_active() -> Color {
    palette().accent_active
}

/// Accent at low alpha, for selections and tints.
#[must_use]
pub fn accent_soft(alpha: f32) -> Color {
    palette().accent.alpha(alpha)
}

/// A category's chip color from its stored hue (degrees).
///
/// Saturation and lightness follow the active mode so the chip text stays
/// readable on paper and on charcoal; the hue itself is carried by the
/// category, so a rename keeps its color.
#[must_use]
pub fn category_color(hue: u32) -> Color {
    let lightness = match mode() {
        Mode::Light => 0.38,
        Mode::Dark => 0.66,
    };
    let (r, g, b) = hsl_to_rgb((hue % 360) as f32 / 360.0, 0.55, lightness);
    Color::srgb_u8(r, g, b)
}

/// Convert an HSL color (hue in turns, saturation and lightness in 0..=1) to
/// 8-bit sRGB.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let channel = |n: f32| {
        let k = (n + h * 12.0) % 12.0;
        let a = s * l.min(1.0 - l);
        let value = l - a * (k - 3.0).min(9.0 - k).min(1.0).max(-1.0);
        (value.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    (channel(0.0), channel(8.0), channel(4.0))
}

/// The full-strength color of a highlight.
fn highlight_rgb(color: HighlightColor) -> Color {
    match color {
        HighlightColor::Red => Color::srgb(0xee2c22),
        HighlightColor::Orange => Color::srgb(0xef8600),
        HighlightColor::Yellow => Color::srgb(0xefbd00),
        HighlightColor::Green => Color::srgb(0x19bc32),
        HighlightColor::Blue => Color::srgb(0x006bee),
        HighlightColor::Purple => Color::srgb(0x9643c0),
        HighlightColor::Gray => Color::srgb(0x7b7b80),
    }
}

/// A highlight painted over a page: the palette color, translucent enough to
/// keep the text readable. Dark pages take a little more of it.
#[must_use]
pub fn highlight(color: HighlightColor) -> Color {
    let alpha = match mode() {
        Mode::Light => 0.32,
        Mode::Dark => 0.42,
    };
    highlight_rgb(color).alpha(alpha)
}

/// A highlight swatch at full strength, for the selection popup.
#[must_use]
pub fn highlight_swatch(color: HighlightColor) -> Color {
    highlight_rgb(color)
}

/// Hairline borders.
#[must_use]
pub fn border() -> Color {
    palette().border
}

/// Stronger border for focused inputs.
#[must_use]
pub fn border_strong() -> Color {
    palette().border_strong
}

/// Confirmation green.
#[must_use]
pub fn success() -> Color {
    palette().success
}

/// Destructive-action red.
#[must_use]
pub fn danger() -> Color {
    palette().danger
}

/// The destructive color for hover.
#[must_use]
pub fn danger_hover() -> Color {
    palette().danger_hover
}

/// The destructive color for a pressed control.
#[must_use]
pub fn danger_active() -> Color {
    palette().danger_active
}

/// Attention yellow.
#[must_use]
pub fn warning() -> Color {
    palette().warning
}

/// Informational blue.
#[must_use]
pub fn info() -> Color {
    palette().info
}

/// Subtle elevation for cards.
#[must_use]
pub fn card_shadow() -> Color {
    palette().card_shadow
}

/// The dimmed backdrop behind a modal.
#[must_use]
pub fn overlay() -> Color {
    palette().overlay
}

#[cfg(test)]
mod tests {
    use super::category_color;

    #[test]
    fn category_colors_follow_the_hue() {
        assert_eq!(category_color(20), category_color(20));
        assert_ne!(category_color(20), category_color(200));
        // Hues wrap around a full turn.
        assert_eq!(category_color(20), category_color(380));
    }
}
