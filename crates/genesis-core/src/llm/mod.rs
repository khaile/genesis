//! Explaining a selected passage with a local LLM.
//!
//! The app talks to any OpenAI-compatible chat endpoint, which covers the
//! usual local servers: Ollama (`http://localhost:11434/v1`), LM Studio
//! (`http://localhost:1234/v1`), llama.cpp (`http://localhost:9931/v1`) and
//! vLLM. Nothing leaves the machine except the request to that endpoint.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::{
    brand,
    preferences::{PreferenceWriter, Preferences},
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

mod constants;
use constants::*;

/// How much a reasoning model thinks before answering, sent as the
/// OpenAI-compatible `reasoning_effort` parameter. Only sent when thinking
/// is enabled; the stored choice is remembered either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReasoningEffort {
    /// A brief pass before answering: fastest, shallowest.
    Low,
    /// The default. Moderate reasoning at a moderate wait.
    #[default]
    Medium,
    /// Most analysis and drafting, at the longest wait.
    High,
}

impl ReasoningEffort {
    /// The wire value for the `reasoning_effort` parameter.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Parse a stored or wire value; anything unrecognized is the default.
    #[must_use]
    pub fn from_wire(value: &str) -> Self {
        match value.trim() {
            "low" => Self::Low,
            "high" => Self::High,
            _ => Self::Medium,
        }
    }
}

/// Whether (and how much) a reasoning model thinks before answering.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelReasoningSettings {
    /// Let a reasoning model think before answering (`enable_thinking`).
    /// Off by default, so a short explanation does not wait minutes on
    /// hidden reasoning.
    pub enabled: bool,
    /// How much to reason when enabled. Ignored (not sent) while disabled.
    pub effort: ReasoningEffort,
}

/// Sampling parameters for the model. Each is optional: `None` omits the
/// parameter from the request entirely.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelAdvancedSettings {
    /// Sampling temperature. `None` leaves the server default — some
    /// servers reject the field outright.
    pub temperature: Option<f32>,
    /// Nucleus sampling share.
    pub top_p: Option<f32>,
    /// Top-k sampling limit.
    pub top_k: Option<u32>,
    /// Presence penalty.
    pub presence_penalty: Option<f32>,
    /// Repetition penalty (1.0 is neutral).
    pub repetition_penalty: Option<f32>,
}

impl Default for ModelAdvancedSettings {
    fn default() -> Self {
        Self {
            temperature: None,
            top_p: Some(DEFAULT_TOP_P),
            top_k: Some(DEFAULT_TOP_K),
            presence_penalty: Some(DEFAULT_PRESENCE_PENALTY),
            repetition_penalty: Some(DEFAULT_REPETITION_PENALTY),
        }
    }
}

/// Connection settings for the local model server.
#[derive(Clone, Debug, PartialEq)]
pub struct LlmConfig {
    /// OpenAI-compatible base URL, for example `http://localhost:11434/v1`.
    pub endpoint: String,
    /// Model name the server knows, for example `llama3.2`.
    pub model: String,
    /// Optional bearer token, for servers that ask for one.
    pub api_key: String,
    /// Whether (and how much) the model thinks before answering.
    pub reasoning_settings: ModelReasoningSettings,
    /// Sampling parameters.
    pub advanced_settings: ModelAdvancedSettings,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_string(),
            model: String::new(),
            api_key: String::new(),
            reasoning_settings: ModelReasoningSettings::default(),
            advanced_settings: ModelAdvancedSettings::default(),
        }
    }
}

