//! Fixed values for the LLM client: preference keys, sampling defaults,
//! request limits, and the system prompt.

use std::time::Duration;

/// Preference key for the API base URL.
pub(super) const KEY_ENDPOINT: &str = "llm.endpoint";
/// Preference key for the model name.
pub(super) const KEY_MODEL: &str = "llm.model";
/// Preference key for an optional bearer token.
pub(super) const KEY_API_KEY: &str = "llm.api_key";
/// Preference key for letting a reasoning model think before answering.
pub(super) const KEY_ENABLE_THINKING: &str = "llm.enable_thinking";
/// Preference key for the sampling temperature.
pub(super) const KEY_TEMPERATURE: &str = "llm.temperature";
/// Preference key for nucleus (top-p) sampling.
pub(super) const KEY_TOP_P: &str = "llm.top_p";
/// Preference key for top-k sampling.
pub(super) const KEY_TOP_K: &str = "llm.top_k";
/// Preference key for the presence penalty.
pub(super) const KEY_PRESENCE_PENALTY: &str = "llm.presence_penalty";
/// Preference key for the repetition penalty.
pub(super) const KEY_REPETITION_PENALTY: &str = "llm.repetition_penalty";
/// Preference key for how much a reasoning model thinks before answering.
pub(super) const KEY_REASONING_EFFORT: &str = "llm.reasoning_effort";

/// Default nucleus sampling: keep the most likely tokens until 80% of the
/// probability mass is covered, trimming the unlikely tail.
pub const DEFAULT_TOP_P: f32 = 0.8;
/// Default top-k sampling: consider only this many most likely tokens.
pub const DEFAULT_TOP_K: u32 = 20;
/// Default presence penalty: nudge the answer away from restating itself.
pub const DEFAULT_PRESENCE_PENALTY: f32 = 0.5;
/// Default repetition penalty: 1.0 is neutral (no extra penalty).
pub const DEFAULT_REPETITION_PENALTY: f32 = 1.0;

/// Where llama.cpp's OpenAI-compatible server listens by default.
pub const DEFAULT_ENDPOINT: &str = "http://localhost:9931/v1";

/// Longest passage sent to the model, in characters. A whole page is still
/// comfortably inside this; a runaway selection is not.
pub(super) const MAX_PASSAGE_CHARS: usize = 8_000;

/// Longest page excerpt sent as context, in characters. Longer pages keep a
/// window around the selected passage.
pub(super) const MAX_PAGE_CHARS: usize = 6_000;

/// How long a non-streaming request may take overall. Local models on modest
/// hardware can be slow, especially the first run while the model loads.
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

/// Longest silence tolerated on a streamed reply before it is treated as
/// stalled. This is an idle timeout, not a total budget: ureq restarts it on
/// every transport read, so a reply that keeps producing tokens may run for
/// as long as it needs. Local CPU inference emits roughly one token per
/// second, so 180 s leaves 180× headroom over the inter-token gap. It
/// matches [`REQUEST_TIMEOUT`] so the wait for the first token (model load,
/// prompt prefill) keeps the allowance the old overall deadline gave it,
/// without that deadline still applying to the whole answer.
pub(super) const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

pub(super) const SYSTEM_PROMPT: &str = "You are a reading assistant inside a PDF reader. \
The user selects a passage from a document and asks you to explain it. \
The text of the page it came from is included as context. \
Explain from first principles: first say what the passage actually claims or \
defines, then build the reasoning up from the simplest terms rather than \
restating it, and only then give the conclusion. Define difficult terms and \
add the context a careful reader would need. Be concise: a few sentences or a \
short paragraph. Do not repeat the passage back. Reply in the language of the \
passage. \
Always answer in the same shape: plain Markdown prose in one to three short \
paragraphs. Use a bullet list only when the passage has several distinct \
points, and inline code only for literal identifiers. No headings, tables, or \
fenced code blocks unless the passage itself is code, and no preamble.";
