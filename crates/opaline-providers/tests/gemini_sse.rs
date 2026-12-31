//! SSE codec correctness for the Gemini wire (O4-12): byte-level frames
//! a real server sends, not the idealized shape.
//!
//! Contract under test:
//! 1. CRLF event separators parse exactly like LF — the pre-fix scanner
//!    only knew `\n\n`, and in `\r\n\r\n` the two LFs are separated by a
//!    CR, so a strict-CRLF server produced ZERO events forever.
//! 2. EOF without a finishReason is a retryable error, never silent
//!    success — the pre-fix codec emitted nothing terminal, and the
//!    agent loop defaulted stop_reason="stop" and persisted the partial
//!    text as a completed turn (the O1-04 failure class).
//! 3. `max_tokens` reaches the request body as
//!    generationConfig.maxOutputTokens — before, it silently died.

use futures::StreamExt;
use opaline_providers::{CompletionRequest, Gemini, Message, ProviderEvent};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// One-response SSE server in the openai_sse shape, extended with a
/// captured-request-body slot so the max_tokens assertion can inspect
/// what actually crossed the wire.
fn spawn_chunked(chunks: Vec<Vec<u8>>, captured: Arc<Mutex<Vec<u8>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let chunks = chunks.clone();
            let captured = captured.clone();
            std::thread::spawn(move || {
                conn.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
                let mut buf = [0u8; 8192];
                let mut head = Vec::new();
                let mut content_length = 0usize;
                loop {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            head.extend_from_slice(&buf[..n]);
                            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                            if head.len() > 65536 {
                                return;
                            }
                        }
                    }
                }
                let head_text = String::from_utf8_lossy(&head);
                for line in head_text.lines() {
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                // Body bytes that arrived WITH the headers sit in head
                // past the terminator — count them, then drain the rest.
                let after = head.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4).unwrap_or(head.len());
                let mut body: Vec<u8> = head[after..].to_vec();
                let _ = conn.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                while body.len() < content_length {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body.extend_from_slice(&buf[..n]),
                    }
                }
                captured.lock().unwrap().extend_from_slice(&body);

                let header = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                if conn.write_all(header).is_err() {
                    return;
                }
                for chunk in &chunks {
                    if conn.write_all(chunk).is_err() {
                        return;
                    }
                    conn.flush().ok();
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
            });
        }
    });
    port
}

fn req() -> CompletionRequest {
    CompletionRequest {
        model: "gemini-test".into(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        effort: None,
        max_tokens: None,
        temperature: None,
    }
}

async fn collect(port: u16, req: CompletionRequest) -> Vec<ProviderEvent> {
    let provider = Gemini::new("test-key").with_base_url(format!("http://127.0.0.1:{port}/v1beta"));
    let mut stream = opaline_providers::Provider::stream_completion(&provider, req).await.unwrap();
    let mut out = Vec::new();
    while let Some(ev) = stream.next().await {
        out.push(ev);
    }
    out
}

fn gemini_text_event(text: &str, finish: bool) -> String {
    let mut candidate = serde_json::json!({"content": {"parts": [{"text": text}]}});
    if finish {
        candidate["finishReason"] = serde_json::json!("STOP");
    }
    let payload = serde_json::json!({
        "candidates": [candidate],
        "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 3}
    });
    format!("data: {}", payload)
}

/// LF-framed stream: the baseline that must never regress.
#[tokio::test]
async fn lf_framing_parses_text_and_done() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let event = format!("{}\n\n", gemini_text_event("hello lf", true));
    let port = spawn_chunked(vec![event.into_bytes()], captured);
    let events = collect(port, req()).await;
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "hello lf")),
        "LF text lost: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "LF done lost: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })),
        "a complete LF stream must not error: {events:?}"
    );
}

/// CRLF-framed stream: pre-fix this produced zero events — the scanner
/// never found `\n\n` inside `\r\n\r\n` — and the test hung to EOF with
/// nothing decoded.
#[tokio::test]
async fn crlf_framing_parses_identically_to_lf() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let event = format!("{}

", gemini_text_event("hello crlf", true));
    let port = spawn_chunked(vec![event.into_bytes()], captured);
    let events = collect(port, req()).await;
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "hello crlf")),
        "CRLF text lost — the framing regression is back: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "CRLF done lost: {events:?}"
    );
}

/// Truncated stream: events flow, then EOF with no finishReason. The
/// honest end is a retryable Error — the partial text must never pass
/// for a completed turn.
#[tokio::test]
async fn eof_without_finish_reason_is_a_retryable_error_never_silent_success() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let event = format!("{}\n\n", gemini_text_event("partial answer that got cut", false));
    let port = spawn_chunked(vec![event.into_bytes()], captured);
    let events = collect(port, req()).await;
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Error { retryable: true, .. })),
        "truncation must surface as a retryable error: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "a truncated stream must never report Done: {events:?}"
    );
}

/// An EMPTY stream (connection dies before anything) is the same class:
/// error, not silence.
#[tokio::test]
async fn empty_stream_is_an_error_not_silence() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_chunked(vec![], captured);
    let events = collect(port, req()).await;
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Error { retryable: true, .. })),
        "an empty stream must error: {events:?}"
    );
}

/// max_tokens crosses the wire as generationConfig.maxOutputTokens.
#[tokio::test]
async fn max_tokens_reaches_generation_config() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let event = format!("{}\n\n", gemini_text_event("ok", true));
    let port = spawn_chunked(vec![event.into_bytes()], captured.clone());
    let mut r = req();
    r.max_tokens = Some(1024);
    r.temperature = Some(0.3);
    let _events = collect(port, r).await;
    let body = captured.lock().unwrap().clone();
    let body_text = String::from_utf8_lossy(&body);
    let json: serde_json::Value = serde_json::from_str(&body_text).expect("request body is not json");
    assert_eq!(
        json["generationConfig"]["maxOutputTokens"].as_u64(),
        Some(1024),
        "max_tokens died before the wire: {body_text}"
    );
    // And the merge doesn't eat temperature — the pre-fix overwrite bug
    // shape, locked against regression.
    // f32 on the wire — compare within epsilon, not bitwise.
    let temp = json["generationConfig"]["temperature"].as_f64().unwrap_or(0.0);
    assert!((temp - 0.3).abs() < 1e-6, "temperature lost in the merge: {temp}");
}