impl LlmConfig {
    /// Read the stored configuration.
    pub fn load(prefs: &Preferences) -> Result<Self> {
        Ok(Self {
            endpoint: prefs
                .get(KEY_ENDPOINT)?
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string()),
            model: prefs.get(KEY_MODEL)?.unwrap_or_default(),
            api_key: prefs.get(KEY_API_KEY)?.unwrap_or_default(),
            reasoning_settings: ModelReasoningSettings {
                enabled: prefs
                    .get(KEY_ENABLE_THINKING)?
                    .is_some_and(|value| value == "true"),
                effort: prefs
                    .get(KEY_REASONING_EFFORT)?
                    .map_or_else(ReasoningEffort::default, |value| {
                        ReasoningEffort::from_wire(&value)
                    }),
            },
            advanced_settings: ModelAdvancedSettings {
                temperature: stored_f32(prefs, KEY_TEMPERATURE, None)?,
                top_p: stored_f32(prefs, KEY_TOP_P, Some(DEFAULT_TOP_P))?,
                top_k: stored_u32(prefs, KEY_TOP_K, Some(DEFAULT_TOP_K))?,
                presence_penalty: stored_f32(
                    prefs,
                    KEY_PRESENCE_PENALTY,
                    Some(DEFAULT_PRESENCE_PENALTY),
                )?,
                repetition_penalty: stored_f32(
                    prefs,
                    KEY_REPETITION_PENALTY,
                    Some(DEFAULT_REPETITION_PENALTY),
                )?,
            },
        })
    }

    /// Persist this configuration.
    ///
    /// `prefs` may be a live store or an atomic batch from
    /// [`Preferences::write_batch`]; with a batch, the writes become visible
    /// only when the surrounding save commits.
    pub fn save(&self, prefs: &impl PreferenceWriter) -> Result<()> {
        prefs.set(KEY_ENDPOINT, self.endpoint.trim())?;
        prefs.set(KEY_MODEL, self.model.trim())?;
        prefs.set(KEY_API_KEY, self.api_key.trim())?;
        prefs.set(
            KEY_ENABLE_THINKING,
            if self.reasoning_settings.enabled {
                "true"
            } else {
                "false"
            },
        )?;
        prefs.set(
            KEY_REASONING_EFFORT,
            self.reasoning_settings.effort.as_str(),
        )?;
        let advanced = &self.advanced_settings;
        store_f32(prefs, KEY_TEMPERATURE, advanced.temperature)?;
        store_f32(prefs, KEY_TOP_P, advanced.top_p)?;
        store_u32(prefs, KEY_TOP_K, advanced.top_k)?;
        store_f32(prefs, KEY_PRESENCE_PENALTY, advanced.presence_penalty)?;
        store_f32(prefs, KEY_REPETITION_PENALTY, advanced.repetition_penalty)?;
        Ok(())
    }

    /// The chat-completions URL for this endpoint.
    #[must_use]
    pub fn chat_url(&self) -> String {
        format!(
            "{}/chat/completions",
            self.endpoint.trim().trim_end_matches('/')
        )
    }

    /// The model-catalog URL for this endpoint.
    #[must_use]
    pub fn models_url(&self) -> String {
        format!("{}/models", self.endpoint.trim().trim_end_matches('/'))
    }

    /// Whether an endpoint and a model are both set.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        !self.endpoint.trim().is_empty() && !self.model.trim().is_empty()
    }

    fn validate(&self) -> Result<()> {
        self.validate_endpoint()?;
        if self.model.trim().is_empty() {
            bail!("the model name is not set");
        }
        Ok(())
    }

    fn validate_endpoint(&self) -> Result<()> {
        if self.endpoint.trim().is_empty() {
            bail!("the model endpoint is not set");
        }
        Ok(())
    }
}

/// Read an optional sampling value. A missing key means never set (use
/// `default`), an empty value means cleared by the user (omit the parameter),
/// and an unparsable stored value falls back to `default` rather than
/// failing the whole configuration.
fn stored_f32(prefs: &Preferences, key: &str, default: Option<f32>) -> Result<Option<f32>> {
    Ok(match prefs.get(key)? {
        None => default,
        Some(value) if value.trim().is_empty() => None,
        Some(value) => value.trim().parse().ok().or(default),
    })
}

