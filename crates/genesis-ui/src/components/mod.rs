//! Small shared UI helpers.

use gpui_kit::{Div, SharedString, div, prelude::*};

use crate::theme;

/// A small uppercase label used above sections and fields.
pub fn eyebrow(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(theme::rem(10.5))
        .font_weight(theme::WEIGHT_SEMIBOLD)
        .text_color(theme::faint())
        .child(text.into())
}
