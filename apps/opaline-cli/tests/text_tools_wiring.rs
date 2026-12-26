//! End-to-end wiring of the text_tools fallback through the real CLI
//! (O4-01 part 4): `opaline run --text-tools` against a socket-level
//! scripted OpenAI server. The server is OUR half of the wire spec —
//! bytes it sends are the contract — and everything downstream of it
//! is the real product: provider registry, fallback wrapper, agent
//! loop, permission engine, and the write_file tool itself.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// One SSE frame carrying a content delta, json-escaped for real.
fn sse_delta(text: &str) -> String {
    let frame = serde_json::json!({"choices": [{"delta": {"content": text}, "index": 0}]});
    format!("data: {frame}\n\n")
}

fn sse_finish() -> String {
    let frame = serde_json::json!({"choices": [{"delta": {}, "index": 0, "finish_reason": "stop"}]});
    format!("data: {frame}\n\ndata: [DONE]\n\n")
}

/// Serve the scripted responses in order — request N gets response
/// min(N, len-1) — counting requests so assertions can reason about
/// how many completions the agent loop actually needed.
fn spawn_scripted(responses: Vec<String>) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let count2 = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let responses = responses.clone();
            let count = count2.clone();
            std::thread::spawn(move || {
                conn.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
                // Read the request properly: headers, then exactly
                // content-length body bytes — a half-drained body can
                // wedge the write side on some TCP stacks.
                let mut head = Vec::new();
                let mut buf = [0u8; 8192];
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
                let head_text = String::from_utf8_lossy(&head).to_lowercase();
                let content_length: usize = head_text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
                    .unwrap_or(0);
                // bytes of body already consumed with the head read
                let header_end = head.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let mut body_have = head.len() - header_end;
                let mut sink = [0u8; 8192];
                while body_have < content_length {
                    match conn.read(&mut sink) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body_have += n,
                    }
                }
                // Only completion requests consume the scripted sequence —
                // the runtime probes /props and fetches metadata on the
                // same base url, and answering those with script bytes
                // misaligns every response that follows (this exact bug
                // cost a debugging round when the harness was written).
                let request_line = head_text.lines().next().unwrap_or("").to_string();
                if !request_line.contains("completions") {
                    let payload = "HTTP/1.1 404 Not Found
content-length: 2

{}";
                    if conn.write_all(payload.as_bytes()).is_err() {
                        return;
                    }
                    conn.flush().ok();
                    return;
                }
                let n = count.fetch_add(1, Ordering::Relaxed);
                let body = responses.get(n).or_else(|| responses.last()).cloned().unwrap_or_default();
                let payload = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                conn.write_all(payload.as_bytes()).ok();
                conn.flush().ok();
            });
        }
    });
    (port, count)
}

fn opaline(workspace: &Path, port: u16, extra: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_opaline"));
    cmd.args([
        "run",
        "--workspace",
        workspace.to_str().unwrap(),
        "--mode",
        "auto",
        "--message",
        "write the proof file",
        "--base-url",
        &format!("http://127.0.0.1:{port}/v1"),
        "--model",
        "scripted",
    ])
    .args(extra)
    // the keychain migration must not touch the developer's real store
    .env("OPALINE_KEYCHAIN_SERVICE", format!("opaline-test-tt-{}", std::process::id()))
    .env("OPALINE_CONFIG_DIR", workspace.join("cfg"));
    cmd.output().expect("opaline binary runs")
}

fn tool_call_response() -> String {
    let markup = "<tool_call>{\"name\": \"write_file\", \"arguments\": {\"path\": \"proof.txt\", \"content\": \"wired end to end\"}}</tool_call>";
    format!("{}{}", sse_delta(markup), sse_finish())
}

fn plain_response() -> String {
    format!("{}{}", sse_delta("the file is written"), sse_finish())
}

#[test]
fn text_tools_true_executes_the_markup_call_for_real() {
    let tmp = tempfile::tempdir().unwrap();
    let (port, count) = spawn_scripted(vec![tool_call_response(), plain_response()]);
    let out = opaline(tmp.path(), port, &["--text-tools"]);
    assert!(
        out.status.success(),
        "run succeeds: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proof = tmp.path().join("proof.txt");
    assert!(
        proof.exists(),
        "the markup became a REAL write_file execution — registry, wrapper, agent loop, permission engine all in the chain"
    );
    assert_eq!(std::fs::read_to_string(proof).unwrap(), "wired end to end");
    assert_eq!(count.load(Ordering::Relaxed), 2, "exactly two completions: the call turn and the final answer");
}

#[test]
fn text_tools_false_passes_markup_through_as_inert_text() {
    let tmp = tempfile::tempdir().unwrap();
    let (port, _count) = spawn_scripted(vec![tool_call_response()]);
    let out = opaline(tmp.path(), port, &[]);
    assert!(out.status.success(), "run succeeds: {}", String::from_utf8_lossy(&out.stderr));
    assert!(
        !tmp.path().join("proof.txt").exists(),
        "without the fallback the markup is just text — no interception, no execution"
    );
}