/// Read an optional top-k value; see [`stored_f32`].
fn stored_u32(prefs: &Preferences, key: &str, default: Option<u32>) -> Result<Option<u32>> {
    Ok(match prefs.get(key)? {
        None => default,
        Some(value) if value.trim().is_empty() => None,
        Some(value) => value.trim().parse().ok().or(default),
    })
}

/// Store an optional sampling value; `None` is stored empty (see [`stored_f32`]).
fn store_f32(prefs: &impl PreferenceWriter, key: &str, value: Option<f32>) -> Result<()> {
    prefs.set(
        key,
        &value.map_or_else(String::new, |value| value.to_string()),
    )
}

/// Store an optional top-k value; see [`store_f32`].
fn store_u32(prefs: &impl PreferenceWriter, key: &str, value: Option<u32>) -> Result<()> {
    prefs.set(
        key,
        &value.map_or_else(String::new, |value| value.to_string()),
    )
}

#[derive(Serialize)]
struct ChatTemplateKwargs {
    /// Whether a reasoning model (such as Qwen3.5) thinks before answering.
    /// Off by default, so a short explanation does not wait minutes on
    /// hidden reasoning.
    enable_thinking: bool,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    stream: bool,
    /// Passed through to the chat template. Some engines only read
    /// `enable_thinking` from here, and need it to turn thinking off as well
    /// as on. A server that does not know the parameter is retried without it.
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_template_kwargs: Option<ChatTemplateKwargs>,
    /// Sampling temperature, when the user set one. Omitted otherwise:
    /// some servers reject the field, and the rest apply their own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    /// Nucleus sampling: keep the most likely tokens until this share of the
    /// probability mass is covered, trimming the unlikely tail.
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    /// Top-k sampling: consider only this many of the most likely tokens at
    /// each step.
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    /// Penalize tokens already used, so the answer moves on instead of
    /// restating the same point.
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    /// Penalty for repeating a token; 1.0 is neutral.
    #[serde(skip_serializing_if = "Option::is_none")]
    repetition_penalty: Option<f32>,
    /// How much a reasoning model thinks before answering. Only sent when
    /// thinking is enabled; otherwise omitted entirely.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatReply,
}

#[derive(Deserialize)]
struct ChatReply {
    content: String,
}

/// One streamed chunk of a chat reply.
#[derive(Deserialize)]
struct ChatStreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    /// Some OpenAI-compatible servers put request failures in an SSE data
    /// event instead of closing the connection with an HTTP error.
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
    /// A `length` finish reason means the server stopped before completing
    /// the requested answer, even when it follows with the `[DONE]` marker.
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct StreamDelta {
    /// The new text, absent on chunks that only carry metadata.
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

/// Ask the server which models it offers. This is the cheap connection test:
/// it proves the endpoint is reachable and the credentials (if any) work,
/// without loading a model.
///
/// Blocks for the duration of the request; run it off the UI thread.
pub fn list_models(config: &LlmConfig) -> Result<Vec<String>> {
    list_models_with_timeouts(config, RequestTimeouts::default())
}

fn list_models_with_timeouts(config: &LlmConfig, timeouts: RequestTimeouts) -> Result<Vec<String>> {
    config.validate_endpoint()?;
    let mut call = agent()
        .get(&config.models_url())
        .config()
        // Non-streaming requests keep an overall deadline.
        .timeout_global(Some(timeouts.global))
        .build();
    if !config.api_key.trim().is_empty() {
        call = call.header("Authorization", format!("Bearer {}", config.api_key.trim()));
    }

    let mut response = call.call().map_err(http_error)?;
    ensure_success(&mut response)?;
    let reply: ModelsResponse = response
        .body_mut()
        .read_json()
        .map_err(|error| anyhow!("could not read the model list: {error}"))?;

    Ok(reply.data.into_iter().map(|model| model.id).collect())
}

/// Stops an in-flight explanation.
///
/// Hand one clone to [`explain_streaming_cancellable`] and keep another to
/// call [`cancel`](Self::cancel) from the UI. The request stops at once —
/// even while it is blocked waiting for the model's first token — because
/// its connection is shut down to wake the blocked read. Cancellation is
/// one-way and shared between clones.
#[derive(Clone, Default)]
pub struct CancelToken {
    state: Arc<CancelState>,
}

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    /// The agent serving the attached request, while one is in flight. Its
    /// connections are shut down to wake a blocked read when cancelled.
    agent: Mutex<Option<ureq::Agent>>,
}

