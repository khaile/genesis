use super::*;

#[test]
fn config_round_trips_through_preferences() {
    let prefs = Preferences::open_in_memory().unwrap();
    let config = LlmConfig {
        endpoint: "http://localhost:1234/v1".into(),
        model: "qwen2.5-7b".into(),
        api_key: "local".into(),
        reasoning_settings: ModelReasoningSettings {
            enabled: true,
            effort: ReasoningEffort::Low,
        },
        advanced_settings: ModelAdvancedSettings {
            temperature: Some(0.3),
            top_p: Some(0.9),
            top_k: Some(40),
            presence_penalty: Some(0.25),
            repetition_penalty: Some(1.1),
        },
    };
    config.save(&prefs).unwrap();
    assert_eq!(LlmConfig::load(&prefs).unwrap(), config);
}

#[test]
fn sampling_defaults_apply_until_the_user_clears_them() {
    let prefs = Preferences::open_in_memory().unwrap();
    let config = LlmConfig::load(&prefs).unwrap();
    assert!(!config.reasoning_settings.enabled);
    assert_eq!(config.advanced_settings.temperature, None);
    assert_eq!(config.advanced_settings.top_p, Some(DEFAULT_TOP_P));
    assert_eq!(config.advanced_settings.top_k, Some(DEFAULT_TOP_K));
    assert_eq!(
        config.advanced_settings.presence_penalty,
        Some(DEFAULT_PRESENCE_PENALTY)
    );
    assert_eq!(
        config.advanced_settings.repetition_penalty,
        Some(DEFAULT_REPETITION_PENALTY)
    );
    assert_eq!(config.reasoning_settings.effort, ReasoningEffort::Medium);

    // Clearing a field stores it empty: loading omits it again instead
    // of resurrecting the default.
    let cleared = LlmConfig {
        advanced_settings: ModelAdvancedSettings {
            top_p: None,
            top_k: None,
            ..Default::default()
        },
        ..Default::default()
    };
    cleared.save(&prefs).unwrap();
    let loaded = LlmConfig::load(&prefs).unwrap();
    assert_eq!(loaded.advanced_settings.top_p, None);
    assert_eq!(loaded.advanced_settings.top_k, None);
    assert_eq!(
        loaded.advanced_settings.presence_penalty,
        Some(DEFAULT_PRESENCE_PENALTY),
        "untouched fields keep their saved value"
    );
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
    // A reasoning model's inline thinking is dropped, repeatedly…
    assert_eq!(
        normalize_answer("<think>ponder</think>\n<think>more</think>\nAnswer."),
        "Answer."
    );
    // …but an unclosed block or a mid-answer mention stays.
    assert_eq!(normalize_answer("<think>ponder"), "<think>ponder");
    assert_eq!(
        normalize_answer("The <think> tag marks reasoning."),
        "The <think> tag marks reasoning."
    );
}

/// Serve one HTTP request with `response_body`, returning the endpoint
/// and a handle that yields the raw request once it was answered.
fn mock_server(response_body: &'static str) -> (String, std::thread::JoinHandle<Vec<String>>) {
    mock_server_sequence(vec![("200 OK", "application/json", response_body)])
}

/// Serve one HTTP request with `status` and `response_body`.
fn mock_server_with_status(
    status: &'static str,
    response_body: &'static str,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    mock_server_sequence(vec![(status, "application/json", response_body)])
}

/// Serve a sequence of `(status, content type, body)` responses,
/// returning the endpoint and a handle that yields each raw request once
/// it was answered.
fn mock_server_sequence(
    responses: Vec<(&'static str, &'static str, &'static str)>,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::Write as _;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, content_type, response_body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                )
                .unwrap();
            requests.push(request);
        }
        requests
    });
    (format!("http://{address}/v1"), handle)
}

/// Read one HTTP request (headers and its `Content-Length` body) from `stream`.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    use std::io::Read as _;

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
    String::from_utf8_lossy(&request).into_owned()
}

/// Serve one request with `content_type`, calling `body` once the headers are
/// out so it can write the response at its own pace. The response ends when
/// `body` returns (the connection closes).
fn mock_paced_server(
    status: &'static str,
    content_type: &'static str,
    body: impl FnOnce(&mut std::net::TcpStream) + Send + 'static,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::Write as _;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        stream.flush().unwrap();
        body(&mut stream);
    });
    (format!("http://{address}/v1"), handle)
}

