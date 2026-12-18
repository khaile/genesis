//! Explaining a selected passage with a local LLM.
//!
//! The app talks to any OpenAI-compatible chat endpoint, which covers the
//! usual local servers: Ollama (`http://localhost:11434/v1`), LM Studio
//! (`http://localhost:1234/v1`), llama.cpp (`http://localhost:9931/v1`) and
//! vLLM. Nothing leaves the machine except the request to that endpoint.

use std::time::Duration;

use crate::{brand, preferences::Preferences};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

/// Preference key for the API base URL.
const KEY_ENDPOINT: &str = "llm.endpoint";
/// Preference key for the model name.
const KEY_MODEL: &str = "llm.model";
/// Preference key for an optional bearer token.
const KEY_API_KEY: &str = "llm.api_key";

/// Where llama.cpp's OpenAI-compatible server listens by default.
pub const DEFAULT_ENDPOINT: &str = "http://localhost:9931/v1";

/// Longest passage sent to the model, in characters. A whole page is still
/// comfortably inside this; a runaway selection is not.
const MAX_PASSAGE_CHARS: usize = 8_000;

/// Longest page excerpt sent as context, in characters. Longer pages keep a
/// window around the selected passage.
const MAX_PAGE_CHARS: usize = 6_000;

/// How long a request may take overall. Local models on modest hardware can
/// be slow, especially the first run while the model loads.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

const SYSTEM_PROMPT: &str = "You are a reading assistant inside a PDF reader. \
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

/// Connection settings for the local model server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmConfig {
    /// OpenAI-compatible base URL, for example `http://localhost:11434/v1`.
    pub endpoint: String,
    /// Model name the server knows, for example `llama3.2`.
    pub model: String,
    /// Optional bearer token, for servers that ask for one.
    pub api_key: String,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_string(),
            model: String::new(),
            api_key: String::new(),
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
        })
    }

    /// Persist this configuration.
    pub fn save(&self, prefs: &Preferences) -> Result<()> {
        prefs.set(KEY_ENDPOINT, self.endpoint.trim())?;
        prefs.set(KEY_MODEL, self.model.trim())?;
        prefs.set(KEY_API_KEY, self.api_key.trim())?;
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

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    stream: bool,
    /// Keep reasoning models (such as Qwen3.5) from spending minutes in
    /// hidden reasoning before answering a short explanation request.
    reasoning_effort: &'static str,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: String,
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
    config.validate_endpoint()?;
    let mut call = agent().get(&config.models_url());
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
    let request = ChatRequest {
        model: config.model.trim(),
        messages: vec![
            ChatMessage {
                role: "system",
                content: SYSTEM_PROMPT.to_string(),
            },
            ChatMessage {
                role: "user",
                content: prompt,
            },
        ],
        stream: false,
        reasoning_effort: "none",
    };

    let mut call = agent().post(&config.chat_url());
    if !config.api_key.trim().is_empty() {
        call = call.header("Authorization", format!("Bearer {}", config.api_key.trim()));
    }
    let mut response = call.send_json(&request).map_err(http_error)?;
    ensure_success(&mut response)?;
    let reply: ChatResponse = response
        .body_mut()
        .read_json()
        .map_err(|error| anyhow!("could not read the model's reply: {error}"))?;
    let answer = reply
        .choices
        .into_iter()
        .next()
        .map(|choice| choice.message.content)
        .unwrap_or_default();
    let answer = normalize_answer(&answer);
    if answer.is_empty() {
        bail!("the model returned an empty answer");
    }
    Ok(answer)
}

/// Tidy the model's answer so every explanation renders the same way:
/// trimmed, trailing spaces dropped, and runs of blank lines collapsed to one.
fn normalize_answer(answer: &str) -> String {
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
        .timeout_global(Some(REQUEST_TIMEOUT))
        .build();
    ureq::Agent::new_with_config(config)
}