impl CancelToken {
    /// A token that has not been cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stop the attached request. Safe to call from any thread, any number of
    /// times; does nothing once the request finished or was already cancelled.
    pub fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::SeqCst);
        let agent = self.lock_agent().take();
        if let Some(agent) = agent {
            agent.shutdown();
        }
    }

    /// Whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    fn lock_agent(&self) -> MutexGuard<'_, Option<ureq::Agent>> {
        // The lock is only held to swap the agent in and out, so it cannot be
        // poisoned in practice; recover the slot rather than panicking inside
        // a cancellation path.
        self.state
            .agent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Point the token at the agent serving a request attempt, so a later
    /// [`cancel`](Self::cancel) shuts its connection down. Returns `None` when
    /// the token was already cancelled — the agent is shut down at once, so
    /// the attempt cannot reach the network.
    fn attach(&self, agent: &ureq::Agent) -> Option<Attachment<'_>> {
        let mut slot = self.lock_agent();
        if self.is_cancelled() {
            drop(slot);
            agent.clone().shutdown();
            return None;
        }
        *slot = Some(agent.clone());
        Some(Attachment(self))
    }

    /// Forget the attached attempt's agent: it finished (or failed) on its own.
    fn detach(&self) {
        let _ = self.lock_agent().take();
    }
}

/// Ties a request attempt's connection to its [`CancelToken`]; detaches on
/// drop so a finished request is no longer shut down by a late cancel.
struct Attachment<'a>(&'a CancelToken);

impl Drop for Attachment<'_> {
    fn drop(&mut self) {
        self.0.detach();
    }
}

/// The error a cancelled explanation returns.
fn explanation_cancelled() -> anyhow::Error {
    anyhow!("the explanation was cancelled")
}

/// A passage to explain, with the page it was selected from.
pub struct ExplainRequest<'a> {
    /// Title of the document the passage comes from.
    pub document_title: &'a str,
    /// The selected text.
    pub passage: &'a str,
    /// Character offset of the passage in `page_text`, used to choose the
    /// selected occurrence when the passage repeats on the page.
    pub passage_offset: usize,
    /// Text of the page the passage was selected on, for context.
    pub page_text: &'a str,
}

/// Ask the local model to explain the selected passage, using the rest of its
/// page as context. Blocks for the duration of the request; run it off the UI
/// thread.
pub fn explain(config: &LlmConfig, request: ExplainRequest<'_>) -> Result<String> {
    explain_streaming(config, request, &mut |_| {})
}

/// Like [`explain`], but hands each piece of the answer to `on_delta` as it
/// arrives.
pub fn explain_streaming(
    config: &LlmConfig,
    request: ExplainRequest<'_>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    explain_streaming_with_timeouts(
        config,
        request,
        &CancelToken::new(),
        on_delta,
        RequestTimeouts::default(),
    )
}

/// Like [`explain_streaming`], but stops promptly when `cancel` is triggered.
///
/// Cancelling shuts the request's connection down, so a stream blocked on the
/// network — waiting for the first token or for the next one — ends at once
/// instead of running to completion or the idle timeout. A cancelled call
/// returns an error; `on_delta` may already have received the pieces that
/// arrived before the cancellation took effect.
pub fn explain_streaming_cancellable(
    config: &LlmConfig,
    request: ExplainRequest<'_>,
    cancel: &CancelToken,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    explain_streaming_with_timeouts(
        config,
        request,
        cancel,
        on_delta,
        RequestTimeouts::default(),
    )
}

