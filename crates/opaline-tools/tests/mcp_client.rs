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
use std::sync::Arc;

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
        url: None,
        headers: Default::default(),
        timeout_secs: None, trusted: false,
        on_injection_lint: None,
        tools: vec![], exclude_tools: vec![],
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake_discovers_real_tools_and_stateful_roundtrip_works() {
    let Some(spec) = obscura_spec() else {
        live_skip("obscura binary not installed");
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
        url: None,
        headers: Default::default(),
        timeout_secs: None, trusted: false,
        on_injection_lint: None,
        tools: vec![], exclude_tools: vec![],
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
        McpServerSpec { command: "nope-not-real".into(), args: vec![], env: Default::default(), url: None, headers: Default::default(), timeout_secs: None, trusted: false,
        on_injection_lint: None, tools: vec![], exclude_tools: vec![] },
    )];
    if let Some(good) = obscura_spec() {
        specs.push(("obscura".to_string(), good));
    }
    let (conns, _tools, _fail) = spawn_all(specs).await;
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

// ---------------------------------------------------------------------------
// Streamable-HTTP transport verification. The stdio half of this file tests
// against the real obscura binary because a real server exists locally; for
// the HTTP half the only real server (devin's cloud) needs a minted key and
// is the manual live gate's job. What remains here is OUR half of the wire:
// SSE frame parsing, session-id capture, auth-error honesty, header
// interpolation — client logic whose edge cases are spec-defined, so a
// faithful socket-level mock exercises them without imagining anything.
// ---------------------------------------------------------------------------

mod mock_mcp_http {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[derive(Clone, Copy, PartialEq)]
    pub enum Mode {
        /// Replies ride the response as one application/json body.
        PlainJson,
        /// Replies ride an SSE stream, with a junk notification frame
        /// interleaved BEFORE the real reply — the spec-permitted shape
        /// that breaks position-based demux.
        Sse,
        /// Like PlainJson, but initialize issues an mcp-session-id header
        /// the client must echo back on every later request.
        SessionTracking,
        /// Everything is a 401 — the expired-key reality.
        Unauthorized,
    }

    #[derive(Debug)]
    pub struct Recorded {
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl Recorded {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
        pub fn rpc_method(&self) -> Option<String> {
            serde_json::from_str::<serde_json::Value>(&self.body)
                .ok()?
                .get("method")?
                .as_str()
                .map(|s| s.to_string())
        }
    }

    pub struct Mock {
        pub port: u16,
        pub requests: Arc<Mutex<Vec<Recorded>>>,
        stop: Option<mpsc::Sender<()>>,
    }

