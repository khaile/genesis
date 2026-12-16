//! Keyboard and menu action handlers.

use super::*;

impl GenesisApp {
    pub(super) fn handle_copy_selection(
        &mut self,
        _: &CopySelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_selection(cx);
    }

    pub(super) fn handle_find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(window, cx);
    }

    pub(super) fn handle_next_page(
        &mut self,
        _: &NextPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_page(1, window, cx);
    }

    pub(super) fn handle_prev_page(
        &mut self,
        _: &PrevPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_page(-1, window, cx);
    }

    pub(super) fn handle_first_page(
        &mut self,
        _: &FirstPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_to_page(0, window, cx);
    }

    pub(super) fn handle_last_page(
        &mut self,
        _: &LastPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_to_page(u32::MAX, window, cx);
    }

    pub(super) fn handle_zoom_in(
        &mut self,
        _: &ZoomIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_zoom(1.18, window, cx);
    }

    pub(super) fn handle_zoom_out(
        &mut self,
        _: &ZoomOut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_zoom(0.85, window, cx);
    }

    pub(super) fn handle_zoom_reset(
        &mut self,
        _: &ZoomReset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_zoom(window, cx);
    }

    pub(super) fn handle_toggle_bookmark(
        &mut self,
        _: &ToggleBookmark,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_bookmark(cx);
    }

    pub(super) fn handle_toggle_bookmarks_panel(
        &mut self,
        _: &ToggleBookmarksPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(SidebarTab::Bookmarks, window, cx);
    }

    pub(super) fn handle_toggle_contents_panel(
        &mut self,
        _: &ToggleContentsPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(SidebarTab::Contents, window, cx);
    }

    pub(super) fn handle_open_file(
        &mut self,
        _: &OpenFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_pdf(window, cx);
    }

    pub(super) fn handle_open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(window, cx);
    }

    pub(super) fn handle_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        self.show_about(window, cx);
    }

    pub(super) fn handle_check_for_updates(
        &mut self,
        _: &CheckForUpdates,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_about(window, cx);
        self.update.update(cx, |update, cx| update.check(cx));
    }

    pub(crate) fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let about = self.update.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let about = about.clone();
            dialog
                .w(px(380.))
                .content(move |content, _, _| content.child(about.clone()))
        });
    }

    pub(super) fn handle_sync_action(
        &mut self,
        _: &SyncNow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_sync(window, cx);
    }

    pub(super) fn handle_back(
        &mut self,
        _: &BackToLibrary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.back_to_library(window, cx);
    }

    pub(super) fn handle_toggle_fullscreen(
        &mut self,
        _: &ToggleFullscreen,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        window.toggle_fullscreen();
    }

    pub(super) fn handle_quit(&mut self, _: &Quit, _window: &mut Window, cx: &mut Context<Self>) {
        cx.quit();
    }
}
