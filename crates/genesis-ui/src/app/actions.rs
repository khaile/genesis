//! Keyboard and menu action handlers.

use super::{
    About, BackToLibrary, CheckForUpdates, CopySelection, ExplainSelection, Find, FirstPage,
    GenesisApp, LastPage, NextPage, OpenFile, OpenSettings, PrevPage, Quit, ScrollDown, ScrollUp,
    SettingsTab, SidebarTab, StatusKind, SyncNow, ToastAction, ToggleBookmark,
    ToggleBookmarksPanel, ToggleContentsPanel, ToggleFullscreen, Undo, ZoomIn, ZoomOut, ZoomReset,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Bounds, Context, TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions, px, size,
};
use rust_i18n::t;

use crate::update::{AboutView, CheckNotice, QuitWhen, UpdateAction, request_quit};

impl GenesisApp {
    pub(super) fn handle_copy_selection(
        &mut self,
        _: &CopySelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_selection(cx);
    }

    pub(super) fn handle_explain_selection(
        &mut self,
        _: &ExplainSelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.explain_selection(cx);
    }

    pub(super) fn handle_undo(&mut self, _: &Undo, _window: &mut Window, cx: &mut Context<Self>) {
        self.undo(cx);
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

    pub(super) fn handle_scroll_up(
        &mut self,
        _: &ScrollUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_page(1.0, window, cx);
    }

    pub(super) fn handle_scroll_down(
        &mut self,
        _: &ScrollDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_page(-1.0, window, cx);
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
        // ⌘, toggles the modal: closing discards unsaved edits, like Esc.
        if self.settings.is_some() {
            self.close_settings(window, cx);
        } else {
            self.open_settings_tab(SettingsTab::Appearance, window, cx);
        }
    }

    pub(super) fn handle_about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        self.show_about(window, cx);
    }

    /// Check for an update and toast the outcome. With automatic updates on,
    /// an available release is downloaded and installed right away.
    pub(super) fn handle_check_for_updates(
        &mut self,
        _: &CheckForUpdates,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = window;
        let auto_install = self.auto_update;
        self.update.update(cx, |update, cx| {
            update.check(CheckNotice::Toast, auto_install, cx)
        });
    }

    /// The button on a toast: continue the update flow, or open a document
    /// whose import finished while the user was somewhere else.
    pub(crate) fn handle_toast_action(
        &mut self,
        action: ToastAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ToastAction::Update(action) => match action {
                UpdateAction::Install => self.update.update(cx, |update, cx| update.install(cx)),
                UpdateAction::Restart => self.update.update(cx, |update, cx| update.restart(cx)),
            },
            ToastAction::OpenDocument(document) => {
                self.dismiss_toast(cx);
                self.open_document(document, window, cx);
            }
        }
    }

    /// Show the About panel in its own small OS window (with the system
    /// close button), focusing the existing one instead of opening another.
    pub(crate) fn show_about(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.about_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let (version, commit) = {
            let update = self.update.read(cx);
            (update.version(), update.commit())
        };
        let about = AboutView::new(version, commit);
        let bounds = Bounds::centered(None, size(px(340.), px(240.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: None,
                appears_transparent: false,
                traffic_light_position: None,
            }),
            // Tiling compositors ignore a plain window's requested size, so
            // on Linux the About window is a dialog, which stays floating.
            kind: if cfg!(target_os = "macos") {
                WindowKind::Normal
            } else {
                WindowKind::Dialog
            },
            focus: true,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        let opened = gpui_kit::open_window(options, cx, move |_window, cx| cx.new(|_| about));
        cx.spawn(async move |this, cx| {
            if let Ok((handle, _view)) = opened.await {
                let _ = this.update(cx, |app, _| app.about_window = Some(handle));
            }
        })
        .detach();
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
        // With the settings modal open, Back (Esc) just closes it, back onto
        // the same reader page — it does not leave the document.
        if self.settings.is_some() {
            self.close_settings(window, cx);
        } else {
            self.back_to_library(window, cx);
        }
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
        match request_quit() {
            QuitWhen::Now => cx.quit(),
            // An update install is running and must not be interrupted: the
            // request is remembered, and the update controller quits as soon
            // as the install ends (successfully or not). Say why the app is
            // not closing yet.
            QuitWhen::AfterInstall => self.show_toast(
                t!("update.finishing_before_quit").into_owned(),
                StatusKind::Info,
                None,
                cx,
            ),
        }
    }
}
