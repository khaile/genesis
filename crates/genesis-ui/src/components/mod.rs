//! Small shared UI helpers: labels, buttons, fields, and the status bar.

use rune::{Color, Cursor, El, TextEdit, col, el, row, text, text_input};

use crate::{app::GenesisApp, theme};

/// A small uppercase label used above sections and fields.
pub fn eyebrow(label: impl Into<String>, scale: f32) -> El {
    text(label.into())
        .font(theme::body(scale, 10.5, theme::WEIGHT_SEMIBOLD))
        .color(theme::faint())
}

/// How a button is painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// Bare text; the workhorse for toolbars.
    Ghost,
    /// Filled with the accent.
    Primary,
    /// Outlined on the surface color.
    Secondary,
}

/// A text button. The caller attaches `.on_press(..)`.
pub fn button(
    key: impl rune::IntoMemoKey,
    label: impl Into<String>,
    kind: ButtonKind,
    scale: f32,
) -> El {
    let (bg, fg, border) = match kind {
        ButtonKind::Ghost => (Color::TRANSPARENT, theme::ink(), Color::TRANSPARENT),
        ButtonKind::Primary => (theme::accent(), theme::surface(), theme::accent()),
        ButtonKind::Secondary => (theme::surface(), theme::ink(), theme::border()),
    };
    let hover = match kind {
        ButtonKind::Ghost => theme::canvas(),
        ButtonKind::Primary => theme::accent_hover(),
        ButtonKind::Secondary => theme::canvas(),
    };
    row()
        .key(key)
        .role("button")
        .h(theme::rem(scale, 30.0))
        .px(theme::rem(scale, 10.0))
        .gap(theme::rem(scale, 6.0))
        .center()
        .radius(theme::rem(scale, 6.0))
        .fill(bg)
        .border(1.0, border)
        .hover(hover)
        .press(hover)
        .cursor(Cursor::Pointer)
        .child(
            text(label.into())
                .font(theme::body(scale, 12.0, theme::WEIGHT_REGULAR))
                .color(fg),
        )
}

/// A small rounded chip: an optional colored dot before the label.
///
/// Selected chips take `color` (the accent when `None`) for their border,
/// tint, and text; unselected ones stay neutral until hovered. Callers attach
/// `.on_press(..)` when the chip filters or toggles.
pub fn chip(
    key: impl rune::IntoMemoKey,
    label: impl Into<String>,
    color: Option<Color>,
    selected: bool,
    scale: f32,
) -> El {
    let label = label.into();
    let tint = color.unwrap_or_else(theme::accent);
    row()
        .key(key)
        .role("button")
        .center_y()
        .h(theme::rem(scale, 22.0))
        .px(theme::rem(scale, 8.0))
        .gap(theme::rem(scale, 5.0))
        .radius(theme::rem(scale, 4.0))
        .border(
            1.0,
            if selected {
                tint.alpha(0.55)
            } else {
                theme::border()
            },
        )
        .fill(if selected {
            tint.alpha(0.12)
        } else {
            Color::TRANSPARENT
        })
        .hover(if selected {
            Color::TRANSPARENT
        } else {
            theme::surface()
        })
        .cursor(Cursor::Pointer)
        .children(color.map(|color| {
            el().size(theme::rem(scale, 5.0), theme::rem(scale, 5.0))
                .radius(theme::rem(scale, 2.5))
                .fill(color)
        }))
        .child(
            text(label)
                .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                .color(if selected { tint } else { theme::muted() }),
        )
}

/// A square button holding one glyph. `label` is its accessible name and tooltip.
pub fn icon_button(
    key: impl rune::IntoMemoKey,
    glyph: impl Into<String>,
    label: impl Into<String>,
    kind: ButtonKind,
    scale: f32,
) -> El {
    let label = label.into();
    button(key, glyph, kind, scale)
        .label(label.clone())
        .help(label)
        .w(theme::rem(scale, 30.0))
        .px(0.0)
        .justify_center()
}

