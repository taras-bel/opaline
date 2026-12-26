//! SSE codec correctness for the OpenAI-compatible wire: the byte-level
//! frames a real server actually sends, not the idealized shape.
//!
//! Contract under test:
//! 1. CRLF line endings (`\r\n\r\n` event separators) parse exactly like LF —
//!    a strict-CRLF server used to hang the stream forever because the
//!    scanner only knew `\n\n`.
//! 2. A multibyte character split across two TCP chunks decodes intact —
//!    decoding is per-event, never per-chunk.
//! 3. EOF without `[DONE]` and without finish_reason is a retryable stream
//!    error, never silent success — partial tool-call arguments must not
//!    flow downstream as if complete.
//! 4. EOF without `[DONE]` but WITH finish_reason completes leniently —
//!    the generation was complete by definition, the server was merely
//!    sloppy about the sentinel.
//! 5. Multi-line `data:` frames concatenate with `\n` per the SSE spec.
//!
//! Socket-level fixture, no mocks of the codec itself: the bytes on the
//! wire ARE the test input.

use futures::StreamExt;
use opaline_providers::{CompletionRequest, Message, OpenAiCompatible, ProviderEvent};
use std::io::{Read, Write};
use std::net::TcpListener;

/// Spawn a one-response-at-a-time HTTP server that answers every request
/// with the scripted byte chunks, written in order with a small flush per
/// chunk (so chunk boundaries are real packet boundaries), then closes.
fn spawn_chunked(chunks: Vec<Vec<u8>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let chunks = chunks.clone();
            std::thread::spawn(move || {
                conn.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
                // Drain the request headers; the body is irrelevant to these tests.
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
                // Content-length drain: the request body must be consumed
                // or a large prompt payload can wedge the write side on
                // some TCP stacks. Best-effort, bounded.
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
                    // The delay makes chunk boundaries real: without it the
                    // OS coalesces the writes and the split-byte fixture
                    // proves nothing.
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                // Close WITHOUT any terminator — the truncation cases.
            });
        }
    });
    port
}

fn req() -> CompletionRequest {
    CompletionRequest {
        model: "test".into(),
        system: None,
        messages: vec![Message::user("hi")],
        tools: vec![],
        effort: None,
        max_tokens: None,
        temperature: None,
    }
}

async fn collect(port: u16) -> Vec<ProviderEvent> {
    let provider = OpenAiCompatible::new(format!("http://127.0.0.1:{port}/v1"), None);
    let mut stream = opaline_providers::Provider::stream_completion(&provider, req()).await.unwrap();
    let mut out = Vec::new();
    while let Some(ev) = stream.next().await {
        out.push(ev);
    }
    out
}

fn text_of(events: &[ProviderEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            ProviderEvent::TextDelta(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn sse_text_event(text: &str) -> String {
    format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"index\":0}}]}}\n\n")
}

#[tokio::test]
async fn crlf_frames_parse_like_lf() {
    // The strict-CRLF server shape: every line ends \r\n, events separate
    // with \r\n\r\n. Before the fix the scanner looked for \n\n only and
    // the buffer grew forever — no event ever parsed.
    let mut payload = String::new();
    payload.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"index\":0}]}\r\n\r\n");
    payload.push_str("data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"index\":0}]}\r\n\r\n");
    payload.push_str("data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\r\n\r\n");
    payload.push_str("data: [DONE]\r\n\r\n");
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    assert_eq!(text_of(&events), "hello world");
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "CRLF stream must reach Done: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })),
        "CRLF stream must not error: {events:?}"
    );
}

#[tokio::test]
async fn mixed_crlf_and_lf_in_one_stream() {
    // Real-world servers are sloppy: some frames LF, some CRLF.
    let mut payload = String::new();
    payload.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"a\"},\"index\":0}]}\n\n");
    payload.push_str("data: {\"choices\":[{\"delta\":{\"content\":\"b\"},\"index\":0}]}\r\n\r\n");
    payload.push_str("data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\n\n");
    payload.push_str("data: [DONE]\n\n");
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    assert_eq!(text_of(&events), "ab");
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })), "{events:?}");
}