/// Accept one request and then stay silent: the response head never arrives
/// before the connection is closed.
fn mock_silent_server(duration: Duration) -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        std::thread::sleep(duration);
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
        ..Default::default()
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

    let requests = server.join().unwrap();
    let request = &requests[0];
    assert!(
        request.starts_with("POST /v1/chat/completions "),
        "unexpected request line: {request}"
    );
    assert!(
        request.contains("\"model\": \"test-model\""),
        "request was: {request}"
    );
    assert!(
        request.contains("\"enable_thinking\": false"),
        "request was: {request}"
    );
    assert!(
        !request.contains("reasoning_effort"),
        "request was: {request}"
    );
    assert!(request.contains("\"top_p\": 0.8"), "request was: {request}");
    assert!(request.contains("\"top_k\": 20"), "request was: {request}");
    assert!(
        request.contains("\"presence_penalty\": 0.5"),
        "request was: {request}"
    );
    assert!(
        request.contains("\"repetition_penalty\": 1.0"),
        "request was: {request}"
    );
    assert!(!request.contains("temperature"), "request was: {request}");
    assert!(request.contains("Hello there"));
    assert!(request.contains("A Book"));
    assert!(request.contains("Context from the current page"));
    assert!(request.contains("welcome aboard"));
}

#[test]
fn explain_sends_the_configured_sampling_and_thinking() {
    let (endpoint, server) =
        mock_server(r#"{"choices":[{"message":{"role":"assistant","content":"Hi."}}]}"#);
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        reasoning_settings: ModelReasoningSettings {
            enabled: true,
            ..Default::default()
        },
        advanced_settings: ModelAdvancedSettings {
            temperature: Some(0.3),
            top_p: Some(0.9),
            top_k: Some(40),
            presence_penalty: None,
            repetition_penalty: Some(1.1),
        },
        ..Default::default()
    };
    explain(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
    )
    .unwrap();

    let requests = server.join().unwrap();
    let request = &requests[0];
    assert!(
        request.contains("\"enable_thinking\": true"),
        "request was: {request}"
    );
    assert!(
        request.contains("\"temperature\": 0.3"),
        "request was: {request}"
    );
    assert!(request.contains("\"top_p\": 0.9"), "request was: {request}");
    assert!(request.contains("\"top_k\": 40"), "request was: {request}");
    assert!(
        !request.contains("presence_penalty"),
        "cleared penalties are omitted; request was: {request}"
    );
    assert!(
        request.contains("\"repetition_penalty\": 1.1"),
        "request was: {request}"
    );
    // Thinking is on, so the (default medium) effort goes out too.
    assert!(
        request.contains("\"reasoning_effort\": \"medium\""),
        "request was: {request}"
    );
}

#[test]
fn explain_reads_a_streamed_reply() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"It means \"}}]}\n\n",
        ": keep-alive\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (endpoint, server) = mock_server_sequence(vec![("200 OK", "text/event-stream", body)]);
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let mut streamed = String::new();
    let answer = explain_streaming(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &mut |delta| streamed.push_str(delta),
    )
    .unwrap();
    assert_eq!(answer, "It means hello.");
    assert_eq!(streamed, "It means hello.");

    let requests = server.join().unwrap();
    assert!(
        requests[0].contains("\"stream\": true"),
        "request was: {}",
        requests[0]
    );
}

/// A connection that closes after some tokens, with no `[DONE]`, did not
/// finish the explanation. The pieces already streamed stay visible to the
/// caller, but the result is an error so the card can offer a retry.
#[test]
fn a_stream_that_ends_without_done_is_an_error() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"It means \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
    );
    let (endpoint, server) = mock_server_sequence(vec![("200 OK", "text/event-stream", body)]);
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let mut streamed = String::new();
    let error = explain_streaming(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &mut |delta| streamed.push_str(delta),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("cut off"),
        "a stream that never finished should not be a successful answer; error was: {error}"
    );
    assert_eq!(streamed, "It means hello");
    server.join().unwrap();
}

#[test]
fn a_stream_error_is_reported_instead_of_a_successful_answer() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Partial answer\"}}]}\n\n",
        "data: {\"error\":{\"message\":\"model crashed\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let (endpoint, server) = mock_server_sequence(vec![("200 OK", "text/event-stream", body)]);
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let mut streamed = String::new();
    let error = explain_streaming(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &mut |delta| streamed.push_str(delta),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("model crashed"),
        "the server's streaming error should be surfaced; error was: {error}"
    );
    assert_eq!(streamed, "Partial answer");
    server.join().unwrap();
}

