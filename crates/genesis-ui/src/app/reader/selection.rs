//! Selection gestures and copying for the reader.

use genesis_pdf::text_flow::TextFlow;
use gpui_kit::{ClickEvent, ClipboardItem, Context, Window};
use rust_i18n::t;

use crate::app::{GenesisApp, Selection, StatusKind};

impl GenesisApp {
    pub(crate) fn begin_selection(&mut self, index: usize, cx: &mut Context<Self>) {
        // The page registers window-level mouse handlers (see
        // `selectable_page`), which fire on bubble phase even when the
        // settings modal covers the page — occlusion only stops element
        // hit testing. Ignore selection gestures while the modal is up.
        if self.settings.is_some() {
            return;
        }
        if let Some(reader) = self.reader.as_mut() {
            reader.selection = Some(Selection {
                anchor: index,
                head: index,
            });
            reader.selecting = true;
        }
        cx.notify();
    }

    pub(crate) fn extend_selection(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        if let Some(reader) = self.reader.as_mut()
            && reader.selecting
            && let Some(selection) = reader.selection.as_mut()
            && selection.head != index
        {
            selection.head = index;
            cx.notify();
        }
    }

    pub(crate) fn end_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut()
            && reader.selecting
        {
            reader.selecting = false;
            cx.notify();
        }
    }

    pub(crate) fn on_copy_popup_click(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_selection(cx);
        // The popup exists for this selection, so dismiss both together.
        if let Some(reader) = self.reader.as_mut() {
            reader.selection = None;
            reader.selecting = false;
        }
        cx.notify();
    }

    pub(crate) fn on_explain_popup_click(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.explain_selection(cx);
    }

    pub(crate) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let copied = {
            let Some(reader) = self.reader.as_ref() else {
                return;
            };
            let Some(selection) = reader.selection else {
                return;
            };
            let (start, end) = selection.range();
            TextFlow::new(&reader.text).text(start, end)
        };
        if copied.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        self.set_status(
            t!("status.copied", count = copied.chars().count()),
            StatusKind::Success,
            cx,
        );
    }
}