#[tokio::test]
async fn cyrillic_split_across_tcp_chunks_decodes_intact() {
    // 'П' is 0xD0 0x9F in UTF-8. Splitting the two bytes across chunks
    // used to produce U+FFFD replacement characters regardless of what
    // followed, because decoding happened per-chunk through lossy.
    let event = sse_text_event("Привет");
    let event_bytes = event.into_bytes();
    // Find the byte index of the first 'П' byte inside the frame and
    // split there — the boundary lands mid-character by construction.
    let pos = event_bytes.windows(2).position(|w| w == [0xD0, 0x9F]).expect("cyrillic bytes present");
    let split = pos + 1; // between 0xD0 and 0x9F
    let first = event_bytes[..split].to_vec();
    let second = event_bytes[split..].to_vec();
    let tail = "data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".as_bytes().to_vec();
    let port = spawn_chunked(vec![first, second, tail]);
    let events = collect(port).await;
    assert_eq!(text_of(&events), "Привет", "split multibyte must decode intact");
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })), "{events:?}");
}

#[tokio::test]
async fn eof_without_done_or_finish_is_retryable_error() {
    // The truncation case: content streamed, then the socket dies — no
    // finish_reason, no [DONE]. Treating this as success meant partial
    // output passed for complete, and partial tool arguments EXECUTED.
    let payload = sse_text_event("partial answer that never completed");
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    let errors: Vec<&ProviderEvent> = events.iter().filter(|e| matches!(e, ProviderEvent::Error { .. })).collect();
    assert_eq!(errors.len(), 1, "exactly one terminal error expected: {events:?}");
    match errors[0] {
        ProviderEvent::Error { message, retryable } => {
            assert!(retryable, "truncation must be retryable");
            assert!(message.contains("truncated"), "error must name the cause: {message}");
        }
        _ => unreachable!(),
    }
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "truncated stream must never emit Done: {events:?}"
    );
}

#[tokio::test]
async fn eof_with_finish_but_no_done_complements_leniently() {
    // finish_reason means generation IS complete — a sloppy sentinel must
    // not cost the whole response.
    let mut payload = sse_text_event("complete answer");
    payload.push_str("data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\n\n");
    // Socket closes here — no [DONE].
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    assert_eq!(text_of(&events), "complete answer");
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Done { stop_reason } if stop_reason == "stop")),
        "lenient completion emits Done with the real finish reason: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })),
        "lenient completion must not error: {events:?}"
    );
}

#[tokio::test]
async fn multiline_data_concatenates_per_spec() {
    // The SSE spec joins multiple data: lines of one event with \n.
    // A server framing one JSON payload across two data lines must parse
    // as if it had sent one line.
    let json = "{\"choices\":[{\"delta\":{\"content\":\"joined\"},\"index\":0}]}";
    // The split must sit at a token boundary: the spec joins data lines
    // with a literal newline, and inside a JSON string a raw newline is
    // invalid — no real server frames there. Between tokens the newline
    // is ordinary JSON whitespace.
    let mid = json.find("[{\"delta\"").map(|i| i + 1).expect("token boundary");
    let frame = format!("data: {}\ndata: {}\n\n", &json[..mid], &json[mid..]);
    let mut payload = frame;
    payload.push_str("data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\n\n");
    payload.push_str("data: [DONE]\n\n");
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    assert_eq!(text_of(&events), "joined", "multi-line data: must concatenate: {events:?}");
}

#[tokio::test]
async fn truncated_tool_call_never_completes_cleanly() {
    // A tool call whose arguments stream dies mid-JSON: the socket closes
    // without finish or sentinel. The old codec yielded ToolCallEnd at
    // EOF and the runtime executed whatever fragment had accumulated.
    let mut payload = String::new();
    payload.push_str("data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"write_file\",\"arguments\":\"\"}}]},\"index\":0}]}\n\n");
    payload.push_str("data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\\\"x\"}}]},\"index\":0}]}\n\n");
    // EOF here — arguments mid-string, no finish, no [DONE].
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    assert!(
        events.iter().any(|e| matches!(e, ProviderEvent::Error { retryable: true, .. })),
        "truncated tool call must surface as retryable error: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })),
        "no Done on truncation: {events:?}"
    );
}

#[tokio::test]
async fn done_in_tail_of_buffer_terminates() {
    // [DONE] arriving in the same chunk as the final content — the scan
    // must process every complete frame in the buffer, not just the first.
    let mut payload = sse_text_event("tail");
    payload.push_str("data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}\n\n");
    payload.push_str("data: [DONE]\n\n");
    let port = spawn_chunked(vec![payload.into_bytes()]);
    let events = collect(port).await;
    assert_eq!(text_of(&events), "tail");
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::Done { .. })));
    assert!(!events.iter().any(|e| matches!(e, ProviderEvent::Error { .. })), "{events:?}");
}
