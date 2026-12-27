//! Shared view chrome.

pub mod category_picker;
pub mod library;
pub mod reader;
pub mod settings;

use gpui_kit::{
    ClickEvent, Context, Div, SharedString,
    assets::IconName,
    component::{
        Icon, Sizable as _, button::ButtonVariants as _, progress::Progress, spinner::Spinner,
        status_bar::StatusBar,
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use crate::{
    app::{GenesisApp, StatusKind, ToastAction},
    components::{button, icon_button},
    theme,
    update::UpdateAction,
};

impl GenesisApp {
    /// The thin footer shown at the bottom of every view. `location` is quiet
    /// context shown before the status, such as the active bucket.
    pub(crate) fn status_bar(
        &self,
        hint: impl Into<SharedString>,
        location: Option<SharedString>,
    ) -> impl IntoElement {
        let (text, color) = match &self.status {
            Some(status) => (
                status.text.clone(),
                match status.kind {
                    StatusKind::Info => theme::muted(),
                    StatusKind::Success => theme::success().into(),
                    StatusKind::Error => theme::danger().into(),
                },
            ),
            None => (t!("common.ready").into(), theme::success().into()),
        };

        StatusBar::new()
            .h(px(32.))
            .px(px(20.))
            .left(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(location, |this, location| {
                        this.child(div().text_color(theme::faint()).child(location))
                    })
                    .child(div().size(px(5.)).rounded_full().bg(color.opacity(0.8)))
                    .child(div().text_color(color).child(text)),
            )
            .right(div().text_color(theme::faint()).child(hint.into()))
    }

    /// The floating toast in the bottom-right corner, if one is showing. It
    /// mirrors the default notification look (type icon, message, card) and is
    /// drawn above every view, so update messages reach the reader and Settings
    /// too. Actionable toasts carry a button and a close control. While an
    /// update installs, the toast becomes a progress card that shows
    /// "Downloading…" and "Updating…" together with one progress bar.
    pub(crate) fn toast_layer(&self, cx: &mut Context<Self>) -> Option<Div> {
        let toast = self.toast.as_ref()?;
        let updating = self.update.read(cx).is_updating();
        let progress = self.update.read(cx).progress_percent();
        let action = toast.action.clone();

        let card = div()
            // Keep clicks inside the toast from reaching controls painted
            // underneath it (for example the library's next-page button).
            .occlude()
            .rounded(px(10.))
            .border_1()
            .bg(theme::surface())
            .shadow_lg();
        // Bottom-right, just above the status bar, with equal side margins so
        // the card stays on-screen when the window is narrower than it.
        let frame = |card: Div| {
            div()
                .absolute()
                .bottom(px(42.))
                .left(px(14.))
                .right(px(14.))
                .flex()
                .justify_end()
                .child(card)
        };

        if updating {
            let progress_label = match progress {
                Some(value) => format!("{} {}%", t!("update.downloading"), value.round() as u32),
                None => t!("update.downloading").into_owned(),
            };
            let percent = progress.map(|value| format!("{}%", value.round() as u32));
            return Some(frame(
                card.w_full()
                    .max_w(px(380.))
                    .border_color(theme::accent_soft(0.35))
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(36.))
                                    .rounded(px(9.))
                                    .bg(theme::accent_soft(0.12))
                                    .child(Spinner::new().small().color(theme::accent().into())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .text_size(theme::rem(12.5))
                                                    .font_weight(theme::WEIGHT_SEMIBOLD)
                                                    .child(t!("update.updating")),
                                            )
                                            .children(percent.map(|percent| {
                                                div()
                                                    .text_size(theme::rem(12.))
                                                    .font_weight(theme::WEIGHT_SEMIBOLD)
                                                    .text_color(theme::accent())
                                                    .child(percent)
                                            })),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme::rem(11.5))
                                            .line_height(theme::rem(16.))
                                            .text_color(theme::muted())
                                            .child(toast.message.clone()),
                                    ),
                            ),
                    )
                    .child(
                        Progress::new("toast-progress")
                            .value(progress.unwrap_or(0.))
                            .loading(progress.is_none())
                            .color(theme::accent())
                            .small()
                            .accessibility_label(progress_label),
                    ),
            ));
        }

        let (icon, color) = match toast.kind {
            StatusKind::Info => (IconName::Info, theme::muted()),
            StatusKind::Success => (IconName::CircleCheck, theme::success().into()),
            StatusKind::Error => (IconName::CircleX, theme::danger().into()),
        };
        let action_button = action.clone().map(|action| {
            let (icon, label) = match &action {
                // Installing means downloading the new binary and applying
                // it in place, so the button reads "Update".
                ToastAction::Update(UpdateAction::Install) => {
                    (IconName::ArrowDown, t!("update.update_now"))
                }
                ToastAction::Update(UpdateAction::Restart) => {
                    (IconName::RefreshCw, t!("update.restart_now"))
                }
                ToastAction::OpenDocument(_) => (IconName::ArrowRight, t!("toast.open")),
            };

            button("toast-action")
                .primary()
                .icon(icon)
                .label(label.into_owned())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.handle_toast_action(action.clone(), window, cx);
                }))
        });
        let dismiss = action.map(|_| {
            icon_button("toast-dismiss", IconName::Close, t!("update.dismiss"))
                .ghost()
                .small()
                .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| this.dismiss_toast(cx)))
        });
        Some(frame(
            card.max_w(px(640.))
                .border_color(theme::border())
                .p(px(14.))
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(32.))
                        .rounded(px(8.))
                        .bg(color.opacity(0.12))
                        .child(Icon::new(icon).small().text_color(color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::rem(12.5))
                        .line_height(theme::rem(18.))
                        .child(toast.message.clone()),
                )
                .children(action_button)
                .children(dismiss),
        ))
    }

    /// The ghost "← Library" button atop the Reader.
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
