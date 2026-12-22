//! Shared view chrome.

pub mod category_picker;
pub mod library;
pub mod reader;
pub mod settings;

use gpui_kit::{
    ClickEvent, Context, Div, SharedString,
    assets::IconName,
    component::{
        Disableable as _, Icon, Sizable as _, button::ButtonVariants as _, progress::Progress,
        status_bar::StatusBar,
    },
    div,
    prelude::*,
    px,
};
use rust_i18n::t;

use crate::{
    app::{GenesisApp, StatusKind},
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
    /// too. Actionable toasts carry a button and a close control.
    pub(crate) fn toast_layer(&self, cx: &mut Context<Self>) -> Option<Div> {
        let toast = self.toast.as_ref()?;
        let (icon, color) = match toast.kind {
            StatusKind::Info => (IconName::Info, theme::muted()),
            StatusKind::Success => (IconName::CircleCheck, theme::success().into()),
            StatusKind::Error => (IconName::CircleX, theme::danger().into()),
        };
        let action = toast.action;
        let updating = self.update.read(cx).is_updating();
        let progress = self.update.read(cx).progress_percent();
        let progress_label = match progress {
            Some(value) => format!("{} {}%", t!("update.downloading"), value.round() as u32),
            None => t!("update.downloading").into_owned(),
        };
        // While an update installs, the action slot shows the progress
        // instead of a button: a loading "Updating… 42%" label, mirroring
        // the progress bar under the message.
        let updating_button = updating.then(|| {
            let label = match progress {
                Some(value) => format!("{} {}%", t!("update.updating"), value.round() as u32),
                None => t!("update.updating").into_owned(),
            };
            button("toast-updating")
                .primary()
                .loading(true)
                .disabled(true)
                .label(label)
        });

        let action_button = updating_button.or_else(|| {
            action.map(|action| {
                let (icon, label) = match action {
                    // Installing means downloading the new binary and applying
                    // it in place, so the button reads "Update".
                    UpdateAction::Install => (IconName::RefreshCw, t!("update.update_now")),
                    UpdateAction::Restart => (IconName::RefreshCw, t!("update.restart_now")),
                };

                button("toast-action")
                    .primary()
                    .icon(icon)
                    .label(label.into_owned())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        this.handle_toast_action(action, cx);
                    }))
            })
        });
        let dismiss = action.map(|_| {
            icon_button("toast-dismiss", IconName::Close, t!("update.dismiss"))
                .ghost()
                .small()
                .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| this.dismiss_toast(cx)))
        });
        Some(
            div()
                .absolute()
                // Bottom-right, just above the status bar, so the toast
                // hugs the corner instead of floating over the content.
                .bottom(px(34.))
                .right(px(5.))
                // Keep clicks inside the toast from reaching controls painted
                // underneath it (for example the library's next-page button).
                .occlude()
                .max_w(px(640.))
                .flex()
                .items_center()
                .gap_2()
                .p(px(12.))
                .rounded(px(4.))
                .border_1()
                .border_color(theme::border())
                .bg(theme::surface())
                .shadow_lg()
                .child(Icon::new(icon).small().text_color(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(theme::rem(12.5))
                                .line_height(theme::rem(18.))
                                .child(toast.message.clone()),
                        )
                        .when(updating, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div().flex_1().child(
                                            Progress::new("toast-progress")
                                                .value(progress.unwrap_or(0.))
                                                .loading(progress.is_none())
                                                .color(theme::accent())
                                                .accessibility_label(progress_label.clone()),
                                        ),
                                    )
                                    .children(progress.map(|value| {
                                        div()
                                            .text_size(theme::rem(11.))
                                            .text_color(theme::muted())
                                            .child(format!("{}%", value.round() as u32))
                                    })),
                            )
                        }),
                )
                .children(action_button)
                .children(dismiss),
        )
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