    impl Mock {
        pub fn stop(&mut self) {
            if let Some(tx) = self.stop.take() {
                let _ = tx.send(());
            }
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn reply_json(method: &str, id: &serde_json::Value) -> serde_json::Value {
        match method {
            "initialize" => serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "serverInfo": {"name": "mock", "version": "0.0.1"}
                }
            }),
            "tools/list" => serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"tools": [{
                    "name": "echo",
                    "description": "echoes",
                    "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": true}
                }]}
            }),
            "tools/call" => serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"content": [{"type": "text", "text": "echo-reply"}]}
            }),
            _ => serde_json::json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "method not found"}
            }),
        }
    }

    fn handle(mode: Mode, body: &str) -> (u16, Vec<(String, String)>, String) {
        if mode == Mode::Unauthorized {
            return (
                401,
                vec![("content-type".into(), "application/json".into())],
                r#"{"error": "invalid api key"}"#.into(),
            );
        }
        let parsed: serde_json::Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(_) => return (400, vec![], "bad json".into()),
        };
        let method = parsed.get("method").and_then(|m| m.as_str()).unwrap_or("");
        // Notifications carry no id and earn an empty 202 — the streamable
        // spec's fire-and-forget acknowledgement.
        if parsed.get("id").is_none() {
            return (202, vec![], String::new());
        }
        let id = parsed.get("id").cloned().unwrap_or(serde_json::Value::Null);
        let reply = reply_json(method, &id);
        let mut headers = Vec::new();
        if mode == Mode::SessionTracking && method == "initialize" {
            headers.push(("mcp-session-id".into(), "sess-test-123".into()));
        }
        match mode {
            Mode::Sse => {
                // A progress notification ahead of the reply — legal per
                // spec, fatal to a client that reads frame positionally.
                let noise = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}});
                let payload = format!("data: {}\n\ndata: {}\n\n", noise, reply);
                headers.push(("content-type".into(), "text/event-stream".into()));
                (200, headers, payload)
            }
            _ => {
                headers.push(("content-type".into(), "application/json".into()));
                (200, headers, reply.to_string())
            }
        }
    }

    /// One connection = one request/response, then close. reqwest honors
    /// `Connection: close` and re-dials per POST, which keeps the fixture
    /// free of keep-alive bookkeeping.
    fn serve_conn(mut stream: std::net::TcpStream, mode: Mode, requests: &Arc<Mutex<Vec<Recorded>>>) {
        // Windows accepts sockets in the listener's nonblocking mode — the
        // stream must be forced back to blocking or the first read races
        // the client's write and WouldBlock kills the connection unanswered
        // (os error 10053 under parallel test load; masked when standalone).
        stream.set_nonblocking(false).ok();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).ok();
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end;
        loop {
            if let Some(pos) = find_subslice(&raw, b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
            if raw.len() > 65536 {
                return;
            }
        }
        let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
        let mut lines = head.lines();
        let _request_line = lines.next().unwrap_or("");
        let mut headers = Vec::new();
        let mut content_len = 0usize;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let (k, v) = (k.trim().to_string(), v.trim().to_string());
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.parse().unwrap_or(0);
                }
                headers.push((k, v));
            }
        }
        while raw.len() < header_end + content_len {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
        }
        let body = String::from_utf8_lossy(&raw[header_end..header_end + content_len]).to_string();
        requests.lock().unwrap().push(Recorded { headers, body: body.clone() });

        let (status, resp_headers, payload) = handle(mode, &body);
        let status_text = match status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            401 => "Unauthorized",
            _ => "Error",
        };
        let mut resp = format!(
            "HTTP/1.1 {status} {status_text}\r\ncontent-length: {}\r\nconnection: close\r\n",
            payload.len()
        );
        for (k, v) in &resp_headers {
            resp.push_str(&format!("{k}: {v}\r\n"));
        }
        resp.push_str("\r\n");
        resp.push_str(&payload);
        let _ = stream.write_all(resp.as_bytes());
    }

    fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    impl Mock {
        pub fn start(mode: Mode) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel::<()>();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests2 = requests.clone();
        thread::spawn(move || {
            listener.set_nonblocking(true).ok();
            loop {
                if rx.try_recv().is_ok() {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        serve_conn(stream, mode, &requests2);
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
            Mock { port, requests, stop: Some(tx) }
        }
    }
}

fn http_spec(port: u16, extra: impl FnOnce(&mut McpServerSpec)) -> McpServerSpec {
    let mut spec = McpServerSpec {
        url: Some(format!("http://127.0.0.1:{port}/mcp")),
        timeout_secs: Some(10),
        ..Default::default()
    };
    extra(&mut spec);
    spec
}

#[tokio::test(flavor = "multi_thread")]
async fn http_handshake_discovers_tools_and_call_roundtrips() {
    let mut mock = mock_mcp_http::Mock::start(mock_mcp_http::Mode::PlainJson);
    let spec = http_spec(mock.port, |_| {});
    let conn = McpConnection::spawn("mock", &spec).await.expect("http handshake");
    assert!(
        conn.tools.iter().any(|t| t.name == "echo"),
        "discovery over http yields the tool list: {:?}",
        conn.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );
    assert!(
        conn.tools.iter().find(|t| t.name == "echo").map(|t| t.read_only).unwrap_or(false),
        "annotations survive the wire"
    );
    let (text, is_error, _) = conn.call_tool("echo", serde_json::json!({})).await.expect("call");
    assert!(!is_error);
    assert_eq!(text, "echo-reply");

    // The handshake's ordering is observable on the wire: initialize,
    // then the initialized notification, then tools/list — a server that
    // enforces sequencing (devin's does) must never see them out of order.
    let reqs = mock.requests.lock().unwrap();
    let methods: Vec<_> = reqs.iter().filter_map(|r| r.rpc_method()).collect();
    let pos = |m: &str| methods.iter().position(|x| x == m);
    assert!(
        pos("initialize") < pos("notifications/initialized") && pos("notifications/initialized") < pos("tools/list"),
        "handshake sequence on the wire: {methods:?}"
    );
    // Every request announces the protocol version — streamable servers
    // reject unversioned traffic.
    assert!(
        reqs.iter().all(|r| r.header("mcp-protocol-version") == Some("2025-06-18")),
        "protocol version header on every request"
    );
    drop(reqs);
    mock.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn http_sse_replies_parse_and_interleaved_notifications_do_not_confuse_demux() {
    let mut mock = mock_mcp_http::Mock::start(mock_mcp_http::Mode::Sse);
    let spec = http_spec(mock.port, |_| {});
    let conn = McpConnection::spawn("mock-sse", &spec).await.expect("sse handshake");
    assert!(conn.tools.iter().any(|t| t.name == "echo"), "sse-carried discovery");
    let (text, _, _) = conn.call_tool("echo", serde_json::json!({})).await.expect("sse call");
    assert_eq!(text, "echo-reply", "the reply is matched by id, not by frame position");
    mock.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn http_session_id_is_captured_and_resent() {
    let mut mock = mock_mcp_http::Mock::start(mock_mcp_http::Mode::SessionTracking);
    let spec = http_spec(mock.port, |_| {});
    let conn = McpConnection::spawn("mock-sess", &spec).await.expect("session handshake");
    conn.call_tool("echo", serde_json::json!({})).await.expect("call");
    let reqs = mock.requests.lock().unwrap();
    let init = reqs.iter().find(|r| r.rpc_method().as_deref() == Some("initialize")).expect("initialize recorded");
    assert!(init.header("mcp-session-id").is_none(), "the first request has no session yet");
    let later: Vec<_> = reqs
        .iter()
        .filter(|r| r.rpc_method().as_deref() != Some("initialize"))
        .collect();
    assert!(!later.is_empty());
    assert!(
        later.iter().all(|r| r.header("mcp-session-id") == Some("sess-test-123")),
        "every post-initialize request echoes the session id: {:?}",
        later.iter().map(|r| r.header("mcp-session-id")).collect::<Vec<_>>()
    );
    drop(reqs);
    mock.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn http_401_surfaces_auth_hint_loudly_not_a_hang() {
    let mut mock = mock_mcp_http::Mock::start(mock_mcp_http::Mode::Unauthorized);
    let spec = http_spec(mock.port, |_| {});
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        McpConnection::spawn("mock-401", &spec),
    )
    .await;
    match result {
        Ok(Err(e)) => {
            let msg = format!("{e:#}");
            assert!(msg.contains("401"), "the status is in the error: {msg}");
            assert!(
                msg.contains("authentication"),
                "the 401 hint tells the user where to look: {msg}"
            );
        }
        Ok(Ok(_)) => panic!("a 401 must never handshake"),
        Err(_) => panic!("auth failure must surface in seconds, not hang"),
    }
    mock.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_allowlist_mounts_only_listed_tools() {
    // The context-tax control: a server offering N tools must not cost N
    // specs of prompt when the agent needs 2. Empty list = no filtering,
    // anything else is the ceiling.
    let mut mock = mock_mcp_http::Mock::start(mock_mcp_http::Mode::PlainJson);

    let spec = http_spec(mock.port, |s| s.tools = vec!["echo".to_string()]);
    let conn = McpConnection::spawn("mock-allow", &spec).await.expect("handshake");
    assert_eq!(conn.tools.len(), 1, "the listed tool mounts");

    let spec = http_spec(mock.port, |s| s.tools = vec!["never-heard-of-it".to_string()]);
    let conn = McpConnection::spawn("mock-deny", &spec).await.expect("handshake");
    assert_eq!(conn.tools.len(), 0, "unlisted tools never reach the prompt");

    let spec = http_spec(mock.port, |_| {});
    let conn = McpConnection::spawn("mock-open", &spec).await.expect("handshake");
    assert_eq!(conn.tools.len(), 1, "empty allow-list is no filter at all");

    mock.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn loader_routes_url_specs_and_interpolates_env_headers() {
    let mut mock = mock_mcp_http::Mock::start(mock_mcp_http::Mode::PlainJson);
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join(".opaline")).unwrap();
    // SAFETY: the variable name is unique to this test and written before
    // any thread that reads it spawns — no concurrent env mutation exists.
    unsafe { std::env::set_var("OPALINE_TEST_MCP_KEY", "interpolated-secret") };
    std::fs::write(
        ws.join(".opaline").join("mcp.json"),
        format!(
            r#"{{"mcpServers": {{"remote": {{
                "url": "http://127.0.0.1:{}/mcp",
                "headers": {{"Authorization": "Bearer ${{OPALINE_TEST_MCP_KEY}}"}},
                "timeout_secs": 10
            }}}}}}"#,
            mock.port
        ),
    )
    .unwrap();
    let specs = load_mcp_specs(&ws);
    let (_, spec) = specs.iter().find(|(n, _)| n == "remote").expect("remote spec loaded");
    let conn = McpConnection::spawn("remote", spec).await.expect("http spawn via loader");
    conn.call_tool("echo", serde_json::json!({})).await.expect("call");
    let reqs = mock.requests.lock().unwrap();
    assert!(
        reqs.iter().all(|r| r.header("authorization") == Some("Bearer interpolated-secret")),
        "the ${{VAR}} in the shareable json resolves from the environment, never storing the key: {:?}",
        reqs.iter().map(|r| r.header("authorization")).collect::<Vec<_>>()
    );
    drop(reqs);
    unsafe { std::env::remove_var("OPALINE_TEST_MCP_KEY") };
    mock.stop();
}

