//! Small shared UI helpers.
//!
//! Anything every clickable surface needs — above all the pointer cursor —
//! is applied here so call sites can't forget it. Reach for these before
//! constructing a `Button` or a clickable `div` by hand.

use gpui_kit::{
    CursorStyle, Div, ElementId, Hsla, SharedString, Stateful, Styled, assets::IconName,
    component::button::Button, div, prelude::*, px,
};

use crate::theme;

/// A button with the pointer cursor already applied — the default for every
/// button in the app. Chain variant/icon/label/click as usual.
pub fn button(id: impl Into<ElementId>) -> Button {
    Button::new(id).cursor_pointer()
}

/// An icon-only button whose tooltip and accessibility label come from one
/// string, so they can't drift apart. Chain `.ghost()`/`.small()` as needed.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
) -> Button {
    let label: SharedString = label.into();
    button(id)
        .icon(icon)
        .tooltip(label.clone())
        .accessibility_label(label)
}

/// Pointer-cursor for clickable elements that aren't `Button`s (rows, tabs,
/// switches, selects). Prefer this over spelling `.cursor_pointer()` at each
/// call site.
pub trait ClickableExt: Sized {
    /// Apply the pointer cursor.
    fn clickable(self) -> Self;
}

impl<T: Styled> ClickableExt for T {
    fn clickable(self) -> Self {
        self.cursor_pointer()
    }
}

/// The pointer cursor, unless the control is disabled (then the plain arrow):
/// `button("prev").ghost().cursor_if_enabled(page > 0)`.
pub trait ButtonCursorExt: Sized {
    /// Keep the pointer cursor only while `enabled` (see [`button`]).
    fn cursor_if_enabled(self, enabled: bool) -> Self;
}

impl ButtonCursorExt for Button {
    fn cursor_if_enabled(self, enabled: bool) -> Self {
        if enabled {
            self
        } else {
            self.cursor(CursorStyle::Arrow)
        }
    }
}

/// A small uppercase label used above sections and fields.
pub fn eyebrow(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(theme::rem(10.5))
        .font_weight(theme::WEIGHT_SEMIBOLD)
        .text_color(theme::faint())
        .child(text.into())
}

/// A serif display heading at a design size (with its drawn line height).
pub fn serif_heading(text: impl Into<SharedString>, size: f32, line_height: f32) -> Div {
    div()
        .font_family(theme::SERIF)
        .text_size(theme::rem(size))
        .line_height(theme::rem(line_height))
        .child(text.into())
}

/// The short vertical rule between toolbar groups.
#[must_use]
pub fn v_divider() -> Div {
    div().h(px(22.)).w(px(1.)).bg(theme::border())
}

/// A full-width horizontal rule between sections.
#[must_use]
pub fn h_divider() -> Div {
    div().h(px(1.)).w_full().bg(theme::border())
}

/// A small rounded chip: an optional colored dot before the label.
///
/// Selected chips take `color` (the accent when `None`) for their border,
/// tint, and text; unselected ones stay neutral until hovered. Callers attach
/// `on_click` (and `clickable`) when the chip filters or toggles.
pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    color: Option<Hsla>,
    selected: bool,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let tint: Hsla = color.unwrap_or_else(|| theme::accent().into());
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(4.))
        .border_1()
        .text_size(theme::rem(11.))
        .when(selected, |this| {
            this.border_color(tint.opacity(0.55))
                .bg(tint.opacity(0.12))
                .text_color(tint)
        })
        .when(!selected, |this| {
            this.border_color(theme::border())
                .text_color(theme::muted())
                .hover(|style| style.bg(theme::surface()))
        })
        .children(color.map(|color| div().size(px(5.)).rounded_full().bg(color)))
        .child(label)
}

/// Centered title-and-hint placeholder for an empty sidebar list.
pub fn sidebar_placeholder(title: impl Into<SharedString>, hint: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .px(px(16.))
        .py(px(28.))
        .text_center()
        .child(
            div()
                .text_size(theme::rem(12.))
                .text_color(theme::muted())
                .child(title.into()),
        )
        .child(
            div()
                .text_size(theme::rem(11.))
                .line_height(theme::rem(17.))
                .text_color(theme::faint())
                .child(hint.into()),
        )
}
