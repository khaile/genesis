//! Visual language for Genesis: cool paper, navy ink, and a single azure accent.
//!
//! The palette comes in a light and a dark variant. Which one is active is a
//! process global set by [`set_mode`], so a view can ask for a color without
//! holding a context.

use std::sync::atomic::{AtomicU8, Ordering};

use genesis_core::db::HighlightColor;
use gpui_kit::{
    App, FontWeight, Hsla, Rems, Rgba, SharedString,
    component::{Theme, ThemeMode},
    hsla, px, rems, rgb,
};

/// Interface sans serif: every label, control, and body text in the app chrome.
pub const SANS: &str = "Inter";
/// Reading serif: document titles, display headings, and the reading view.
pub const SERIF: &str = "Literata";

/// The rem size every design length below was drawn against.
pub const BASE_REM: f32 = 16.0;

/// A design size in pixels, expressed in rems so it follows the interface
/// font size chosen in Settings.
#[must_use]
pub fn rem(design_px: f32) -> Rems {
    rems(design_px / BASE_REM)
}

/// Regular text weight.
pub const WEIGHT_REGULAR: FontWeight = FontWeight::NORMAL;
/// Medium text weight.
pub const WEIGHT_MEDIUM: FontWeight = FontWeight::MEDIUM;
/// Semibold text weight.
pub const WEIGHT_SEMIBOLD: FontWeight = FontWeight::SEMIBOLD;

/// Whether the interface is drawn in its light or dark palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Cool paper with deep navy ink.
    #[default]
    Light,
    /// Deep navy with pale blue ink.
    Dark,
}

/// The active [`Mode`], shared by every view in the process.
static ACTIVE_MODE: AtomicU8 = AtomicU8::new(0);

/// The palette currently in use.
#[must_use]
pub fn mode() -> Mode {
    if ACTIVE_MODE.load(Ordering::Relaxed) == 1 {
        Mode::Dark
    } else {
        Mode::Light
    }
}

/// Every color the interface draws with, in one active variant.
#[derive(Clone, Copy)]
struct Palette {
    paper: Rgba,
    surface: Rgba,
    canvas: Rgba,
    ink: Rgba,
    muted: Hsla,
    faint: Hsla,
    accent: Rgba,
    accent_hover: Rgba,
    accent_active: Rgba,
    border: Hsla,
    border_strong: Hsla,
    success: Rgba,
    danger: Rgba,
    danger_hover: Rgba,
    danger_active: Rgba,
    warning: Rgba,
    info: Rgba,
    card_shadow: Hsla,
    overlay: Hsla,
}

impl Palette {
    /// Cool paper, navy ink, azure accent drawn from the logo.
    fn light() -> Self {
        Self {
            paper: rgb(0xfafafa),
            surface: rgb(0xffffff),
            canvas: rgb(0xeaf0fa),
            ink: rgb(0x0b1a36),
            muted: hsla(218.0 / 360.0, 0.18, 0.32, 0.68),
            faint: hsla(218.0 / 360.0, 0.16, 0.34, 0.42),
            accent: rgb(0x1868db),
            accent_hover: rgb(0x1259c4),
            accent_active: rgb(0x0e4fad),
            border: hsla(218.0 / 360.0, 0.35, 0.2, 0.13),
            border_strong: hsla(214.0 / 360.0, 0.75, 0.48, 0.65),
            success: rgb(0x2b7d64),
            danger: rgb(0xb83a35),
            danger_hover: rgb(0xa12f2b),
            danger_active: rgb(0x882621),
            warning: rgb(0xa86f12),
            info: rgb(0x1b7fa8),
            card_shadow: hsla(218.0 / 360.0, 0.4, 0.12, 0.14),
            overlay: Hsla::black().opacity(0.35),
        }
    }