/// [`explain_streaming`] with explicit timeouts, so tests can exercise long
/// and stalled streams in seconds instead of minutes.
///
/// `timeouts.global` is deliberately unused on this path: a stream has no
/// overall deadline, only the idle [`RequestTimeouts::stream_idle`] timeout.
fn explain_streaming_with_timeouts(
    config: &LlmConfig,
    request: ExplainRequest<'_>,
    cancel: &CancelToken,
    on_delta: &mut dyn FnMut(&str),
    timeouts: RequestTimeouts,
) -> Result<String> {
    if cancel.is_cancelled() {
        return Err(explanation_cancelled());
    }
    config.validate()?;
    let selected = request.passage.trim();
    let passage = truncate(selected, MAX_PASSAGE_CHARS);
    if passage.is_empty() {
        bail!("nothing is selected");
    }

    let page = page_window(
        request.page_text,
        selected,
        request.passage_offset,
        MAX_PAGE_CHARS,
    );

    let mut prompt = String::new();
    if !request.document_title.trim().is_empty() {
        prompt.push_str(&format!("Document: {}\n\n", request.document_title.trim()));
    }

    if !page.trim().is_empty() {
        prompt.push_str(&format!("Context from the current page:\n\n{page}\n\n"));
    }

    prompt.push_str(&format!("Selected passage:\n\n{passage}"));

    let mut request = ChatRequest {
        model: config.model.trim(),
        messages: vec![
            ChatMessage {
                role: "system",
                content: SYSTEM_PROMPT,
            },
            ChatMessage {
                role: "user",
                content: &prompt,
            },
        ],
        stream: true,
        // Always sent, on or off: some engines think by default and only
        // this flag turns that off.
        chat_template_kwargs: Some(ChatTemplateKwargs {
            enable_thinking: config.reasoning_settings.enabled,
        }),
        temperature: config.advanced_settings.temperature,
        top_p: config.advanced_settings.top_p,
        top_k: config.advanced_settings.top_k,
        presence_penalty: config.advanced_settings.presence_penalty,
        repetition_penalty: config.advanced_settings.repetition_penalty,
        reasoning_effort: config
            .reasoning_settings
            .enabled
            .then(|| config.reasoning_settings.effort.as_str()),
    };
    let answer = post_chat(config, &mut request, cancel, on_delta, timeouts)?;

    let answer = normalize_answer(&answer);
    if answer.is_empty() {
        bail!("the model returned an empty answer");
    }

    Ok(answer)
}

/// Tidy the model's answer so every explanation renders the same way:
/// trimmed, trailing spaces dropped, and runs of blank lines collapsed to one.
fn normalize_answer(answer: &str) -> String {
    let answer = strip_leading_thinking(answer);
    let mut out = String::with_capacity(answer.len());
    let mut blank = false;
    for line in answer.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            if blank {
                continue;
            }
            blank = true;
        } else {
            blank = false;
            out.push_str(line);
        }
        out.push('\n');
    }
    out.trim().to_string()
}

/// Drop a leading `<think>…</think>` block, repeatedly. With thinking
/// enabled, servers such as llama.cpp stream the reasoning inline in the
/// content; the card shows the answer, not the deliberation. A think block
/// that never closes (or text merely mentioning the tags mid-answer) is
/// left untouched.
fn strip_leading_thinking(answer: &str) -> &str {
    let mut rest = answer.trim_start();
    loop {
        let Some(inner) = rest.strip_prefix("<think>") else {
            return rest;
        };
        match inner.find("</think>") {
            Some(end) => rest = inner[end + "</think>".len()..].trim_start(),
            None => return rest,
        }
    }
}

