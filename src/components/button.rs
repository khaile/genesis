//! Small styled buttons and shared chrome bits.

use gpui::{
    App, ClickEvent, ElementId, IntoElement, RenderOnce, SharedString, Window, div, prelude::*, px,
    rgb,
};

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    /// The one filled, accent-colored action on a screen.
    Primary,
    /// Outlined action.
    Secondary,
    /// Quiet, text-only action.
    Ghost,
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    variant: ButtonVariant,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: ButtonVariant::Secondary,
            disabled: false,
            on_click: None,
        }
    }

    pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            variant: ButtonVariant::Primary,
            ..Self::new(id, label)
        }
    }

    pub fn ghost(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            variant: ButtonVariant::Ghost,
            ..Self::new(id, label)
        }
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            label,
            variant,
            disabled,
            on_click,
        } = self;

        let (background, text_color) = match variant {
            ButtonVariant::Primary => (theme::accent(), rgb(0xfdfbf6).into()),
            ButtonVariant::Secondary => (theme::surface(), theme::ink().into()),
            ButtonVariant::Ghost => (theme::paper(), theme::muted()),
        };

        let mut element = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(34.))
            .px_3()
            .rounded(px(6.))
            .text_size(px(13.))
            .font_weight(theme::WEIGHT_MEDIUM)
            .text_color(text_color)
            .bg(background)
            .cursor_pointer();

        if variant == ButtonVariant::Secondary {
            element = element.border_1().border_color(theme::border());
        }

        if disabled {
            element = element.opacity(0.4).cursor_default();
        } else {
            element = match variant {
                ButtonVariant::Primary => element
                    .hover(|style| style.bg(rgb(0x9e3f24)))
                    .active(|style| style.bg(rgb(0x8a361e))),
                ButtonVariant::Secondary => element
                    .hover(|style| style.bg(theme::paper()))
                    .active(|style| style.bg(theme::canvas())),
                ButtonVariant::Ghost => element
                    .hover(|style| {
                        style
                            .bg(theme::ink().opacity(0.05))
                            .text_color(theme::ink())
                    })
                    .active(|style| style.bg(theme::ink().opacity(0.08))),
            };
            if let Some(handler) = on_click {
                element = element.on_click(handler);
            }
        }

        element.child(label)
    }
}

/// A small uppercase label used above sections and fields.
pub fn eyebrow(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_size(px(10.5))
        .font_weight(theme::WEIGHT_SEMIBOLD)
        .text_color(theme::faint())
        .child(text.into())
}