/// A button glyph disabled at the edges of the app's ranges.
pub fn stepper(
    key: impl rune::IntoMemoKey,
    glyph: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    scale: f32,
) -> El {
    let b = icon_button(key, glyph, label, ButtonKind::Ghost, scale);
    if enabled { b } else { b.opacity(0.35) }
}

/// A labeled text field around a `TextEdit`; the caller supplies the
/// state accessor `on_edit` returns the edited field from.
pub fn text_field<S: 'static>(
    key: impl rune::IntoMemoKey,
    label: impl Into<String>,
    edit: &TextEdit,
    scale: f32,
    on_edit: fn(&mut S) -> &mut TextEdit,
) -> El {
    let label = label.into();
    el().key(key)
        .w_full()
        .h(theme::rem(scale, 32.0))
        .px(theme::rem(scale, 8.0))
        .center_y()
        .radius(theme::rem(scale, 6.0))
        .fill(theme::surface())
        .border(1.0, theme::border())
        .child(
            text_input(edit, theme::body(scale, 13.0, theme::WEIGHT_REGULAR))
                .w_full()
                .label(label.clone())
                .placeholder(label, theme::faint())
                .on_edit(on_edit),
        )
}

/// An on/off switch. The caller attaches `.on_press(..)`.
pub fn switch(key: impl rune::IntoMemoKey, on: bool, label: impl Into<String>, scale: f32) -> El {
    let knob = el()
        .key("knob")
        .size(theme::rem(scale, 16.0), theme::rem(scale, 16.0))
        .radius(theme::rem(scale, 8.0))
        .fill(if on { theme::surface() } else { theme::faint() })
        .absolute(
            if on {
                theme::rem(scale, 18.0)
            } else {
                theme::rem(scale, 2.0)
            },
            theme::rem(scale, 2.0),
        );
    el().key(key)
        .role("switch")
        .label(label)
        .checked(on)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(theme::rem(scale, 36.0), theme::rem(scale, 20.0))
        .radius(theme::rem(scale, 10.0))
        .fill(if on { theme::accent() } else { theme::border() })
        .child(knob)
}

/// A one-point hairline filling the available width.
#[must_use]
pub fn divider() -> El {
    el().w_full().h(1.0).fill(theme::border())
}

/// The thin footer shown at the bottom of every view. `location` names the
/// bucket or mounted folder in use, when one is configured.
pub fn status_bar(app: &GenesisApp, hint: &str, location: Option<String>) -> El {
    let scale = app.text_scale();
    let (message, color) = match &app.status {
        Some(status) => (
            status.text.clone(),
            match status.kind {
                crate::app::StatusKind::Info => theme::muted(),
                crate::app::StatusKind::Success => theme::success(),
                crate::app::StatusKind::Error => theme::danger(),
            },
        ),
        None => ("Ready".to_string(), theme::muted()),
    };
    let has_status = app.status.is_some();
    row()
        .key("status-bar")
        .w_full()
        .h(theme::rem(scale, 32.0))
        .px(theme::rem(scale, 20.0))
        .justify_between()
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], theme::border())
        .fill(theme::paper())
        .child(
            row()
                .center_y()
                .gap(theme::rem(scale, 8.0))
                .children(location.map(|location| {
                    text(location)
                        .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                        .color(theme::faint())
                }))
                .child(
                    el().size(theme::rem(scale, 5.0), theme::rem(scale, 5.0))
                        .radius(theme::rem(scale, 2.5))
                        .fill(if has_status { color } else { theme::faint() }),
                )
                .child(
                    text(message)
                        .max_w(theme::rem(scale, 720.0))
                        .truncate()
                        .font(theme::body(scale, 11.5, theme::WEIGHT_REGULAR))
                        .color(color),
                ),
        )
        .child(
            text(hint.to_string())
                .font(theme::body(scale, 11.0, theme::WEIGHT_REGULAR))
                .color(theme::faint()),
        )
}

/// A scrollable column that fills the remaining space of a flex column.
pub fn scroll_column(key: impl rune::IntoMemoKey) -> El {
    col()
        .key(key)
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
}