/// Timeouts for model requests.
///
/// Production uses [`Default`]; tests shrink both values so timeout behaviour
/// can be exercised in a few seconds.
#[derive(Clone, Copy, Debug)]
struct RequestTimeouts {
    /// Overall deadline for a whole non-streaming request. Streaming requests
    /// deliberately ignore it: a stream is bounded by silence, not elapsed
    /// time (see [`STREAM_IDLE_TIMEOUT`]).
    global: Duration,
    /// Longest silence tolerated on a streamed reply before it counts as
    /// stalled. The clock restarts on every chunk, so it bounds inactivity
    /// only, never the total length of the answer.
    stream_idle: Duration,
}

impl Default for RequestTimeouts {
    fn default() -> Self {
        Self {
            global: REQUEST_TIMEOUT,
            stream_idle: STREAM_IDLE_TIMEOUT,
        }
    }
}

/// The HTTP agent shared by every model request.
///
/// No deadline is set here: each request opts into the timeout that fits it —
/// an overall budget for non-streaming calls, an idle per-read timeout for
/// streams — so no global deadline can leak into a streaming reply.
fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .user_agent(format!(
            "{}/{}",
            brand::DISPLAY_NAME,
            env!("CARGO_PKG_VERSION")
        ))
        // Read the error body ourselves, so a rejected request reports what
        // the server objected to (for example SubQ's `unsupported_value`).
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(5)))
        .build();

    ureq::Agent::new_with_config(config)
}

/// Turn a non-2xx response into an error carrying the server's own message.
fn ensure_success(response: &mut ureq::http::Response<ureq::Body>) -> Result<()> {
    if response.status().is_success() {
        return Ok(());
    }
    let code = response.status().as_u16();
    let detail = response.body_mut().read_to_string().unwrap_or_default();
    Err(status_error(code, detail.trim()))
}

/// A non-2xx answer as an error carrying the server's own message.
fn status_error(code: u16, detail: &str) -> anyhow::Error {
    let hint = match code {
        401 | 403 => " (check the API key)",
        404 => " (check the endpoint and model name)",
        _ => "",
    };
    if detail.is_empty() {
        anyhow!("the model server answered HTTP {code}{hint}")
    } else {
        anyhow!("the model server answered HTTP {code}{hint}: {detail}")
    }
}

/// The optional parameters a retry can drop, in the order they are searched
/// for in an error message that does not name the parameter in a field.
const RETRYABLE_PARAMS: &[&str] = &[
    "temperature",
    "top_p",
    "top_k",
    "presence_penalty",
    "repetition_penalty",
    "reasoning_effort",
    "chat_template_kwargs",
];

/// The optional parameter a server rejected as unknown, from its error body.
///
/// OpenAI-compatible servers name it in `error.param` or in the message
/// (`unknown parameter \`top_k\``); only rejections about the parameter itself
/// count, not ones about a value it does not support.
fn unknown_param(detail: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(detail).ok()?;
    let error = body.get("error")?;
    let message = error.get("message")?.as_str()?.to_lowercase();
    let unknown = message.contains("unknown parameter")
        || message.contains("unrecognized")
        || message.contains("unexpected keyword")
        || message.contains("extra fields");
    if !unknown {
        return None;
    }
    if let Some(param) = error.get("param").and_then(|param| param.as_str()) {
        return Some(param.to_string());
    }
    RETRYABLE_PARAMS
        .iter()
        .find(|param| message.contains(**param))
        .map(|param| (*param).to_string())
}

impl ChatRequest<'_> {
    /// Remove the optional parameter a server objected to. Returns whether
    /// anything was removed; each parameter drops at most once, so a retry
    /// loop always ends.
    fn drop_param(&mut self, param: &str) -> bool {
        match param {
            "temperature" => self.temperature.take().is_some(),
            "top_p" => self.top_p.take().is_some(),
            "top_k" => self.top_k.take().is_some(),
            "presence_penalty" => self.presence_penalty.take().is_some(),
            "repetition_penalty" => self.repetition_penalty.take().is_some(),
            "reasoning_effort" => self.reasoning_effort.take().is_some(),
            "chat_template_kwargs" => self.chat_template_kwargs.take().is_some(),
            _ => false,
        }
    }
}