#[test]
fn a_length_limited_stream_is_an_error_even_after_done() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Partial answer\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (endpoint, server) = mock_server_sequence(vec![("200 OK", "text/event-stream", body)]);
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let mut streamed = String::new();
    let error = explain_streaming(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &mut |delta| streamed.push_str(delta),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("cut off"),
        "a length-limited reply should not be treated as complete; error was: {error}"
    );
    assert_eq!(streamed, "Partial answer");
    server.join().unwrap();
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

    let requests = server.join().unwrap();
    let request = &requests[0];
    assert!(
        request.starts_with("GET /v1/models "),
        "unexpected request line: {request}"
    );
}

#[test]
fn chat_template_kwargs_carry_the_thinking_setting() {
    let request = |thinking: bool| ChatRequest {
        model: "some-model",
        messages: Vec::new(),
        stream: true,
        chat_template_kwargs: Some(ChatTemplateKwargs {
            enable_thinking: thinking,
        }),
        temperature: None,
        top_p: None,
        top_k: None,
        presence_penalty: None,
        repetition_penalty: None,
        reasoning_effort: None,
    };

    // Sent on and off: some engines think by default and only this flag
    // turns that off. A server that does not know it is retried without it.
    let plain = serde_json::to_value(request(false)).unwrap();
    assert_eq!(plain["chat_template_kwargs"]["enable_thinking"], false);

    let thinking = serde_json::to_value(request(true)).unwrap();
    assert_eq!(thinking["chat_template_kwargs"]["enable_thinking"], true);
}

#[test]
fn an_unknown_parameter_is_read_from_the_error_body() {
    assert_eq!(
        unknown_param(
            r#"{"error":{"code":null,"message":"unknown parameter `chat_template_kwargs`","param":"chat_template_kwargs","type":"invalid_request_error"}}"#
        ),
        Some("chat_template_kwargs".to_string())
    );
    // Named only in the message.
    assert_eq!(
        unknown_param(r#"{"error":{"message":"Unrecognized request argument supplied: top_k"}}"#),
        Some("top_k".to_string())
    );
    // A value problem is not a reason to retry without the parameter.
    assert_eq!(
        unknown_param(
            r#"{"error":{"type":"invalid_request_error","code":"unsupported_value","param":"temperature"}}"#
        ),
        None
    );
    assert_eq!(unknown_param("not json"), None);
}

#[test]
fn a_rejected_parameter_is_dropped_and_the_request_retried() {
    let (endpoint, server) = mock_server_sequence(vec![
        (
            "400 Bad Request",
            "application/json",
            r#"{"error":{"code":null,"message":"unknown parameter `repetition_penalty`","param":"repetition_penalty","type":"invalid_request_error"}}"#,
        ),
        (
            "200 OK",
            "application/json",
            r#"{"choices":[{"message":{"role":"assistant","content":"Fine."}}]}"#,
        ),
    ]);
    let config = LlmConfig {
        endpoint,
        model: "muse-ember-1.1".into(),
        ..Default::default()
    };
    let answer = explain(
        &config,
        ExplainRequest {
            document_title: "A Book",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "Hello there",
        },
    )
    .unwrap();
    assert_eq!(answer, "Fine.");

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].contains("repetition_penalty"),
        "the default extension parameter is attempted first"
    );
    assert!(
        !requests[1].contains("repetition_penalty"),
        "the rejected parameter is gone from the retry"
    );
    assert!(
        requests[1].contains("top_k"),
        "other parameters are still attempted"
    );
}

