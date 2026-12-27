//! Background workers for local model requests.
//!
//! Blocking HTTP calls run on dedicated threads so they never occupy GPUI's
//! background executor. Explanations use one worker that runs one job at a
//! time and keeps only the newest queued job, so rapid selections do not build
//! a backlog of stale model requests; a new selection (or a dismissal)
//! cancels the request in flight so the next job starts at once instead of
//! waiting for the old answer to finish. Each connection test runs on its own
//! thread so a stale test cannot delay a newer one.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{sync::mpsc, thread};

use genesis_core::llm::{
    CancelToken, ExplainRequest, LlmConfig, explain_streaming_cancellable, list_models,
};
use gpui_kit::Context;
use rust_i18n::t;
use tokio::sync::mpsc as async_mpsc;

use super::{ExplainStatus, GenesisApp, StatusKind};
use crate::i18n::plural;

/// A request to explain a passage with the local model.
pub(crate) struct ExplainJob {
    pub request_id: u64,
    /// Stops this request when its explanation is dismissed or superseded.
    pub cancel: CancelToken,
    pub config: LlmConfig,
    pub document_title: String,
    pub passage: String,
    pub passage_offset: usize,
    pub page_text: String,
}

/// A request to list the local model server's models.
pub(crate) struct TestJob {
    pub test_id: u64,
    pub config: LlmConfig,
    pub model: String,
}

/// Result of a background model request.
pub(crate) enum LlmEvent {
    /// A piece of the answer, as it streams in.
    ExplainDelta { request_id: u64, text: String },
    Explained {
        request_id: u64,
        result: Result<String, String>,
    },
    Tested {
        test_id: u64,
        model: String,
        result: Result<Vec<String>, String>,
    },
}

/// Handles to the model worker threads.
pub(crate) struct LlmWorker {
    explain: mpsc::Sender<ExplainJob>,
    /// Cancels the newest explanation handed to the worker, whether it is
    /// streaming or still queued behind the one before it.
    explain_cancel: Mutex<Option<CancelToken>>,
    event_tx: async_mpsc::UnboundedSender<LlmEvent>,
}

/// Results from the model worker threads, consumed by an async pump.
pub(crate) struct LlmEvents {
    rx: async_mpsc::UnboundedReceiver<LlmEvent>,
}

impl LlmWorker {
    /// Start the explanation and connection-test workers.
    pub(crate) fn start() -> (Self, LlmEvents) {
        let (event_tx, event_rx) = async_mpsc::unbounded_channel();

        let explain_tx = start_latest_worker(
            "genesis-explain",
            |job: &ExplainJob| job.cancel.is_cancelled(),
            {
                let event_tx = event_tx.clone();
                move |job: ExplainJob| {
                    let request_id = job.request_id;
                    let delta_tx = event_tx.clone();
                    // Coalesce tokens so the card is not re-rendered for every
                    // single one: send what accumulated at most every 50 ms.
                    let mut pending = String::new();
                    let mut last_flush: Option<Instant> = None;
                    let result = explain_streaming_cancellable(
                        &job.config,
                        ExplainRequest {
                            document_title: &job.document_title,
                            passage: &job.passage,
                            passage_offset: job.passage_offset,
                            page_text: &job.page_text,
                        },
                        &job.cancel,
                        &mut |delta| {
                            pending.push_str(delta);
                            let due = last_flush
                                .is_none_or(|last| last.elapsed() >= Duration::from_millis(50));

                            if due {
                                last_flush = Some(Instant::now());
                                let _ = delta_tx.send(LlmEvent::ExplainDelta {
                                    request_id,
                                    text: std::mem::take(&mut pending),
                                });
                            }
                        },
                    )
                    .map_err(|error| format!("{error:#}"));

                    // Flush tokens still held for coalescing before the
                    // terminal event: when the stream failed they are the only
                    // copy of that tail, and on success the final answer
                    // replaces them.
                    if !pending.is_empty() {
                        let _ = event_tx.send(LlmEvent::ExplainDelta {
                            request_id,
                            text: std::mem::take(&mut pending),
                        });
                    }

                    let _ = event_tx.send(LlmEvent::Explained { request_id, result });
                }
            },
        );

        (
            Self {
                explain: explain_tx,
                explain_cancel: Mutex::new(None),
                event_tx,
            },
            LlmEvents { rx: event_rx },
        )
    }

    /// Queue an explanation, cancelling the one still streaming and replacing
    /// any older queued explanation.
    pub(crate) fn explain(&self, job: ExplainJob) {
        let previous = self.lock_explain_cancel().replace(job.cancel.clone());
        if let Some(previous) = previous {
            previous.cancel();
        }
        let _ = self.explain.send(job);
    }

