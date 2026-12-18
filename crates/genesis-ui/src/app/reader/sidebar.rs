//! Reader sidebar and bookmarks.

use gpui_kit::{Context, Window};
use rust_i18n::t;

use super::clamp_sidebar_width;
use crate::app::{GenesisApp, SidebarTab, StatusKind};

impl GenesisApp {
    pub(crate) fn toggle_sidebar(
        &mut self,
        tab: SidebarTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.show_sidebar && reader.sidebar_tab == tab {
            reader.show_sidebar = false;
        } else {
            reader.show_sidebar = true;
            reader.sidebar_tab = tab;
        }
        reader.requested_width = 0;
        self.request_page_render(window, cx);
        cx.notify();
    }

    /// Resize the sidebar as its edge is dragged to window x-coordinate `x`.
    pub(crate) fn resize_sidebar(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        let viewport = f32::from(window.bounds().size.width);
        let width = clamp_sidebar_width(x, viewport);
        {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            if (reader.sidebar_width - width).abs() < 0.5 {
                return;
            }
            reader.sidebar_width = width;
        }
        // Only re-render the page once the width has moved enough to matter;
        // the sidebar itself follows the pointer on every frame.
        self.handle_resize(window, cx);
        cx.notify();
    }

    pub(crate) fn switch_sidebar_tab(
        &mut self,
        tab: SidebarTab,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if reader.sidebar_tab != tab {
            reader.sidebar_tab = tab;
            reader.show_sidebar = true;
            cx.notify();
        }
    }

    pub(crate) fn toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let document_id = reader.document.id.clone();
        let page = reader.page;
        match self.library.toggle_bookmark(&document_id, page) {
            Ok(true) => self.set_status(
                t!("status.bookmarked", page = page + 1),
                StatusKind::Success,
                cx,
            ),
            Ok(false) => self.set_status(
                t!("status.bookmark_removed", page = page + 1),
                StatusKind::Info,
                cx,
            ),
            Err(error) => self.set_status(
                t!("status.bookmark_update_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            ),
        }
        self.reload_bookmarks();
    }

    pub(crate) fn remove_bookmark(&mut self, page: u32, cx: &mut Context<Self>) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let document_id = reader.document.id.clone();
        if let Err(error) = self.library.remove_bookmark(&document_id, page) {
            self.set_status(
                t!("status.bookmark_remove_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            );
            return;
        }
        self.reload_bookmarks();
    }

    fn reload_bookmarks(&mut self) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        reader.bookmarks = self
            .library
            .bookmarks(&reader.document.id)
            .unwrap_or_default();
    }
}