/// A stream that keeps producing tokens must not be cut off by an overall
/// deadline: only silence should abort it. `global` is shorter than the total
/// stream, so reintroducing a global deadline on the streaming path makes
/// this fail within a second instead of after 180 s.
#[test]
fn a_progressing_stream_is_not_cut_off_by_an_overall_deadline() {
    let (endpoint, server) = mock_paced_server("200 OK", "text/event-stream", |stream| {
        use std::io::Write as _;

        for i in 0..10 {
            let event =
                format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"t{i} \"}}}}]}}\n\n");
            if stream.write_all(event.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = stream.write_all(b"data: [DONE]\n\n");
        let _ = stream.flush();
    });
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let timeouts = RequestTimeouts {
        // Shorter than the ~2.2 s stream: an overall deadline would fire.
        global: Duration::from_secs(1),
        // Comfortably above the 200 ms gap between tokens.
        stream_idle: Duration::from_millis(700),
    };
    let mut streamed = String::new();
    let answer = explain_streaming_with_timeouts(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &CancelToken::new(),
        &mut |delta| streamed.push_str(delta),
        timeouts,
    )
    .unwrap();
    let expected: String = (0..10).map(|i| format!("t{i} ")).collect();
    assert_eq!(answer, expected.trim_end());
    assert_eq!(streamed, expected);
    server.join().unwrap();
}

/// A stream that goes silent for longer than the idle timeout still fails,
/// with an error that names the stall instead of a generic transport error.
#[test]
fn a_silent_stream_fails_with_a_stall_error() {
    let (endpoint, server) = mock_paced_server("200 OK", "text/event-stream", |stream| {
        use std::io::Write as _;

        let _ =
            stream.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"It means \"}}]}\n\n");
        let _ = stream.flush();
        // Go silent for much longer than the idle timeout; the client should
        // give up long before this write is attempted.
        std::thread::sleep(Duration::from_millis(1500));
        let _ = stream.write_all(b"data: [DONE]\n\n");
        let _ = stream.flush();
    });
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let timeouts = RequestTimeouts {
        global: REQUEST_TIMEOUT,
        stream_idle: Duration::from_millis(500),
    };
    let mut streamed = String::new();
    let error = explain_streaming_with_timeouts(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &CancelToken::new(),
        &mut |delta| streamed.push_str(delta),
        timeouts,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("stream stalled"),
        "expected the stall to be named; error was: {error}"
    );
    assert!(
        error.contains("stopped responding"),
        "the error should say the model stopped responding; error was: {error}"
    );
    assert_eq!(streamed, "It means ");
    server.join().unwrap();
}

#[test]
fn a_read_timeout_is_reported_as_a_stalled_stream() {
    let timed_out = std::io::Error::other(ureq::Error::Timeout(ureq::Timeout::PerRead));
    let error = stream_read_error(timed_out).to_string();
    assert!(error.contains("stream stalled"), "error was: {error}");

    // Only the idle per-read timeout means a stall; an overall deadline (which
    // the streaming path must never configure) reports as a plain timeout.
    let global = std::io::Error::other(ureq::Error::Timeout(ureq::Timeout::Global));
    let error = stream_read_error(global).to_string();
    assert!(
        error.contains("could not read the model's reply"),
        "a global timeout is not a stall; error was: {error}"
    );

    let broken = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe closed");
    let error = stream_read_error(broken).to_string();
    assert!(
        error.contains("could not read the model's reply"),
        "other read failures keep the existing message; error was: {error}"
    );
}

/// Non-streaming requests keep their overall deadline: a slow model list is
/// still cut off at `global`, exactly as before.
#[test]
fn a_non_streaming_request_keeps_its_overall_deadline() {
    let (endpoint, server) = mock_paced_server("200 OK", "application/json", |stream| {
        use std::io::Write as _;

        std::thread::sleep(Duration::from_millis(1200));
        let _ = stream.write_all(br#"{"data":[{"id":"slow-model"}]}"#);
        let _ = stream.flush();
    });
    let config = LlmConfig {
        endpoint,
        ..Default::default()
    };
    let timeouts = RequestTimeouts {
        global: Duration::from_millis(400),
        stream_idle: Duration::from_secs(10),
    };
    let error = list_models_with_timeouts(&config, timeouts)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("timeout"),
        "the overall deadline should still fire for a non-streaming request; error was: {error}"
    );
    server.join().unwrap();
}

/// A server that accepts the streaming request but never sends the response
/// head is a stalled stream too: the idle timeout still fires, and the error
/// names the stall instead of a generic transport failure.
#[test]
fn a_stream_that_never_starts_fails_with_a_stall_error() {
    let (endpoint, server) = mock_silent_server(Duration::from_millis(1500));
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let timeouts = RequestTimeouts {
        global: REQUEST_TIMEOUT,
        stream_idle: Duration::from_millis(500),
    };
    let error = explain_streaming_with_timeouts(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &CancelToken::new(),
        &mut |_| {},
        timeouts,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("stream stalled"),
        "expected the stall to be named; error was: {error}"
    );
    assert!(
        error.contains("before any reply arrived"),
        "the error should say the reply never started; error was: {error}"
    );
    server.join().unwrap();
}

