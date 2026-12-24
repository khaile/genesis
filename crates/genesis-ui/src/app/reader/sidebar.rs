//! Reader sidebar and bookmarks.

use genesis_core::db::Bookmark;
use gpui_kit::{Context, Window};
use rust_i18n::t;

use super::{clamp_sidebar_width, push_undo};
use crate::app::{GenesisApp, SidebarTab, StatusKind, UndoStep};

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
        let before = self.bookmark_snapshot(&document_id);
        match self.library.toggle_bookmark(&document_id, page) {
            Ok(bookmarked) => {
                if let Some(reader) = self.reader.as_mut() {
                    push_undo(&mut reader.undo, UndoStep::Bookmarks(before));
                }
                let (message, kind) = if bookmarked {
                    (
                        t!("status.bookmarked", page = page + 1),
                        StatusKind::Success,
                    )
                } else {
                    (
                        t!("status.bookmark_removed", page = page + 1),
                        StatusKind::Info,
                    )
                };
                self.set_status(message, kind, cx);
            }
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
        let before = self.bookmark_snapshot(&document_id);
        if let Err(error) = self.library.remove_bookmark(&document_id, page) {
            self.set_status(
                t!("status.bookmark_remove_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            );
            return;
        }
        if let Some(reader) = self.reader.as_mut() {
            push_undo(&mut reader.undo, UndoStep::Bookmarks(before));
        }
        self.reload_bookmarks();
    }

    /// A document's bookmarks from the database, falling back to the cache
    /// when the read fails.
    fn bookmark_snapshot(&self, document_id: &str) -> Vec<Bookmark> {
        self.library.bookmarks(document_id).unwrap_or_else(|_| {
            self.reader
                .as_ref()
                .map(|reader| reader.bookmarks.clone())
                .unwrap_or_default()
        })
    }

    /// Re-read the open document's bookmarks after a change. On a failed read
    /// the previous list stays, so it is never silently emptied.
    pub(super) fn reload_bookmarks(&mut self) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if let Ok(bookmarks) = self.library.bookmarks(&reader.document.id) {
            reader.bookmarks = bookmarks;
        }
    }
}
