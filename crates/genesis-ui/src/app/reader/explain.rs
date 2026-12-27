//! Sending selected passages to the local model from the reader.

use genesis_core::llm::{CancelToken, LlmConfig};
use genesis_pdf::text_flow::TextFlow;
use genesis_pdf::text_layer::PageRect;
use gpui_kit::Context;
use rust_i18n::t;

use crate::app::llm::ExplainJob;
use crate::app::{ExplainState, ExplainStatus, GenesisApp, ReaderState, StatusKind};

impl GenesisApp {
    /// Send the selected passage to the local model and show the answer in a
    /// card next to it.
    pub(crate) fn explain_selection(&mut self, cx: &mut Context<Self>) {
        let Some((text, passage_offset, anchor, page, page_text)) =
            self.reader.as_ref().and_then(|reader| {
                let selection = reader.selection?;
                let (start, end) = selection.range();
                let flow = TextFlow::new(&reader.text);
                let (text, passage_offset) = flow.text_with_offset(start, end);
                if text.trim().is_empty() {
                    return None;
                }
                let glyph = reader.text.get(selection.head)?;
                let page_text = if reader.text.is_empty() {
                    String::new()
                } else {
                    flow.text(0, reader.text.len() - 1)
                };
                Some((text, passage_offset, glyph.rect, reader.page, page_text))
            })
        else {
            return;
        };
        self.start_explanation(text, passage_offset, anchor, page, page_text, cx);
    }

    /// Ask the model again for the passage already in the card.
    pub(crate) fn retry_explanation(&mut self, cx: &mut Context<Self>) {
        let Some((text, passage_offset, anchor, page, page_text)) =
            self.reader.as_ref().and_then(|reader| {
                let explain = reader.explain.as_ref()?;
                Some((
                    explain.text.clone(),
                    explain.passage_offset,
                    explain.anchor,
                    explain.page,
                    reader_page_text(reader),
                ))
            })
        else {
            return;
        };
        self.start_explanation(text, passage_offset, anchor, page, page_text, cx);
    }

    fn start_explanation(
        &mut self,
        text: String,
        passage_offset: usize,
        anchor: PageRect,
        page: u32,
        page_text: String,
        cx: &mut Context<Self>,
    ) {
        let config = LlmConfig::load(&self.prefs).unwrap_or_default();
        if !config.is_configured() {
            self.set_status(t!("reader.explain_not_configured"), StatusKind::Error, cx);
            return;
        }
        let Some(document_title) = self
            .reader
            .as_ref()
            .map(|reader| reader.document.title.clone())
        else {
            return;
        };
        self.explain_sequence += 1;
        let request_id = self.explain_sequence;
        if let Some(reader) = self.reader.as_mut() {
            reader.explain = Some(ExplainState {
                text: text.clone(),
                page,
                passage_offset,
                anchor,
                request_id,
                status: ExplainStatus::Loading,
            });
            // The explanation card replaces the selection popup.
            reader.selection = None;
            reader.selecting = false;
        }

        self.llm.explain(ExplainJob {
            request_id,
            cancel: CancelToken::new(),
            config,
            document_title,
            passage: text,
            passage_offset,
            page_text,
        });
        cx.notify();
    }

    /// Drop the explanation card and stop its request.
    pub(crate) fn clear_explanation(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.explain = None;
        }
        self.llm.cancel_explanation();
        cx.notify();
    }
}

/// The whole page's text in reading order, for the model's context.
fn reader_page_text(reader: &ReaderState) -> String {
    if reader.text.is_empty() {
        return String::new();
    }
    TextFlow::new(&reader.text).text(0, reader.text.len() - 1)
}