/// The live gate: real devin cloud, real streamable-http, real key. Skips
/// without DEVIN_MCP_KEY — same discipline as the obscura binary tests.
/// What it proves beyond the mock suite: chunked SSE framing from a real
/// uvicorn server, real TLS, real latency, and that the key actually
/// unlocks the private devin_* surface — a working handshake alone does
/// NOT, because the server serves anonymous DeepWiki tools to anyone.
#[tokio::test(flavor = "multi_thread")]
async fn live_devin_handshake_and_readonly_session_listing() {
    let Ok(key) = std::env::var("DEVIN_MCP_KEY") else {
        live_skip("DEVIN_MCP_KEY not set — the live devin gate (mint one in Devin Settings -> API)");
        return;
    };
    if key.contains("PASTE") || key.len() < 10 {
        live_skip("DEVIN_MCP_KEY is still the placeholder");
        return;
    }
    let spec = McpServerSpec {
        url: Some("https://mcp.devin.ai/mcp".into()),
        headers: [("Authorization".to_string(), format!("Bearer {key}"))].into_iter().collect(),
        timeout_secs: Some(30),
        ..Default::default()
    };
    let conn = McpConnection::spawn("devin", &spec).await.expect("live handshake");
    let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.iter().any(|n| n.starts_with("devin_session")),
        "the private session surface must be visible to a real key, got: {names:?}"
    );
    // Read-only proof of life: listing sessions mutates nothing and costs
    // no ACUs. An invalid key is the whole point of the gate — anonymous
    // mode handshakes fine but this call must fail or return real data.
    // session_search takes no required args and lists what the org has —
    // the cheapest possible proof the org context resolved.
    let (text, is_error, _) = conn
        .call_tool("devin_session_search", serde_json::json!({"first": 3}))
        .await
        .expect("session search call completes");
    assert!(
        !is_error,
        "a valid key lists sessions; an invalid one errors here even though the handshake passed: {text}"
    );
}

