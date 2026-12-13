//! Shared view chrome.

pub mod library;
pub mod reader;
pub mod settings;

use gpui::{Div, SharedString, div, prelude::*, px};

use crate::{app::GenesisApp, theme};

impl GenesisApp {
    /// The thin footer shown at the bottom of every view.
    pub(crate) fn status_bar(&self, hint: &'static str) -> Div {
        let (text, color) = match &self.status {
            Some(status) => (
                status.text.clone(),
                match status.kind {
                    crate::app::StatusKind::Info => theme::muted(),
                    crate::app::StatusKind::Success => theme::success().into(),
                    crate::app::StatusKind::Error => theme::danger().into(),
                },
            ),
            None => (SharedString::from("Ready"), theme::muted()),
        };
        let has_status = self.status.is_some();

        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(32.))
            .px(px(20.))
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::paper())
            .text_size(px(11.5))
            .text_color(theme::muted())
            .child(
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
            .child(
                div()
                    .text_color(theme::faint())
                    .child(SharedString::from(hint)),
            )
    }
}
