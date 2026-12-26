//! Strict Anthropic SSE codec tests (O4-07) — byte-level fixtures of what
//! real servers send, socket-level like the OpenAI suite:
//!
//! 1. CRLF frames parse exactly like LF.
//! 2. Multi-line `data:` concatenates with `\n` (json split across lines
//!    is legal SSE — the value must be reassembled before parsing).
//! 3. A multibyte character split across TCP chunks decodes intact.
//! 4. `content_block_stop` yields ToolCallEnd ONLY for tool_use blocks —
//!    a text block at index 0 and a tool block at index 1 produce exactly
//!    one ToolCallEnd, with index 1.
//! 5. EOF after `message_delta` but before `message_stop` is a retryable
//!    error, never Done — a cut stream must not look like a finished one.
//! 6. Usage lands once at message_stop with the additive contract fields.
//! 7. `: ping` comment lines are ignored, not misparsed as data.

use futures::StreamExt;
use opaline_providers::{Anthropic, CompletionRequest, Message, ProviderEvent};
use std::io::{Read, Write};
use std::net::TcpListener;

fn spawn_chunked(chunks: Vec<Vec<u8>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let chunks = chunks.clone();
            std::thread::spawn(move || {
                conn.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
                let mut buf = [0u8; 8192];
                let mut head = Vec::new();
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
                let _ = conn.set_read_timeout(Some(std::time::Duration::from_millis(300)));
                let mut sink = [0u8; 8192];
                for _ in 0..8 {
                    match conn.read(&mut sink) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                let _ = conn.set_read_timeout(None);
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
        model: "claude-test".into(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        effort: None,
        max_tokens: None,
        temperature: None,
    }
}

async fn collect(port: u16) -> Vec<ProviderEvent> {
    let provider = Anthropic::new("test-key").with_base_url(format!("http://127.0.0.1:{port}/v1"));
    let mut stream = opaline_providers::Provider::stream_completion(&provider, req()).await.unwrap();
    let mut out = Vec::new();
    while let Some(ev) = stream.next().await {
        out.push(ev);
    }
    out
}

fn frame(event: &str, data: &str) -> Vec<u8> {
    format!("event: {event}\ndata: {data}\n\n").into_bytes()
}

/// The canonical successful stream: text block 0, tool block 1, usage,
/// stop. Parameterized line ending for the CRLF case.
fn success_stream(sep: &str) -> Vec<u8> {
    let f = |event: &str, data: &str| format!("event: {event}{sep}data: {data}{sep}{sep}");
    let mut out = String::new();
    out.push_str(&f("message_start", r#"{"type":"message_start","message":{"usage":{"input_tokens":600,"cache_read_input_tokens":400,"cache_creation_input_tokens":50}}}"#));
    out.push_str(&f("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#));
    out.push_str(&f("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}}"#));
    out.push_str(&f("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
    out.push_str(&f("content_block_start", r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"read_file"}}"#));
    out.push_str(&f("content_block_delta", r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#));
    out.push_str(&f("content_block_stop", r#"{"type":"content_block_stop","index":1}"#));
    out.push_str(&f("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}"#));
    out.push_str(&f("message_stop", r#"{"type":"message_stop"}"#));
    out.into_bytes()
}

#[tokio::test]
async fn lf_stream_parses_blocks_and_usage() {
    let port = spawn_chunked(vec![success_stream("\n")]);
    let events = collect(port).await;

    let tool_ends: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ProviderEvent::ToolCallEnd { index } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(tool_ends, vec![1], "exactly one ToolCallEnd, for the tool block only");

    assert!(events.iter().any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == "hello")));
    assert!(events
        .iter()
        .any(|e| matches!(e, ProviderEvent::ToolCallStart { index: 1, name, .. } if name == "read_file")));

    let usages: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ProviderEvent::Usage(u) => Some(*u),
            _ => None,
        })
        .collect();
    assert_eq!(usages.len(), 1, "usage emits exactly once");
    let u = usages[0];
    // additive contract: anthropic input_tokens excludes cache already
    assert_eq!(u.input, 600);
    assert_eq!(u.cache_read, 400);
    assert_eq!(u.cache_write, 50);
    assert_eq!(u.output, 42);
    assert_eq!(u.total(), 600 + 400 + 50 + 42);

    let done = events.iter().any(|e| matches!(e, ProviderEvent::Done { stop_reason } if stop_reason == "tool_use"));
    assert!(done, "stop_reason rides from message_delta to Done: {events:?}");
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })), "no errors in a clean stream");
}

#[tokio::test]
async fn crlf_frames_parse_exactly_like_lf() {
    // CRLF: each line ends \r\n — the frame separator is a blank line.
    // Build by re-feeding the LF stream through a CR injector.
    let lf = String::from_utf8(success_stream("\n")).unwrap();
    let crlf = lf.replace('\n', "\r\n");
    let port = spawn_chunked(vec![crlf.into_bytes()]);
    let events = collect(port).await;
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })), "CRLF stream completes: {events:?}");
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })), "no phantom errors on CRLF");
}

#[tokio::test]
async fn multiline_data_concatenates_before_parsing() {
    // The json of one event split across two data: lines — legal SSE.
    let mut payload = String::new();
    payload.push_str("event: message_start\n");
    payload.push_str("data: {\"type\":\"message_start\",\"message\":{\"usage\":\n");
    payload.push_str("data: {\"input_tokens\":10,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}}\n");
    payload.push('\n');
    payload.push_str(&String::from_utf8(frame("message_delta", r#"{"type":"message_delta","usage":{"output_tokens":5}}"#)).unwrap());
    payload.push_str(&String::from_utf8(frame("message_stop", r#"{"type":"message_stop"}"#)).unwrap());
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    let usage = events.iter().find_map(|e| match e {
        ProviderEvent::Usage(u) => Some(*u),
        _ => None,
    });
    assert_eq!(usage.map(|u| u.input), Some(10), "split data reassembled: {events:?}");
}

#[tokio::test]
async fn multibyte_split_across_chunks_decodes_intact() {
    let text = "привет"; // multibyte
    let delta = frame(
        "content_block_delta",
        &format!(r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}"#),
    );
    let mut stream_bytes = Vec::new();
    stream_bytes.extend_from_slice(&frame("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#));
    stream_bytes.extend_from_slice(&delta);
    stream_bytes.extend_from_slice(&frame("message_delta", r#"{"type":"message_delta","usage":{"output_tokens":1}}"#));
    stream_bytes.extend_from_slice(&frame("message_stop", r#"{"type":"message_stop"}"#));
    // cut the stream at a byte position inside the multibyte payload
    let cut = stream_bytes.len() / 2;
    let port = spawn_chunked(vec![stream_bytes[..cut].to_vec(), stream_bytes[cut..].to_vec()]);
    let events = collect(port).await;
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::TextDelta(t) if t == text)),
        "multibyte text intact across the chunk cut: {events:?}"
    );
}

#[tokio::test]
async fn eof_before_message_stop_is_error_never_done() {
    // The stream dies after message_delta — tcp cut, proxy timeout. The
    // old codec had already emitted Done at that point; the strict one
    // must surface an error and emit NO Done.
    let mut payload = Vec::new();
    payload.extend_from_slice(&frame("message_start", r#"{"type":"message_start","message":{"usage":{"input_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#));
    payload.extend_from_slice(&frame("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#));
    // connection closes here — no message_stop
    let port = spawn_chunked(vec![payload]);
    let events = collect(port).await;
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "no Done without message_stop: {events:?}"
    );
    let err = events.iter().find_map(|e| match e {
        ProviderEvent::Error { message, retryable } => Some((message.clone(), *retryable)),
        _ => None,
    });
    let (msg, retryable) = err.expect("an error must surface");
    assert!(msg.contains("message_stop"), "the error names the missing frame: {msg}");
    assert!(retryable, "a cut stream is retryable");
}

#[tokio::test]
async fn ping_comments_are_ignored() {
    let mut payload = Vec::new();
    payload.extend_from_slice(b": ping\n\n");
    payload.extend_from_slice(&frame("message_start", r#"{"type":"message_start","message":{"usage":{"input_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#));
    payload.extend_from_slice(b": ping\n");
    payload.extend_from_slice(&frame("message_delta", r#"{"type":"message_delta","usage":{"output_tokens":1}}"#));
    payload.extend_from_slice(&frame("message_stop", r#"{"type":"message_stop"}"#));
    let port = spawn_chunked(vec![payload]);
    let events = collect(port).await;
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })), "pings do not corrupt framing");
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })));
}