/// Turn a non-2xx response into an error carrying the server's own message.
fn ensure_success(response: &mut ureq::http::Response<ureq::Body>) -> Result<()> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let code = status.as_u16();
    let detail = response.body_mut().read_to_string().unwrap_or_default();
    let detail = detail.trim();
    let hint = match code {
        401 | 403 => " (check the API key)",
        404 => " (check the endpoint and model name)",
        _ => "",
    };
    if detail.is_empty() {
        bail!("the model server answered HTTP {code}{hint}");
    }
    bail!("the model server answered HTTP {code}{hint}: {detail}")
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
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_through_preferences() {
        let prefs = Preferences::open_in_memory().unwrap();
        let config = LlmConfig {
            endpoint: "http://localhost:1234/v1".into(),
            model: "qwen2.5-7b".into(),
            api_key: "local".into(),
        };
        config.save(&prefs).unwrap();
        assert_eq!(LlmConfig::load(&prefs).unwrap(), config);
    }

    #[test]
    fn an_unset_endpoint_falls_back_to_llama_cpp() {
        let prefs = Preferences::open_in_memory().unwrap();
        let config = LlmConfig::load(&prefs).unwrap();
        assert_eq!(config.endpoint, DEFAULT_ENDPOINT);
        assert!(!config.is_configured(), "a model is still required");
    }

    #[test]
    fn chat_url_joins_the_endpoint_cleanly() {
        let config = LlmConfig {
            endpoint: "  http://localhost:11434/v1/  ".into(),
            ..Default::default()
        };
        assert_eq!(
            config.chat_url(),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(config.models_url(), "http://localhost:11434/v1/models");
    }

    #[test]
    fn long_passages_are_truncated_on_a_char_boundary() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("héllo wörld", 5), "héllo…");
    }

    #[test]
    fn a_long_page_keeps_the_window_around_the_passage() {
        let page = format!("{}TARGET{}", "a ".repeat(500), " z".repeat(500));
        let target = page.find("TARGET").unwrap();
        let window = page_window(&page, "TARGET", page[..target].chars().count(), 100);
        assert!(window.contains("TARGET"), "window was: {window}");
        assert!(window.starts_with('…'));
        assert!(window.ends_with('…'));
        // The excerpt plus the two ellipsis markers.
        assert!(window.chars().count() <= 104);

        // A short page passes through untouched, needle or not.
        assert_eq!(page_window("short page", "x", 0, 100), "short page");
    }

    #[test]
    fn a_long_page_centers_on_the_selected_duplicate() {
        let page = format!(
            "TARGET {}TARGET {}",
            "first ".repeat(30),
            "second ".repeat(30)
        );
        assert!(page.chars().count() > 120);
        let second = page.rfind("TARGET").unwrap();
        let second_offset = page[..second].chars().count();
        let window = page_window(&page, "TARGET", second_offset, 120);
        assert!(window.contains("TARGET second"), "window was: {window}");
        assert!(!window.contains("TARGET first"), "window was: {window}");
    }

    #[test]
    fn answers_are_normalized() {
        assert_eq!(
            normalize_answer("\n\nHello  \n\n\n\nWorld\n"),
            "Hello\n\nWorld"
        );
        assert_eq!(normalize_answer("   "), "");
    }

    /// Serve one HTTP request with `response_body`, returning the endpoint
    /// and a handle that yields the raw request once it was answered.
    fn mock_server(response_body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        mock_server_with_status("200 OK", response_body)
    }

    /// Serve one HTTP request with `status` and `response_body`, returning the
    /// endpoint and a handle that yields the raw request once it was answered.
    fn mock_server_with_status(
        status: &'static str,
        response_body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                let Some(headers_end) = text.find("\r\n\r\n") else {
                    continue;
                };
                let length = text[..headers_end]
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if request.len() >= headers_end + 4 + length {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            )
            .unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (format!("http://{address}/v1"), handle)
    }

    #[test]
    fn explain_posts_the_passage_and_reads_the_answer() {
        let (endpoint, server) = mock_server(
            r#"{"choices":[{"message":{"role":"assistant","content":"  It means hello.  "}}]}"#,
        );
        let config = LlmConfig {
            endpoint,
            model: "test-model".into(),
            api_key: String::new(),
        };
        let answer = explain(
            &config,
            ExplainRequest {
                document_title: "A Book",
                passage: "Hello there",
                passage_offset: 0,
                page_text: "Hello there, and welcome aboard.",
            },
        )
        .unwrap();
        assert_eq!(answer, "It means hello.");

        let request = server.join().unwrap();
        assert!(
            request.starts_with("POST /v1/chat/completions "),
            "unexpected request line: {request}"
        );
        assert!(
            request.contains("\"model\": \"test-model\""),
            "request was: {request}"
        );
        assert!(
            request.contains("\"reasoning_effort\": \"none\""),
            "request was: {request}"
        );
        assert!(request.contains("Hello there"));
        assert!(request.contains("A Book"));
        assert!(request.contains("Context from the current page"));
        assert!(request.contains("welcome aboard"));
    }

    #[test]
    fn a_rejected_request_reports_the_server_message() {
        let (endpoint, server) = mock_server_with_status(
            "400 Bad Request",
            r#"{"error":{"type":"invalid_request_error","code":"unsupported_value","param":"temperature"}}"#,
        );
        let config = LlmConfig {
            endpoint,
            model: "subq-savant-1.4".into(),
            ..Default::default()
        };
        let error = explain(
            &config,
            ExplainRequest {
                document_title: "A Book",
                passage: "Hello there",
                passage_offset: 0,
                page_text: "Hello there",
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("400"), "error was: {error}");
        assert!(error.contains("unsupported_value"), "error was: {error}");
        server.join().unwrap();
    }

    #[test]
    fn list_models_reads_the_server_catalog() {
        let (endpoint, server) = mock_server(r#"{"data":[{"id":"llama3.2"},{"id":"qwen2.5-7b"}]}"#);
        let config = LlmConfig {
            endpoint,
            ..Default::default()
        };
        assert_eq!(
            list_models(&config).unwrap(),
            vec!["llama3.2", "qwen2.5-7b"]
        );

        let request = server.join().unwrap();
        assert!(
            request.starts_with("GET /v1/models "),
            "unexpected request line: {request}"
        );
    }
}
