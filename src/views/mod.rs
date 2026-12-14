//! Shared view chrome.

pub mod library;
pub mod reader;
pub mod settings;

use gpui_kit::{SharedString, component::status_bar::StatusBar, div, prelude::*, px};

use crate::{app::GenesisApp, theme};

impl GenesisApp {
    /// The thin footer shown at the bottom of every view.
    pub(crate) fn status_bar(&self, hint: &'static str) -> impl IntoElement {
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
            .right(
                div()
                    .text_color(theme::faint())
                    .child(SharedString::from(hint)),
            )
    }
}