/// Post one chat request and return the whole answer.
///
/// A `text/event-stream` reply is read as server-sent events and handed to
/// `on_delta` piece by piece; any other reply is read as one JSON body.
///
/// A server that rejects an optional parameter it does not know (a strict
/// OpenAI-compatible API, say) gets one retry per rejected parameter, without
/// it, so llama.cpp-only knobs never break a plain server.
///
/// Triggering `cancel` shuts the attempt's connection down, which wakes a read
/// blocked on the network at once; the call then returns an error.
fn post_chat(
    config: &LlmConfig,
    request: &mut ChatRequest<'_>,
    cancel: &CancelToken,
    on_delta: &mut dyn FnMut(&str),
    timeouts: RequestTimeouts,
) -> Result<String> {
    loop {
        if cancel.is_cancelled() {
            return Err(explanation_cancelled());
        }
        let agent = agent();
        // From here on a cancel shuts this connection down, so a request
        // blocked waiting for the reply ends instead of running to completion.
        let Some(_attachment) = cancel.attach(&agent) else {
            return Err(explanation_cancelled());
        };
        let mut call = agent
            .post(&config.chat_url())
            .config()
            // A streamed answer may legitimately run for many minutes — a
            // long answer on slow hardware, or a reasoning model — as long as
            // the model keeps sending tokens. There is deliberately no
            // overall deadline here: `timeout_per_read` is an idle timeout
            // that ureq restarts on every transport read, so each chunk
            // received resets the clock and only a model silent for
            // `stream_idle` is treated as stalled.
            .timeout_global(None)
            .timeout_per_read(Some(timeouts.stream_idle))
            .build();
        if !config.api_key.trim().is_empty() {
            call = call.header("Authorization", format!("Bearer {}", config.api_key.trim()));
        }
        let mut response = call.send_json(&*request).map_err(|error| {
            if cancel.is_cancelled() {
                explanation_cancelled()
            } else {
                stream_start_error(error)
            }
        })?;
        if !response.status().is_success() {
            let code = response.status().as_u16();
            let detail = response.body_mut().read_to_string().unwrap_or_default();
            if let Some(param) = unknown_param(&detail)
                && request.drop_param(&param)
            {
                tracing::debug!(param, "retrying without an unsupported parameter");
                continue;
            }
            return Err(status_error(code, detail.trim()));
        }

        let streams = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        if streams {
            let reader = std::io::BufReader::new(response.body_mut().as_reader());
            return read_event_stream(reader, on_delta, cancel);
        }

        let reply: ChatResponse = response.body_mut().read_json().map_err(|error| {
            if cancel.is_cancelled() {
                explanation_cancelled()
            } else {
                anyhow!("could not read the model's reply: {error}")
            }
        })?;
        return Ok(reply
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .unwrap_or_default());
    }
}

