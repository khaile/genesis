//! Sending selected passages to the local model from the reader.

use genesis_core::llm::{CancelToken, LlmConfig};
use genesis_pdf::text_flow::TextFlow;
use genesis_pdf::text_layer::PageRect;
use gpui_kit::{ClipboardItem, Context};
use rust_i18n::t;

use crate::app::llm::ExplainJob;
use crate::app::{ExplainState, ExplainStatus, GenesisApp, ReaderState, StatusKind};
use crate::i18n::plural;
use crate::speech::SpeechEvent;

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
        self.speech.stop();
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

    /// Copy the current explanation's answer to the clipboard.
    pub(crate) fn copy_explanation(&mut self, cx: &mut Context<Self>) {
        let copied = {
            let Some(reader) = self.reader.as_ref() else {
                return;
            };
            let Some(answer) = reader
                .explain
                .as_ref()
                .and_then(|explain| explain.status.answer())
            else {
                return;
            };
            answer.trim().to_string()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        self.set_status(
            plural("status.copied", copied.chars().count()),
            StatusKind::Success,
            cx,
        );
    }

    /// Read the current explanation's answer aloud with the OS speech service.
    pub(crate) fn speak_explanation(&mut self, cx: &mut Context<Self>) {
        let Some(answer) = self
            .reader
            .as_ref()
            .and_then(|reader| reader.explain.as_ref())
            .and_then(|explain| explain.status.answer())
            .map(|answer| answer.trim().to_string())
        else {
            return;
        };
        match self.speech.speak(&answer) {
            Ok(()) => self.set_status(t!("status.speaking"), StatusKind::Info, cx),
            Err(error) => self.set_status(
                t!("status.speak_failed", error = error.to_string()),
                StatusKind::Error,
                cx,
            ),
        }
    }

    /// Drop the explanation card and stop its request.
    pub(crate) fn clear_explanation(&mut self, cx: &mut Context<Self>) {
        if let Some(reader) = self.reader.as_mut() {
            reader.explain = None;
        }
        self.llm.cancel_explanation();
        self.speech.stop();
        cx.notify();
    }

    /// Report a speech command that failed after it started.
    pub(crate) fn handle_speech_event(&mut self, event: SpeechEvent, cx: &mut Context<Self>) {
        match event {
            SpeechEvent::Failed {
                utterance_id,
                error,
            } => {
                if !self.speech.is_current(utterance_id) {
                    return;
                }
                self.set_status(
                    t!("status.speak_failed", error = error),
                    StatusKind::Error,
                    cx,
                );
            }
        }
    }
}

/// The whole page's text in reading order, for the model's context.
fn reader_page_text(reader: &ReaderState) -> String {
    if reader.text.is_empty() {
        return String::new();
    }
    TextFlow::new(&reader.text).text(0, reader.text.len() - 1)
}
