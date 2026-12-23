//! Selection gestures and copying for the reader.

use genesis_core::db::{AnnotationStyle, HighlightChange, HighlightColor};
use genesis_pdf::text_flow::TextFlow;
use gpui_kit::{ClickEvent, ClipboardItem, Context, Window};
use rust_i18n::t;

use super::push_undo;
use crate::app::{GenesisApp, Selection, StatusKind, UndoStep};
use crate::i18n::plural;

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
            plural("status.copied", copied.chars().count()),
            StatusKind::Success,
            cx,
        );
    }

    /// Apply `color` to the selected passage as a filled highlight, or remove
    /// it when that highlight already covers the selection.
    pub(crate) fn toggle_highlight(&mut self, color: HighlightColor, cx: &mut Context<Self>) {
        self.toggle_annotation(color, AnnotationStyle::Highlight, cx);
    }

    /// Underline the selected passage in the last-used color, or remove the
    /// underline when it already covers the selection.
    pub(crate) fn toggle_underline(&mut self, cx: &mut Context<Self>) {
        let color = self
            .reader
            .as_ref()
            .map_or_else(HighlightColor::default, |reader| reader.last_color);
        self.toggle_annotation(color, AnnotationStyle::Underline, cx);
    }

    /// Apply `color` in `style` to the selected passage, or remove the same
    /// annotation when it already covers the selection.
    fn toggle_annotation(
        &mut self,
        color: HighlightColor,
        style: AnnotationStyle,
        cx: &mut Context<Self>,
    ) {
        let Some((document_id, page, start, end, glyphs)) =
            self.reader.as_ref().and_then(|reader| {
                let selection = reader.selection?;
                let (start, end) = selection.range();
                let text = TextFlow::new(&reader.text).text(start, end);
                if text.trim().is_empty() {
                    return None;
                }
                Some((
                    reader.document.id.clone(),
                    reader.page,
                    start,
                    end,
                    reader.text.clone(),
                ))
            })
        else {
            return;
        };
        // Snapshot the database, not the cache: a failed reload can leave the
        // cache behind.
        let before = self.library.highlights(&document_id).unwrap_or_else(|_| {
            self.reader
                .as_ref()
                .map(|reader| reader.highlights.clone())
                .unwrap_or_default()
        });
        let last_color = self
            .reader
            .as_ref()
            .map_or_else(HighlightColor::default, |reader| reader.last_color);
        match self.library.toggle_highlight(
            &document_id,
            page,
            start,
            end,
            color,
            style,
            move |start, end| TextFlow::new(&glyphs).text(start, end),
        ) {
            Ok(change) => {
                if let Some(reader) = self.reader.as_mut() {
                    push_undo(
                        &mut reader.undo,
                        UndoStep::Highlights {
                            highlights: before,
                            last_color,
                        },
                    );
                    reader.last_color = color;
                    reader.selection = None;
                    reader.selecting = false;
                }
                self.reload_highlights();
                let (message, kind) = match change {
                    HighlightChange::Added(_) => {
                        (t!("status.highlight_added"), StatusKind::Success)
                    }
                    HighlightChange::Removed(_) => {
                        (t!("status.highlight_removed"), StatusKind::Info)
                    }
                };
                self.set_status(message, kind, cx);
            }
            Err(error) => self.set_status(
                t!("status.highlight_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            ),
        }
        cx.notify();
    }

    /// Re-read the open document's highlights after a change. On a failed
    /// read the previous list stays, so it is never silently emptied.
    pub(super) fn reload_highlights(&mut self) {
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        if let Ok(highlights) = self.library.highlights(&reader.document.id) {
            reader.highlights = highlights;
        }
    }
}
