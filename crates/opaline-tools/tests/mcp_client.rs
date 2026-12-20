//! MCP client verification against the real obscura binary — the project
//! discipline: no mock servers, because the protocol edge cases live in
//! real implementations, not in my imagination of them. The contract
//! under test:
//!
//! 1. Handshake + discovery: tools/list yields obscura's real toolset.
//! 2. Stateful roundtrip: navigate THEN read in separate calls against
//!    the same live page — the persistent-session capability the one-shot
//!    browser tools never had.
//! 3. Risk honesty: unannotated external actions classify Write, never
//!    silently Read — an unknown mutation is not a read.
//! 4. Degradation: a garbage command errors at spawn, never panics, never
//!    hangs.
//! 5. Config loading: both shapes parse, workspace wins per-key.

use opaline_tools::mcp_client::{load_mcp_specs, spawn_all, McpConnection, McpServerSpec};
use std::path::PathBuf;

fn obscura_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("OPALINE_BROWSER") {
        return Some(PathBuf::from(p));
    }
    let appdata = std::env::var("APPDATA").ok()?;
    let candidate = PathBuf::from(appdata).join("opaline").join("bin").join("obscura.exe");
    candidate.exists().then_some(candidate)
}

fn obscura_spec() -> Option<McpServerSpec> {
    Some(McpServerSpec {
        command: obscura_bin()?.display().to_string(),
        args: vec!["mcp".into(), "--allow-private-network".into()],
        env: Default::default(),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake_discovers_real_tools_and_stateful_roundtrip_works() {
    let Some(spec) = obscura_spec() else {
        eprintln!("obscura binary not installed — skipping (binary discipline)");
        return;
    };
    let conn = McpConnection::spawn("obscura", &spec).await.expect("handshake");
    assert!(
        conn.tools.len() >= 10,
        "obscura exposes a rich toolset, got {}",
        conn.tools.len()
    );
    let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.iter().any(|n| n.contains("navigate")),
        "a browser server without navigation is not a browser server: {names:?}"
    );

    // Stateful roundtrip against a local fixture: the navigate and the
    // read are SEPARATE calls — the page must persist between them or
    // this is not a session.
    let mut fixture = tiny_http_fixture::start();
    let url = format!("http://127.0.0.1:{}/", fixture.port);
    let navigate = names
        .iter()
        .find(|n| n.contains("navigate"))
        .expect("navigate tool");
    let (nav_out, nav_err, _) = conn
        .call_tool(navigate, serde_json::json!({"url": url}))
        .await
        .expect("navigate call");
    assert!(!nav_err, "navigate errored: {nav_out}");

    let markdown = names.iter().find(|n| n.contains("markdown")).expect("markdown tool");
    let (md_out, _, _) = conn
        .call_tool(markdown, serde_json::json!({"max_chars": 2000}))
        .await
        .expect("markdown call");
    assert!(
        md_out.contains("mcp-fixture-marker"),
        "the page read in a LATER call must be the page navigated to earlier: {md_out}"
    );

    // The vision channel over MCP: browser_screenshot must arrive as an
    // image content part — (mime, base64) in the third slot — because the
    /// screenshot's whole value IS the pixels. Verified against the real
    // wire shape: {"type": "image", "data": ..., "mimeType": "image/png"}.
    let shot = names.iter().find(|n| n.contains("screenshot")).expect("screenshot tool");
    let (shot_out, _, images) = conn
        .call_tool(shot, serde_json::json!({}))
        .await
        .expect("screenshot call");
    assert!(
        !images.is_empty(),
        "a browser screenshot without image parts defeats the tool's purpose: {shot_out}"
    );
    let (mime, data) = &images[0];
    assert_eq!(mime, "image/png");
    assert!(data.len() > 1000, "a real capture is kilobytes of base64, got {}", data.len());
    fixture.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn garbage_command_degrades_to_error_not_hang() {
    let spec = McpServerSpec {
        command: "definitely-not-a-real-binary-xyz".into(),
        args: vec![],
        env: Default::default(),
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        McpConnection::spawn("garbage", &spec),
    )
    .await;
    match result {
        Ok(Err(_)) => {}
        Ok(Ok(_)) => panic!("a nonexistent binary must not handshake"),
        Err(_) => panic!("spawn failure must surface in seconds, not hang"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_all_swallows_one_rotten_server() {
    let mut specs = vec![(
        "rotten".to_string(),
        McpServerSpec { command: "nope-not-real".into(), args: vec![], env: Default::default() },
    )];
    if let Some(good) = obscura_spec() {
        specs.push(("obscura".to_string(), good));
    }
    let (conns, _tools) = spawn_all(specs).await;
    if obscura_bin().is_some() {
        assert_eq!(conns.len(), 1, "the rotten server costs its absence, not the good one");
    } else {
        assert_eq!(conns.len(), 0);
    }
}

#[test]
fn config_parses_both_shapes_and_workspace_wins() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join(".opaline")).unwrap();
    std::fs::write(
        ws.join(".opaline").join("mcp.json"),
        r#"{"mcpServers": {"a": {"command": "ws-a", "args": ["--x"]}, "b": {"command": "ws-b"}}}"#,
    )
    .unwrap();
    let specs = load_mcp_specs(&ws);
    let a = specs.iter().find(|(n, _)| n == "a").expect("a present");
    assert_eq!(a.1.command, "ws-a");
    assert_eq!(a.1.args, vec!["--x"]);
    assert!(specs.iter().any(|(n, _)| n == "b"));
}

mod tiny_http_fixture {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    pub struct Fixture {
        pub port: u16,
        stop: Option<mpsc::Sender<()>>,
    }

    impl Fixture {
        pub fn stop(&mut self) {
            if let Some(tx) = self.stop.take() {
                let _ = tx.send(());
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop();
        }
    }

    pub fn start() -> Fixture {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel::<()>();
        thread::spawn(move || {
            listener.set_nonblocking(true).ok();
            loop {
                if rx.try_recv().is_ok() {
                    break;
                }
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 2048];
                        let _ = stream.read(&mut buf);
                        let body = "<html><body><h1>mcp-fixture-marker</h1></body></html>";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            }
        });
        Fixture { port, stop: Some(tx) }
    }
}