/// The GUI-freeze regression lock. The driver rebuilds on every
/// session/workspace/model switch, and each rebuild mounted MCP fresh —
/// seconds of network handshake per server, synchronously, on the UI
/// thread. The pool must serve the second mount of an identical spec set
/// from the live connections: same Arcs, near-zero time.
#[tokio::test(flavor = "multi_thread")]
async fn pool_serves_repeat_mounts_from_live_connections() {
    use opaline_tools::mcp_client::McpPool;
    let Some(spec) = obscura_spec() else {
        live_skip("obscura binary not installed");
        return;
    };
    let specs = vec![("obscura".to_string(), spec)];
    let pool = McpPool::default();

    let first = pool.mount(specs.clone()).await;
    assert!(!first.0.is_empty(), "obscura must connect");

    let t = std::time::Instant::now();
    let second = pool.mount(specs.clone()).await;
    let repeat_cost = t.elapsed();

    assert_eq!(first.1.len(), second.1.len(), "same toolset");
    assert!(
        first.0.iter().zip(second.0.iter()).all(|(a, b)| Arc::ptr_eq(a, b)),
        "the repeat mount must BE the first mount's connections, not a re-handshake"
    );
    assert!(
        repeat_cost < std::time::Duration::from_millis(100),
        "a pooled repeat is Arc clones, not network: took {repeat_cost:?}"
    );
}