/// Cancelling a stream must stop it at once, even while tokens are still
/// arriving: the connection is shut down, so the blocked read returns instead
/// of waiting for the next chunk (or the idle timeout).
#[test]
fn a_cancelled_stream_stops_promptly() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = stop.clone();
    let (endpoint, server) = mock_paced_server("200 OK", "text/event-stream", move |stream| {
        use std::io::Write as _;

        // Would stream for ~10 s if left alone.
        for i in 0..100 {
            if server_stop.load(Ordering::SeqCst) {
                return;
            }
            let event =
                format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"t{i} \"}}}}]}}\n\n");
            if stream.write_all(event.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let config = LlmConfig {
        endpoint,
        model: "test-model".into(),
        ..Default::default()
    };
    let cancel = CancelToken::new();
    let (delta_tx, delta_rx) = std::sync::mpsc::channel::<()>();
    let worker = {
        let cancel = cancel.clone();
        let config = config.clone();
        std::thread::spawn(move || {
            explain_streaming_cancellable(
                &config,
                ExplainRequest {
                    document_title: "",
                    passage: "Hello there",
                    passage_offset: 0,
                    page_text: "",
                },
                &cancel,
                &mut |_| {
                    let _ = delta_tx.send(());
                },
            )
        })
    };

    // Wait until the answer is actually streaming, then cancel mid-stream.
    delta_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the first token should arrive");
    let cancelled_at = std::time::Instant::now();
    cancel.cancel();
    let error = worker.join().unwrap().unwrap_err().to_string();
    let elapsed = cancelled_at.elapsed();
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    assert!(error.contains("cancelled"), "error was: {error}");
    assert!(
        elapsed < Duration::from_secs(2),
        "cancelling should stop the stream at once; it took {elapsed:?}"
    );
    assert!(cancel.is_cancelled());
}

/// Cancelling while the model has not started answering yet (loading the
/// model, prompt prefill) must also end the request at once: the read is
/// blocked waiting for the response head, which never arrives.
#[test]
fn a_cancelled_request_that_never_got_a_reply_stops_promptly() {
    // A server that reads the request, reports it, and then stays silent.
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        let _ = accepted_tx.send(());
        // Hold the connection open, silent, until the test is done.
        let _ = done_rx.recv_timeout(Duration::from_secs(10));
    });
    let config = LlmConfig {
        endpoint: format!("http://{address}/v1"),
        model: "test-model".into(),
        ..Default::default()
    };
    let cancel = CancelToken::new();
    let worker = {
        let cancel = cancel.clone();
        let config = config.clone();
        std::thread::spawn(move || {
            explain_streaming_cancellable(
                &config,
                ExplainRequest {
                    document_title: "",
                    passage: "Hello there",
                    passage_offset: 0,
                    page_text: "",
                },
                &cancel,
                &mut |_| {},
            )
        })
    };

    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the request should reach the server");
    let cancelled_at = std::time::Instant::now();
    cancel.cancel();
    let error = worker.join().unwrap().unwrap_err().to_string();
    let elapsed = cancelled_at.elapsed();
    done_tx.send(()).unwrap();
    server.join().unwrap();

    assert!(error.contains("cancelled"), "error was: {error}");
    assert!(
        elapsed < Duration::from_secs(2),
        "cancelling should wake the blocked reply wait; it took {elapsed:?}"
    );
}

/// A request whose token was cancelled before it started does not reach the
/// network at all.
#[test]
fn an_already_cancelled_request_never_connects() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = LlmConfig {
        endpoint: format!("http://{address}/v1"),
        model: "test-model".into(),
        ..Default::default()
    };
    let cancel = CancelToken::new();
    cancel.cancel();
    let error = explain_streaming_cancellable(
        &config,
        ExplainRequest {
            document_title: "",
            passage: "Hello there",
            passage_offset: 0,
            page_text: "",
        },
        &cancel,
        &mut |_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("cancelled"), "error was: {error}");
    assert!(
        listener.accept().is_err(),
        "a cancelled request must not connect to the model server"
    );
}
