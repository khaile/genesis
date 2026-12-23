//! Background workers for local model requests.
//!
//! Blocking HTTP calls run on dedicated threads so they never occupy GPUI's
//! background executor. Explanations use one worker that runs one job at a
//! time and keeps only the newest queued job, so rapid selections do not build
//! a backlog of stale model requests. Each connection test runs on its own
//! thread so a stale test cannot delay a newer one.

use std::time::{Duration, Instant};
use std::{sync::mpsc, thread};

use genesis_core::llm::{ExplainRequest, LlmConfig, explain_streaming, list_models};
use gpui_kit::Context;
use rust_i18n::t;
use tokio::sync::mpsc as async_mpsc;

use super::{ExplainStatus, GenesisApp, StatusKind};
use crate::i18n::plural;

/// A request to explain a passage with the local model.
pub(crate) struct ExplainJob {
    pub request_id: u64,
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

        let explain_tx = start_latest_worker("genesis-explain", {
            let event_tx = event_tx.clone();
            move |job: ExplainJob| {
                let request_id = job.request_id;
                let delta_tx = event_tx.clone();
                // Coalesce tokens so the card is not re-rendered for every
                // single one: send what accumulated at most every 50 ms.
                let mut pending = String::new();
                let mut last_flush: Option<Instant> = None;
                let result = explain_streaming(
                    &job.config,
                    ExplainRequest {
                        document_title: &job.document_title,
                        passage: &job.passage,
                        passage_offset: job.passage_offset,
                        page_text: &job.page_text,
                    },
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

                let _ = event_tx.send(LlmEvent::Explained { request_id, result });
            }
        });

        (
            Self {
                explain: explain_tx,
                event_tx,
            },
            LlmEvents { rx: event_rx },
        )
    }

    /// Queue an explanation, replacing any older queued explanation.
    pub(crate) fn explain(&self, job: ExplainJob) {
        let _ = self.explain.send(job);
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
/// superseded by a newer one before starting them.
fn start_latest_worker<J, F>(name: &'static str, handle: F) -> mpsc::Sender<J>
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

                match &mut explain.status {
                    ExplainStatus::Done(answer) => answer.push_str(&text),
                    status @ ExplainStatus::Loading => *status = ExplainStatus::Done(text),
                    ExplainStatus::Error(_) => return,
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
                explain.status = match result {
                    Ok(answer) => ExplainStatus::Done(answer),
                    Err(error) => ExplainStatus::Error(error),
                };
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
mod tests {
    use super::lists_model;

    #[test]
    fn a_bare_model_name_matches_ollama_tagged_ids() {
        let models = vec!["llama3.2:latest".to_string(), "qwen2.5:7b".to_string()];
        assert!(lists_model(&models, "llama3.2"));
        assert!(lists_model(&models, "llama3.2:latest"));
        assert!(lists_model(&models, "qwen2.5:7b"));
        assert!(!lists_model(&models, "llama3.3"));
        assert!(!lists_model(&models, "qwen2"));
        assert!(!lists_model(&models, "llama3.2:7b"));
    }
}