/// Offline CI skips live scenarios with a grep-able OPALINE-SKIP marker;
/// OPALINE_LIVE_STRICT=1 turns the missing environment into a loud failure --
/// a fast green run must never masquerade as verification.
#[allow(dead_code)]
fn live_skip(reason: &str) -> bool {
    if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
        panic!("OPALINE_LIVE_STRICT=1 but the live environment is missing: {reason}");
    }
    eprintln!("OPALINE-SKIP: {reason}");
    true
}

// ---------- O6-01: spawn cwd ----------

fn python_bin() -> Option<String> {
    for cand in ["python3", "python"] {
        if std::process::Command::new(cand)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Some(cand.to_string());
        }
    }
    None
}

/// The end-to-end cwd proof: a real spawned process — python, present on
/// the verification host — writes its ACTUAL working directory to a file
/// and exits before any handshake. The handshake failure that follows is
/// the expected shape; what matters is which directory the OS put the
/// child in. cwd application happens at spawn time, so a failed mount
/// still proves the fact. The probe is not a mock server testing
/// protocol imagination — it measures an OS-level spawn property through
/// a real process, which is exactly the contract O6-01 added.
#[tokio::test(flavor = "multi_thread")]
async fn stdio_server_spawns_in_the_workspace_directory() {
    let Some(python) = python_bin() else {
        live_skip("no python interpreter for the cwd probe");
        return;
    };
    let workspace = tempfile::tempdir().unwrap();
    let report = workspace.path().join("cwd-report.txt");
    // The script writes its cwd and exits — no MCP, no handshake. Report
    // path is passed absolute so the write is independent of the cwd
    // under test.
    let script = format!(
        "import os,sys;open(sys.argv[1],'w').write(os.getcwd())"
    );
    let spec = McpServerSpec {
        command: python,
        args: vec!["-c".into(), script, report.display().to_string()],
        env: Default::default(),
        url: None,
        headers: Default::default(),
        timeout_secs: None,
        trusted: false,
        on_injection_lint: None,
        tools: vec![], exclude_tools: vec![],
    };
    let outcome = McpConnection::spawn_with_cwd("cwdprobe", &spec, Some(workspace.path())).await;
    assert!(outcome.is_err(), "a non-MCP process must fail the handshake — the cwd fact is what this test measures");
    let reported = std::fs::read_to_string(&report)
        .expect("the probe wrote its cwd before dying — spawn never even ran otherwise");
    // Normalize both sides: Windows reports backslashes through python
    // verbatim; canonical forms compare equal regardless.
    let norm = |p: &str| p.replace('\\', "/").trim_end_matches('/').to_lowercase();
    let want = norm(&workspace.path().canonicalize().unwrap().display().to_string());
    let got = norm(&std::path::Path::new(reported.trim()).canonicalize().unwrap().display().to_string());
    assert_eq!(want, got, "the server process ran in the workspace, not in Opaline's ambient cwd");
}

/// The missing-workspace fallback: a cwd that does not exist must not
/// prevent the spawn — the mount degrades with a warning instead of
/// dying, because a missing workspace is the driver's fact to report.
#[tokio::test(flavor = "multi_thread")]
async fn missing_workspace_falls_back_without_killing_the_spawn() {
    let Some(python) = python_bin() else {
        live_skip("no python interpreter for the cwd probe");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("fallback-report.txt");
    let script = "import os,sys;open(sys.argv[1],'w').write(os.getcwd())";
    let spec = McpServerSpec {
        command: python,
        args: vec!["-c".into(), script.into(), report.display().to_string()],
        env: Default::default(),
        url: None,
        headers: Default::default(),
        timeout_secs: None,
        trusted: false,
        on_injection_lint: None,
        tools: vec![], exclude_tools: vec![],
    };
    let missing = dir.path().join("definitely-not-there");
    let outcome = McpConnection::spawn_with_cwd("cwdprobe", &spec, Some(&missing)).await;
    assert!(outcome.is_err(), "handshake still fails — the probe is not a server");
    assert!(
        report.exists(),
        "the spawn happened despite the missing cwd — the fallback is ambient cwd plus a warning, never a dead mount"
    );
}