    /// Deep navy, pale blue ink, a brighter azure accent.
    fn dark() -> Self {
        Self {
            paper: rgb(0x0a1630),
            surface: rgb(0x10244a),
            canvas: rgb(0x050e20),
            ink: rgb(0xe8f0ff),
            muted: hsla(214.0 / 360.0, 0.35, 0.78, 0.66),
            faint: hsla(214.0 / 360.0, 0.3, 0.74, 0.42),
            accent: rgb(0x5bb0ff),
            accent_hover: rgb(0x75bcff),
            accent_active: rgb(0x8fc9ff),
            border: hsla(214.0 / 360.0, 0.4, 0.8, 0.16),
            border_strong: hsla(207.0 / 360.0, 0.85, 0.65, 0.7),
            success: rgb(0x5ec9a8),
            danger: rgb(0xef7b72),
            danger_hover: rgb(0xf5938b),
            danger_active: rgb(0xfaa9a2),
            warning: rgb(0xe3ad55),
            info: rgb(0x58c2e8),
            card_shadow: hsla(215.0 / 360.0, 0.5, 0.04, 0.5),
            overlay: Hsla::black().opacity(0.65),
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
pub fn paper() -> Rgba {
    palette().paper
}

/// Slightly lifted surface for cards and inputs.
#[must_use]
pub fn surface() -> Rgba {
    palette().surface
}

/// Recessed reading canvas behind a page.
#[must_use]
pub fn canvas() -> Rgba {
    palette().canvas
}

/// Background of a rasterized PDF page: the document's own white in the
/// light theme, and the dark paper in the dark one.
#[must_use]
pub fn page_background() -> Rgba {
    match mode() {
        Mode::Light => rgb(0xffffff),
        Mode::Dark => paper(),
    }
}

/// Primary text.
#[must_use]
pub fn ink() -> Rgba {
    palette().ink
}

/// Secondary text.
#[must_use]
pub fn muted() -> Hsla {
    palette().muted
}

/// Tertiary text, hints and metadata.
#[must_use]
pub fn faint() -> Hsla {
    palette().faint
}

/// The single accent used for primary actions and focus.
#[must_use]
pub fn accent() -> Rgba {
    palette().accent
}

/// Accent at low alpha, for selections and tints.
#[must_use]
pub fn accent_soft(alpha: f32) -> Hsla {
    let accent = palette().accent;
    let hsla: Hsla = accent.into();
    hsla.opacity(alpha)
}

/// A category's chip color from its stored hue (degrees).
///
/// Saturation and lightness follow the active mode so the chip text stays
/// readable on paper and on charcoal; the hue itself is carried by the
/// category, so a rename keeps its color.
#[must_use]
pub fn category_color(hue: u32) -> Hsla {
    let lightness = match mode() {
        Mode::Light => 0.38,
        Mode::Dark => 0.66,
    };
    hsla((hue % 360) as f32 / 360.0, 0.55, lightness, 1.0)
}

/// The full-strength color of a highlight.
fn highlight_rgb(color: HighlightColor) -> Rgba {
    match color {
        HighlightColor::Red => rgb(0xee2c22),
        HighlightColor::Orange => rgb(0xef8600),
        HighlightColor::Yellow => rgb(0xefbd00),
        HighlightColor::Green => rgb(0x19bc32),
        HighlightColor::Blue => rgb(0x006bee),
        HighlightColor::Purple => rgb(0x9643c0),
        HighlightColor::Gray => rgb(0x7b7b80),
    }
}

/// A highlight painted over a page: the palette color, translucent enough to
/// keep the text readable. Dark pages take a little more of it.
#[must_use]
pub fn highlight(color: HighlightColor) -> Hsla {
    let alpha = match mode() {
        Mode::Light => 0.32,
        Mode::Dark => 0.42,
    };
    let hsla: Hsla = highlight_rgb(color).into();
    hsla.opacity(alpha)
}

/// A highlight swatch at full strength, for the selection popup.
#[must_use]
pub fn highlight_swatch(color: HighlightColor) -> Rgba {
    highlight_rgb(color)
}

/// An underline for an underlined annotation: the palette color at a
/// lightness that reads on the page in either theme.
#[must_use]
pub fn underline(color: HighlightColor) -> Hsla {
    let base: Hsla = highlight_rgb(color).into();
    let lightness = match mode() {
        Mode::Light => 0.42,
        Mode::Dark => 0.7,
    };
    hsla(base.h, base.s, lightness, 1.0)
}

/// Hairline borders.
#[must_use]
pub fn border() -> Hsla {
    palette().border
}

/// Stronger border for focused inputs.
#[must_use]
pub fn border_strong() -> Hsla {
    palette().border_strong
}

/// Confirmation green.
#[must_use]
pub fn success() -> Rgba {
    palette().success
}

/// Destructive-action red.
#[must_use]
pub fn danger() -> Rgba {
    palette().danger
}

/// Subtle elevation for cards.
#[must_use]
pub fn card_shadow() -> Hsla {
    palette().card_shadow
}

/// Point the GPUI Kit theme at the interface font and size from Settings.
pub fn set_font(family: SharedString, size: f32, cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_family = family.clone();
        theme.mono_font_family = family;
        theme.font_size = px(size);
        theme.mono_font_size = px(size * 13.0 / BASE_REM);
    });
}

/// Project Genesis' palette and typography onto the GPUI Kit theme, so kit
/// components share the app's paper-and-ink visual language.
pub fn init(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_family = SANS.into();
        theme.mono_font_family = SANS.into();
        theme.font_size = px(16.);
        theme.mono_font_size = px(13.);
        theme.radius = px(6.);
        theme.radius_lg = px(10.);
    });
    apply(cx);
}

