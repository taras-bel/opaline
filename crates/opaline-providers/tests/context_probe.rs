//! The /props probe against the documented llama.cpp response shape: the
//! window comes from the server's own mouth, and every failure shape —
//! 404s (DMR), dead ports, schema drift — degrades to None rather than a
//! wrong window or a startup error.

use std::io::{Read, Write};
use std::net::TcpListener;

/// One-shot HTTP server: answers a single request with the given status
/// and body, then exits. Enough for a probe contract test.
fn serve_once(status: &str, body: &str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let status = status.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    port
}

#[tokio::test]
async fn probe_reads_llama_cpp_slot_context() {
    // The documented b13032 shape: default_generation_settings.n_ctx is
    // the slot context the server was actually started with.
    let body = r#"{
        "system_prompt": "",
        "default_generation_settings": {"params": {"temperature": 0.8}, "n_ctx": 8192},
        "total_slots": 1,
        "modalities": {"vision": false, "video": false, "audio": false}
    }"#;
    let port = serve_once("200 OK", body);
    let url = format!("http://127.0.0.1:{port}/v1");
    let window = opaline_providers::registry::probe_context_window(&url).await;
    assert_eq!(window, Some(8192), "the slot context is read out of the documented shape");
}

#[tokio::test]
async fn probe_degrades_on_404_schema_drift_and_death() {
    // DMR answers 404 — no props endpoint at all.
    let port = serve_once("404 Not Found", "not found");
    let window = opaline_providers::registry::probe_context_window(&format!("http://127.0.0.1:{port}/v1")).await;
    assert_eq!(window, None, "404 is simply no-knowledge, not a failure");

    // Schema drift: the field moves, vanishes, or goes non-positive.
    for body in [
        r#"{"default_generation_settings": {"params": {}}}"#,
        r#"{"default_generation_settings": {"n_ctx": 0}}"#,
        r#"{"something_else": true}"#,
        "not json at all",
    ] {
        let port = serve_once("200 OK", body);
        let window = opaline_providers::registry::probe_context_window(&format!("http://127.0.0.1:{port}/v1")).await;
        assert_eq!(window, None, "drifted shape {body:.40} degrades to None");
    }

    // A dead port: connection refused — must resolve fast, not hang.
    let start = std::time::Instant::now();
    let window = opaline_providers::registry::probe_context_window("http://127.0.0.1:1/v1").await;
    assert_eq!(window, None);
    assert!(start.elapsed() < std::time::Duration::from_secs(3), "refusal is fast: {:?}", start.elapsed());
}
