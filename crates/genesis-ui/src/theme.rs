//! Visual language for Genesis: warm paper, ink, and a single rust accent.

use gpui_kit::{
    App, FontWeight, Hsla, Rems, Rgba, SharedString, component::Theme, hsla, px, rems, rgb,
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

/// Main window background.
#[must_use]
pub fn paper() -> Rgba {
    rgb(0xf5f2ea)
}

/// Slightly lighter surface for cards and inputs.
#[must_use]
pub fn surface() -> Rgba {
    rgb(0xfbf9f3)
}

/// Recessed reading canvas behind a page.
#[must_use]
pub fn canvas() -> Rgba {
    rgb(0xe7e1d5)
}

/// Primary text.
#[must_use]
pub fn ink() -> Rgba {
    rgb(0x201e19)
}

/// Secondary text.
#[must_use]
pub fn muted() -> Hsla {
    hsla(42.0 / 360.0, 0.08, 0.28, 0.62)
}

/// Tertiary text, hints and metadata.
#[must_use]
pub fn faint() -> Hsla {
    hsla(42.0 / 360.0, 0.08, 0.28, 0.38)
}

/// The single accent used for primary actions and focus.
#[must_use]
pub fn accent() -> Rgba {
    rgb(0xb44a2b)
}

/// Accent at low alpha, for selections and tints.
#[must_use]
pub fn accent_soft(alpha: f32) -> Hsla {
    hsla(14.0 / 360.0, 0.62, 0.44, alpha)
}

/// Hairline borders.
#[must_use]
pub fn border() -> Hsla {
    hsla(42.0 / 360.0, 0.1, 0.2, 0.14)
}

/// Stronger border for focused inputs.
#[must_use]
pub fn border_strong() -> Hsla {
    hsla(14.0 / 360.0, 0.62, 0.44, 0.65)
}

/// Confirmation green.
#[must_use]
pub fn success() -> Rgba {
    rgb(0x3f6b52)
}

/// Destructive-action red.
#[must_use]
pub fn danger() -> Rgba {
    rgb(0xa3342a)
}

/// Subtle elevation for white cards.
#[must_use]
pub fn card_shadow() -> Hsla {
    hsla(42.0 / 360.0, 0.12, 0.12, 0.12)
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

        let ink = ink().into();
        let paper = paper().into();
        let surface = surface().into();
        let canvas = canvas().into();
        let accent = accent().into();
        let border = border();
        let muted = muted();

        let colors = &mut theme.colors;
        colors.background = paper;
        colors.foreground = ink;
        colors.border = border;
        colors.input = border;
        colors.ring = accent;
        colors.caret = accent;
        colors.selection = accent_soft(0.22);
        colors.overlay = Hsla::black().opacity(0.35);

        colors.primary = accent;
        colors.primary_foreground = surface;
        colors.primary_hover = rgb(0x9e3f24).into();
        colors.primary_active = rgb(0x8a361e).into();

        colors.button_primary = accent;
        colors.button_primary_foreground = surface;
        colors.button_primary_hover = rgb(0x9e3f24).into();
        colors.button_primary_active = rgb(0x8a361e).into();
        colors.button_secondary = surface;
        colors.button_secondary_foreground = ink;
        colors.button_secondary_hover = canvas;
        colors.button_secondary_active = canvas;
        colors.button_danger = danger().into();
        colors.button_danger_foreground = surface;
        colors.button_danger_hover = rgb(0x8f2c24).into();
        colors.button_danger_active = rgb(0x7a251e).into();

        colors.secondary = surface;
        colors.secondary_foreground = ink;
        colors.secondary_hover = canvas;
        colors.secondary_active = canvas;

        colors.muted = canvas;
        colors.muted_foreground = muted;
        colors.accent = surface;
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

        colors.danger = danger().into();
        colors.success = success().into();
        colors.warning = rgb(0xb07a2a).into();
        colors.info = rgb(0x4a6b7a).into();
        colors.link = accent;
        colors.link_hover = rgb(0x9e3f24).into();

        colors.scrollbar = Hsla::transparent_black();
        colors.scrollbar_thumb = border;
        colors.scrollbar_thumb_hover = muted;
        colors.skeleton = canvas;
    });
}