/// Read a server-sent-event chat stream into one answer, handing each new
/// piece of text to `on_delta`.
fn read_event_stream(
    mut reader: impl std::io::BufRead,
    on_delta: &mut dyn FnMut(&str),
    cancel: &CancelToken,
) -> Result<String> {
    let mut answer = String::new();
    let mut completed = false;
    // The `data:` fields of the event being assembled. The SSE format allows
    // an event to span several lines, joined with newlines.
    let mut data = String::new();
    let mut line = String::new();
    loop {
        if cancel.is_cancelled() {
            return Err(explanation_cancelled());
        }
        line.clear();
        let read = reader.read_line(&mut line).map_err(|error| {
            if cancel.is_cancelled() {
                explanation_cancelled()
            } else {
                stream_read_error(error)
            }
        })?;
        let at_end = read == 0;
        let text = line.trim_end_matches(['\r', '\n']);
        // A blank line (or the end of the body) dispatches the event.
        if at_end || text.is_empty() {
            if !data.is_empty() {
                let event = std::mem::take(&mut data);
                if event.trim() == "[DONE]" {
                    completed = true;
                    break;
                }
                let chunk: ChatStreamChunk = serde_json::from_str(&event)
                    .map_err(|error| anyhow!("could not read the model's reply: {error}"))?;
                if let Some(error) = chunk.error {
                    let message = error
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| error.as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| error.to_string());
                    bail!("the model server returned a streaming error: {message}");
                }
                for choice in chunk.choices {
                    if let Some(content) =
                        choice.delta.content.filter(|content| !content.is_empty())
                    {
                        answer.push_str(&content);
                        on_delta(&content);
                    }
                    if choice.finish_reason.as_deref() == Some("length") {
                        bail!("the model's reply was cut off because it reached the token limit");
                    }
                }
            }
            if at_end {
                break;
            }
            continue;
        }
        if let Some(rest) = text.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
        // Other fields (`event:`, `id:`, `retry:`) and `:` comments carry
        // nothing a chat chunk needs.
    }
    if cancel.is_cancelled() {
        return Err(explanation_cancelled());
    }
    if !completed {
        bail!("the model's reply was cut off before the stream finished ([DONE] was missing)");
    }
    Ok(answer)
}

/// Explain a failure while reading the event stream.
///
/// There is no overall deadline on the streaming path, only the idle
/// per-read timeout, so a per-read timeout from `read_line` can only mean
/// the model stopped sending tokens. Name the stall instead of leaving a
/// generic `timeout: per read` transport error.
fn stream_read_error(error: std::io::Error) -> anyhow::Error {
    let timed_out = error.kind() == std::io::ErrorKind::TimedOut
        || matches!(
            error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ureq::Error>()),
            Some(ureq::Error::Timeout(ureq::Timeout::PerRead))
        );
    if timed_out {
        anyhow!("the model stopped responding: the stream stalled while waiting for the next token")
    } else {
        anyhow!("could not read the model's reply: {error}")
    }
}

/// A failure while sending the streaming request or waiting for its reply to
/// start. A per-read timeout here means the model never began replying.
fn stream_start_error(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::Timeout(ureq::Timeout::PerRead) => {
            anyhow!("the model stopped responding: the stream stalled before any reply arrived")
        }
        other => http_error(other),
    }
}

fn http_error(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::StatusCode(code) => {
            let hint = match code {
                401 | 403 => " (check the API key)",
                404 => " (check the endpoint and model name)",
                _ => "",
            };
            anyhow!("the model server answered HTTP {code}{hint}")
        }
        other => anyhow!("could not reach the model server: {other}"),
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

/// Keep at most `max_chars` of `page`, centered on the selected occurrence of
/// `passage` when it appears there, so truncating a long page does not cut
/// away the context around the selection.
fn page_window(page: &str, passage: &str, passage_offset: usize, max_chars: usize) -> String {
    let total = page.chars().count();
    if total <= max_chars {
        return page.to_string();
    }
    let Some(offset) = (!passage.is_empty())
        .then(|| nearest_occurrence(page, passage, passage_offset))
        .flatten()
    else {
        return truncate(page, max_chars);
    };
    let before = page[..offset].chars().count();
    let selected = passage.chars().count();
    if selected >= max_chars {
        return truncate(passage, max_chars);
    }
    let start = before
        .saturating_sub((max_chars - selected) / 2)
        .min(total - max_chars);
    let mut window: String = page.chars().skip(start).take(max_chars).collect();
    if start > 0 {
        window.insert_str(0, "…\n");
    }
    if start + max_chars < total {
        window.push_str("\n…");
    }
    window
}

/// Byte offset of the occurrence of `passage` in `page` closest to the
/// character position `near`.
fn nearest_occurrence(page: &str, passage: &str, near: usize) -> Option<usize> {
    page.match_indices(passage)
        .min_by_key(|(byte, _)| page[..*byte].chars().count().abs_diff(near))
        .map(|(byte, _)| byte)
}

#[cfg(test)]
mod tests;
