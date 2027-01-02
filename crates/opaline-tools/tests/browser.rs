//! Browser tools against the REAL obscura binary and a controlled local
//! server — no mocks. The JS-injected marker is the proof of a real
//! browser: a plain HTTP fetch never sees it, only a JS-executing engine
//! puts it in the DOM.

use opaline_tools::browser::*;
use opaline_tools::framework::{Tool, ToolContext};
use std::io::{Read, Write};
use std::net::TcpListener;

fn fixture_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => continue,
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let html = "<!doctype html><html><head><title>opaline-fixture</title></head><body>\
                <h1>static marker</h1><div id=\"injected\"></div>\
                <script>document.getElementById('injected').textContent = 'js-hydration-marker-xyzzy';</script>\
                </body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://127.0.0.1:{port}/")
}

fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
    let store = opaline_storage::Store::open_memory().unwrap();
    // The evidence table is FK-bound to sessions — insert silently fails
    // without the row, and cap_output degrades to no-spillover. drive()
    // ensures it in production; the harness must do it by hand.
    store.lock().execute(
        "INSERT INTO sessions (id, workspace, model, permission_mode, created_at, updated_at) VALUES ('s', 'w', 'm', 'ask', 0, 0)",
        [],
    ).unwrap();
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

#[tokio::test]
async fn fetch_returns_js_hydrated_markdown() {
    if resolve_browser().is_none() {
        eprintln!("obscura binary not installed — skipping (set OPALINE_BROWSER or install to %APPDATA%/opaline/bin)");
        return;
    }
    let url = fixture_server();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = BrowserFetch
        .execute(serde_json::json!({"url": url}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "fetch errored: {}", out.content);
    assert!(out.content.contains("static marker"), "static content present");
    assert!(
        out.content.contains("js-hydration-marker-xyzzy"),
        "JS-INJECTED content present — proof of a real browser engine, not an HTTP fetch: {}",
        out.content.chars().take(400).collect::<String>()
    );
}

#[tokio::test]
async fn screenshot_produces_a_real_png() {
    if resolve_browser().is_none() {
        eprintln!("obscura binary not installed — skipping");
        return;
    }
    let url = fixture_server();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = BrowserScreenshot
        .execute(serde_json::json!({"url": url}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "screenshot errored: {}", out.content);
    // The returned path exists, is nonempty, and is a PNG by magic bytes.
    let path_str = out.content.lines().next().unwrap().replace("screenshot captured: ", "");
    let path = path_str.split(' ').next().unwrap();
    let bytes = std::fs::read(path).expect("the cited file exists");
    assert!(bytes.len() > 200, "nonempty capture: {} bytes", bytes.len());
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "real PNG magic bytes");
}

#[tokio::test]
async fn eval_returns_page_facts() {
    if resolve_browser().is_none() {
        eprintln!("obscura binary not installed — skipping");
        return;
    }
    let url = fixture_server();
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = BrowserEval
        .execute(
            serde_json::json!({"url": url, "script": "document.title + '|' + document.getElementById('injected').textContent"}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "eval errored: {}", out.content);
    assert!(out.content.contains("opaline-fixture"), "the title crosses over: {}", out.content);
    assert!(out.content.contains("js-hydration-marker-xyzzy"), "the hydrated text is evaluable");
}
/// O4-20 wiring half: a page beyond the context cap must arrive CAPPED
/// with an evidence reference — the pre-fix code dumped the whole
/// document into the context window. Runs against the real browser
/// because the spillover only matters end-to-end.
#[tokio::test]
async fn a_large_page_is_capped_with_evidence_spillover() {
    if resolve_browser().is_none() {
        eprintln!("OPALINE-SKIP: obscura binary not installed — large-page spillover unverified");
        return;
    }
    // Serve a page whose text content comfortably exceeds SEARCH_CAP.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => continue,
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let mut body = String::from("<!doctype html><html><body>");
            for i in 0..4000 {
                body.push_str(&format!("<p>line-{i} of the large fixture document</p>"));
            }
            body.push_str("</body></html>");
            let response = format!(
                "HTTP/1.1 200 OK
Content-Type: text/html
Content-Length: {}
Connection: close

{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let url = format!("http://127.0.0.1:{port}/");
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ctx(&tmp);
    let out = BrowserFetch
        .execute(serde_json::json!({"url": url}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "fetch errored: {}", out.content.chars().take(300).collect::<String>());
    assert!(
        out.content.len() < 16 * 1024,
        "the context window is capped regardless of page size: {} bytes",
        out.content.len()
    );
    assert!(
        out.evidence.is_some(),
        "the whole document rides the evidence index, not the context: {:?}",
        out.evidence
    );
}
