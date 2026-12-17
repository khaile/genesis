//! Shared view chrome.

pub mod library;
pub mod reader;
pub mod settings;

use gpui_kit::{
    Context, Div, SharedString,
    assets::IconName,
    component::{Icon, Sizable as _, button::ButtonVariants as _, status_bar::StatusBar},
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use crate::{
    app::{GenesisApp, StatusKind},
    components::button,
    theme,
};

impl GenesisApp {
    /// The thin footer shown at the bottom of every view.
    pub(crate) fn status_bar(&self, hint: impl Into<SharedString>) -> impl IntoElement {
        let (text, color) = match &self.status {
            Some(status) => (
                status.text.clone(),
                match status.kind {
                    StatusKind::Info => theme::muted(),
                    StatusKind::Success => theme::success().into(),
                    StatusKind::Error => theme::danger().into(),
                },
            ),
            None => (t!("common.ready").into(), theme::muted()),
        };
        let has_status = self.status.is_some();

        StatusBar::new()
            .h(px(32.))
            .px(px(20.))
            .left(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(5.)).rounded_full().bg(if has_status {
                        color.opacity(0.8)
                    } else {
                        theme::faint()
                    }))
                    .child(div().text_color(color).child(text)),
            )
            .right(div().text_color(theme::faint()).child(hint.into()))
    }

    /// The floating toast in the top-right corner, if one is showing. It
    /// mirrors the default notification look (type icon, message, card) but
    /// carries no close button: it hides itself after a few seconds.
    pub(crate) fn toast_layer(&self) -> Option<Div> {
        let toast = self.toast.as_ref()?;
        let (icon, color) = match toast.kind {
            StatusKind::Info => (IconName::Info, theme::muted()),
            StatusKind::Success => (IconName::CircleCheck, theme::success().into()),
            StatusKind::Error => (IconName::CircleX, theme::danger().into()),
        };
        Some(
            div()
                .absolute()
                .top(px(16.))
                .right(px(16.))
                .max_w(px(380.))
                .flex()
                .items_center()
                .gap_2()
                .p(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme::border())
                .bg(theme::surface())
                .shadow_lg()
                .child(Icon::new(icon).small().text_color(color))
                .child(
                    div()
                        .flex_1()
                        .text_size(theme::rem(12.5))
                        .line_height(theme::rem(18.))
                        .child(toast.message.clone()),
                ),
        )
    }

    /// The ghost "← Library" button atop the Reader and Settings.
    pub(crate) fn back_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::component::button::Button {
        button(id)
            .ghost()
            .icon(IconName::ArrowLeft)
            .label(t!("common.library"))
            .on_click(cx.listener(Self::on_back_click))
    }
}
