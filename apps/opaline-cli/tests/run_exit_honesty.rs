//! O9-21: the one-shot `run` is honest about failure. Before the fix a
//! dead endpoint produced `[error]` lines and a turn closed as "error",
//! yet the process exited 0 — automation could not tell failure from
//! success. And the renderer was aborted mid-drain, so the usage tail
//! could be truncated. These tests pin both directions against the real
//! binary: failure exits non-zero, success exits zero with the complete
//! usage line.
//!
//! The success half runs against a minimal in-process SSE mock speaking
//! the exact OpenAI wire (deltas → finish → usage → DONE) — legitimate
//! scripting per the verification rules, since the edge under test is
//! OUR half of the wire, not provider caprice.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

fn opaline(config_dir: &Path, args: &[String]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_CONFIG_DIR", config_dir)
        .output()
        .expect("opaline binary runs")
}

fn run_args(workspace: &Path, base_url: &str) -> Vec<String> {
    vec![
        "run".into(),
        "--message".into(), "say hi".into(),
        "--workspace".into(), workspace.display().to_string(),
        "--base-url".into(), base_url.into(),
        "--mode".into(), "auto".into(),
    ]
}

/// A dead endpoint — nothing listens on TCP port 1 — used to produce the
/// exact failure shape a 401/dead-server run carries.
#[test]
fn dead_endpoint_exits_nonzero() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = opaline(&config, &run_args(&ws, "http://127.0.0.1:1/v1"));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a run against a dead endpoint must exit non-zero — automation depends on it.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("[error]") || stderr.contains("error") || stderr.contains("Error"),
        "the failure is visible, not silent: stdout {stdout} / stderr {stderr}"
    );
}

/// Serve canned OpenAI-SSE completions until the process exits. Every
/// connection gets the same scripted answer: one text delta, finish stop,
/// usage, DONE — the documented wire order.
fn spawn_sse_mock() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                let mut reader = BufReader::new(match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => return,
                });
                // Headers.
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("content-length:") {
                        content_length = lower["content-length:".len()..].trim().parse().unwrap_or(0);
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                // Body — read exactly content-length bytes.
                let mut body = vec![0u8; content_length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let events = concat!(
                    "data: {\"id\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello back\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"id\":\"mock\",\"choices\":[],\"usage\":{\"prompt_tokens\":17,\"completion_tokens\":3,\"total_tokens\":20}}\n\n",
                    "data: [DONE]\n\n",
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    events.len(),
                    events
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    port
}

#[test]
fn successful_run_exits_zero_with_the_full_usage_tail() {
    let port = spawn_sse_mock();
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let base = format!("http://127.0.0.1:{port}/v1");
    let out = opaline(&config, &run_args(&ws, &base));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "a successful run exits zero.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("hello back"), "the assistant text streamed: {stdout}");
    assert!(
        stdout.contains("in=17") && stdout.contains("out=3"),
        "the usage tail survived the drain — renderer.abort() used to truncate it: {stdout}"
    );
}