/// Switch the whole interface to `mode` and repaint every window.
pub fn set_mode(mode: Mode, cx: &mut App) {
    ACTIVE_MODE.store(
        match mode {
            Mode::Light => 0,
            Mode::Dark => 1,
        },
        Ordering::Relaxed,
    );
    apply(cx);
}

/// Push the active palette into the GPUI Kit theme.
///
/// The mode is written first: setting it makes GPUI Kit load that mode's
/// registered theme and replace the colors, so the palette is applied in a
/// second update, after that load, rather than in the same closure.
fn apply(cx: &mut App) {
    let current = mode();
    Theme::update(cx, |theme| {
        theme.mode = match current {
            Mode::Light => ThemeMode::Light,
            Mode::Dark => ThemeMode::Dark,
        };
    });
    Theme::update(cx, apply_palette);
}

/// Copy the active palette onto every GPUI Kit color role.
fn apply_palette(theme: &mut Theme) {
    let p = palette();

    let ink = p.ink.into();
    let paper = p.paper.into();
    let surface = p.surface.into();
    let canvas = p.canvas.into();
    let accent = p.accent.into();
    let border = p.border;
    let muted = p.muted;

    let colors = &mut theme.colors;
    colors.background = paper;
    colors.foreground = ink;
    colors.border = border;
    colors.input = border;
    colors.ring = accent;
    colors.caret = accent;
    colors.selection = accent_soft(0.22);
    colors.overlay = p.overlay;

    colors.primary = accent;
    colors.primary_foreground = surface;
    colors.primary_hover = p.accent_hover.into();
    colors.primary_active = p.accent_active.into();

    colors.button_primary = accent;
    colors.button_primary_foreground = surface;
    colors.button_primary_hover = p.accent_hover.into();
    colors.button_primary_active = p.accent_active.into();
    colors.button_secondary = surface;
    colors.button_secondary_foreground = ink;
    colors.button_secondary_hover = canvas;
    colors.button_secondary_active = canvas;
    colors.button_danger = p.danger.into();
    colors.button_danger_foreground = surface;
    colors.button_danger_hover = p.danger_hover.into();
    colors.button_danger_active = p.danger_active.into();

    colors.secondary = surface;
    colors.secondary_foreground = ink;
    colors.secondary_hover = canvas;
    colors.secondary_active = canvas;

    colors.muted = canvas;
    colors.muted_foreground = muted;
    // Hover and selected tint for menu items, ghost buttons and list rows:
    // the same gray a selected control fills with, so hovers match focus.
    colors.accent = canvas;
    colors.accent_foreground = ink;

    colors.button = surface;
    colors.button_foreground = ink;
    colors.button_hover = paper;
    colors.button_active = canvas;

    colors.popover = surface;
    colors.popover_foreground = ink;
    colors.list = surface;
    colors.list_hover = canvas;
    colors.list_active = accent_soft(0.16);
    colors.list_active_border = accent;
    colors.list_even = paper;
    colors.list_head = paper;

    colors.sidebar = paper;
    colors.sidebar_foreground = ink;
    colors.sidebar_border = border;
    colors.title_bar = paper;
    colors.title_bar_border = border;
    colors.status_bar = paper;
    colors.status_bar_border = border;

    colors.tab = paper;
    colors.tab_active = surface;
    colors.tab_foreground = muted;
    colors.tab_active_foreground = ink;
    colors.tab_bar = paper;

    colors.danger = p.danger.into();
    colors.success = p.success.into();
    colors.warning = p.warning.into();
    colors.info = p.info.into();
    colors.link = accent;
    colors.link_hover = p.accent_hover.into();

    colors.scrollbar = Hsla::transparent_black();
    colors.scrollbar_thumb = border;
    colors.scrollbar_thumb_hover = muted;
    colors.skeleton = canvas;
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