    /// Stop the newest explanation, whether it is streaming or still queued.
    /// Called when the explanation card is dismissed.
    pub(crate) fn cancel_explanation(&self) {
        let cancel = self.lock_explain_cancel().take();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    fn lock_explain_cancel(&self) -> MutexGuard<'_, Option<CancelToken>> {
        // The lock is only held for a quick swap, so it cannot be poisoned in
        // practice; recover the state rather than panicking in the UI.
        self.explain_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Run a connection test without blocking newer tests on older ones.
    pub(crate) fn test_connection(&self, job: TestJob) {
        let event_tx = self.event_tx.clone();
        thread::Builder::new()
            .name("genesis-llm-test".to_string())
            .spawn(move || {
                let result = list_models(&job.config).map_err(|error| format!("{error:#}"));
                let _ = event_tx.send(LlmEvent::Tested {
                    test_id: job.test_id,
                    model: job.model,
                    result,
                });
            })
            .expect("failed to spawn LLM connection test thread");
    }
}

impl LlmEvents {
    /// Wait for the next result from a model worker.
    pub(crate) async fn next(&mut self) -> Option<LlmEvent> {
        self.rx.recv().await
    }
}

/// Start a thread that handles one job at a time and drops queued jobs
/// superseded by a newer one before starting them. A job the `cancelled`
/// check reports dead is skipped outright: it was dismissed while waiting.
fn start_latest_worker<J, F>(
    name: &'static str,
    cancelled: impl Fn(&J) -> bool + Send + 'static,
    handle: F,
) -> mpsc::Sender<J>
where
    J: Send + 'static,
    F: Fn(J) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<J>();
    thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            while let Ok(mut job) = rx.recv() {
                // While the previous job ran, newer ones may have queued up.
                // Only the last one is still relevant.
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                if cancelled(&job) {
                    continue;
                }
                handle(job);
            }
        })
        .expect("failed to spawn LLM worker thread");
    tx
}

/// Whether the server's `models` list contains the configured `model`.
///
/// Servers such as Ollama advertise tag-qualified IDs (`llama3.2:latest`)
/// while accepting the bare name as shorthand for the default tag.
fn lists_model(models: &[String], model: &str) -> bool {
    let model = model.trim();
    models.iter().any(|id| {
        id == model
            || id
                .strip_prefix(model)
                .is_some_and(|suffix| suffix.starts_with(':'))
    })
}

impl GenesisApp {
    /// Apply a model worker's result to whichever request is still live.
    pub(super) fn handle_llm_event(&mut self, event: LlmEvent, cx: &mut Context<Self>) {
        match event {
            LlmEvent::ExplainDelta { request_id, text } => {
                let Some(explain) = self
                    .reader
                    .as_mut()
                    .and_then(|reader| reader.explain.as_mut())
                    .filter(|explain| explain.request_id == request_id)
                else {
                    return;
                };

                if !explain.status.push_delta(text) {
                    return;
                }

                cx.notify();
            }

            LlmEvent::Explained { request_id, result } => {
                let Some(explain) = self
                    .reader
                    .as_mut()
                    .and_then(|reader| reader.explain.as_mut())
                    .filter(|explain| explain.request_id == request_id)
                else {
                    return;
                };
                match result {
                    Ok(answer) => explain.status = ExplainStatus::Done(answer),
                    Err(error) => explain.status.fail(error),
                }
                cx.notify();
            }

            LlmEvent::Tested {
                test_id,
                model,
                result,
            } => {
                let accepted = self.settings.as_mut().is_some_and(|settings| {
                    let current = settings.llm_testing && settings.llm_test_id == test_id;
                    if current {
                        settings.llm_testing = false;
                    }
                    current
                });

                if !accepted {
                    return;
                }

                match result {
                    Ok(models) => {
                        if !model.is_empty() && !lists_model(&models, &model) {
                            self.set_status(
                                t!("status.llm_model_missing", model = model),
                                StatusKind::Error,
                                cx,
                            );
                        } else {
                            self.set_status(
                                plural("status.llm_connected", models.len()),
                                StatusKind::Success,
                                cx,
                            );
                        }
                    }
                    Err(error) => self.set_status(
                        t!("status.llm_test_failed", error = error),
                        StatusKind::Error,
                        cx,
                    ),
                }

                cx.notify();
            }
        }
    }
}

#[cfg(test)]
mod tests;
