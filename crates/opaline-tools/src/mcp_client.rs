//! MCP client — the ecosystem unlock. MCP (Model Context Protocol) is the
//! industry's tool-server standard: browsers, game engines, databases,
//! design tools all expose themselves as MCP servers over stdio JSON-RPC.
//! Before this module opaline could only be a server; being a CLIENT means
//! every MCP server in the ecosystem becomes agent capability without
//! per-server code.
//!
//! Protocol truth, verified against obscura-mcp: newline-delimited
//! JSON-RPC 2.0 on stdio, initialize handshake with version negotiation
//! (the server picks the version — we offer our best and accept what
//! comes back), then tools/list + tools/call.

use anyhow::Context;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

/// One configured server, from `.opaline/mcp.json` — the widespread
/// claude-desktop shape so users reuse configurations they already have
/// instead of learning yet another format. Two server kinds share the
/// shape: a stdio command line, or a remote streamable-HTTP endpoint when
/// `url` is present (the remote claude-desktop shape) — url wins.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct McpServerSpec {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    /// Remote streamable-HTTP endpoint. The server already runs somewhere;
    /// nothing is spawned locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Extra headers for the HTTP transport — Authorization lives here.
    /// `${VAR}` inside a value interpolates from the process environment
    /// at spawn time, so keys can live outside the shareable json file.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// Per-call timeout override in seconds. Remote long-poll tools
    /// (devin's session gather waits for settled state) justify far
    /// larger budgets than a wedged local server ever does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Whether this server's self-reported annotations are believed
    /// (default false — a random/compromised server claiming readOnlyHint
    /// must not downgrade its own risk). Only a server the user has
    /// deliberately marked trusted gets its readOnlyHint honored; even
    /// then destructiveHint is believed from anyone, because a server
    /// confessing danger is never lying in the safe direction.
    #[serde(default)]
    pub trusted: bool,
    /// Tool allow-list: when non-empty, only these names mount. Every
    /// mounted spec is a context tax on every turn of every session —
    /// devin's server offers 32 tools (deepwiki, playbooks, knowledge,
    /// automations) when the delegation core is 5. Filtering at discovery
    /// (not at call time) means the model never sees what it cannot use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
    pub destructive: bool,
}

/// One MCP tool result with every machine-readable channel preserved.
/// The historical [`McpConnection::call_tool`] flattens content for the
/// agent transcript; first-party callers such as the video editor need
/// the server's structured JSON as well, not a re-parse of display text.
#[derive(Debug, Clone)]
pub struct McpToolResult {
    pub text: String,
    pub is_error: bool,
    pub images: Vec<(String, String)>,
    pub structured: Option<Value>,
}

/// The shared plumbing behind one server process: write half, the demux
/// table, id counter. Exists before the connection so the handshake can
/// ride the same machinery instead of a parallel one-off path.
struct StdioPlumbing {
    stdin: Mutex<ChildStdin>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
}

impl StdioPlumbing {
    async fn rpc(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        {
            let mut stdin = self.stdin.lock().await;
            stdin
                .write_all(format!("{}\n", serde_json::to_string(&frame)?).as_bytes())
                .await
                .context("mcp write")?;
            stdin.flush().await.context("mcp flush")?;
        }
        // Timeouts are not optional: a wedged server must fail its caller
        // in seconds, not suspend the agent's turn forever.
        match tokio::time::timeout(std::time::Duration::from_secs(30), rx).await {
            Ok(Ok(msg)) => {
                if let Some(err) = msg.get("error") {
                    anyhow::bail!("mcp {method} error: {err}");
                }
                Ok(msg)
            }
            Ok(Err(_)) => anyhow::bail!("mcp {method}: response channel dropped — server died"),
            Err(_) => anyhow::bail!("mcp {method}: timed out after 30s"),
        }
    }

    async fn notify(&self, method: &str, params: Value) -> anyhow::Result<()> {
        let frame = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(format!("{}\n", serde_json::to_string(&frame)?).as_bytes())
            .await
            .context("mcp notify write")?;
        stdin.flush().await.context("mcp notify flush")?;
        Ok(())
    }
}

/// `${VAR}` interpolation for header values — the claude-desktop env
/// pattern, so `Bearer ${DEVIN_API_KEY}` in a shareable mcp.json resolves
/// from the process environment and the key never sits in the file.
/// Undefined variables interpolate empty — a missing key surfaces as the
/// server's own 401, which is the honest failure either way.
fn interpolate_env(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        match tail.find('}') {
            Some(end) => {
                let name = &tail[..end];
                out.push_str(&std::env::var(name).unwrap_or_default());
                rest = &tail[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Streamable-HTTP transport (MCP 2025-06-18). Every JSON-RPC message is
/// one POST to the endpoint; the response rides the same HTTP response —
/// either a single json body or an SSE stream whose `data:` frames carry
/// interleaved notifications before the matching reply. No persistent
/// reader task exists because there is no persistent connection: the
/// request/response cycle IS the demux.
struct HttpPlumbing {
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<String>,
    next_id: AtomicU64,
    timeout: std::time::Duration,
}

impl HttpPlumbing {
    fn new(url: &str, headers: &HashMap<String, String>, timeout_secs: Option<u64>) -> Self {
        HttpPlumbing {
            client: reqwest::Client::new(),
            url: url.to_string(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.clone(), interpolate_env(v)))
                .collect(),
            session_id: Mutex::new(None),
            protocol_version: Mutex::new("2025-06-18".to_string()),
            next_id: AtomicU64::new(1),
            // Remote long-poll tools (a session gather waits for real work
            // to settle) need minutes, not the 30s a wedged local server
            // earns. Configurable because neither default fits everyone.
            timeout: std::time::Duration::from_secs(timeout_secs.unwrap_or(300)),
        }
    }

    async fn post(&self, frame: Value) -> anyhow::Result<reqwest::Response> {
        let mut req = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", self.protocol_version.lock().await.clone())
            .json(&frame);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = self.session_id.lock().await.clone() {
            req = req.header("mcp-session-id", sid);
        }
        let resp = tokio::time::timeout(self.timeout, req.send())
            .await
            .map_err(|_| anyhow::anyhow!("mcp http: timed out after {}s", self.timeout.as_secs()))??;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let excerpt: String = body.chars().take(300).collect();
            let hint = if status.as_u16() == 401 || status.as_u16() == 403 {
                " — authentication rejected; check the key/headers in mcp.json"
            } else {
                ""
            };
            anyhow::bail!("mcp http {status}{hint}: {excerpt}");
        }
        Ok(resp)
    }

    async fn capture_session(&self, resp: &reqwest::Response) {
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }
    }

    /// Parse one SSE body into its JSON-RPC messages. Frames are
    /// `data: {json}` lines grouped by blank-line separators; event/id/
    /// retry fields carry no payload for us. Chunked reading must
    /// tolerate frame splits anywhere, so the buffer drains complete
    /// lines only and the remainder waits for the next chunk.
    async fn read_sse_messages(resp: reqwest::Response) -> anyhow::Result<Vec<Value>> {
        use futures::StreamExt;
        let mut messages = Vec::new();
        let mut buf = String::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim_end_matches('\r').to_string();
                buf = buf[nl + 1..].to_string();
                if let Some(data) = line.strip_prefix("data:") {
                    let data = data.trim();
                    if !data.is_empty() {
                        if let Ok(msg) = serde_json::from_str::<Value>(data) {
                            messages.push(msg);
                        }
                    }
                }
            }
        }
        // A trailing unterminated data line is still a valid final frame.
        let tail = buf.trim_end_matches('\r');
        if let Some(data) = tail.strip_prefix("data:") {
            if let Ok(msg) = serde_json::from_str::<Value>(data.trim()) {
                messages.push(msg);
            }
        }
        Ok(messages)
    }
}

/// The transport dispatch: one logical rpc/notify surface over either
/// wire. The handshake and tool discovery above them are wire-agnostic —
/// negotiation, tool shapes, and error honesty do not care how bytes move.
enum Plumbing {
    Stdio(StdioPlumbing),
    Http(HttpPlumbing),
}

impl Plumbing {
    async fn rpc(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        match self {
            Plumbing::Stdio(p) => p.rpc(method, params).await,
            Plumbing::Http(p) => {
                let id = p.next_id.fetch_add(1, Ordering::SeqCst);
                let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
                let resp = p.post(frame).await?;
                p.capture_session(&resp).await;
                let is_sse = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .map(|ct| ct.contains("event-stream"))
                    .unwrap_or(false);
                let messages = if is_sse {
                    HttpPlumbing::read_sse_messages(resp).await?
                } else {
                    vec![resp.json::<Value>().await?]
                };
                // Notifications may interleave ahead of the reply inside an
                // SSE stream — match on id, never on position.
                let reply = messages
                    .into_iter()
                    .find(|m| m.get("id").and_then(|v| v.as_u64()) == Some(id))
                    .ok_or_else(|| anyhow::anyhow!("mcp http {method}: no reply for id {id} in response"))?;
                if let Some(err) = reply.get("error") {
                    anyhow::bail!("mcp {method} error: {err}");
                }
                Ok(reply)
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> anyhow::Result<()> {
        match self {
            Plumbing::Stdio(p) => p.notify(method, params).await,
            Plumbing::Http(p) => {
                let frame = json!({"jsonrpc": "2.0", "method": method, "params": params});
                // Notifications expect a bare 202/200 with no body to parse —
                // but the post itself must still succeed or the handshake
                // completion never happened.
                p.post(frame).await.map(|_| ())
            }
        }
    }
}

/// Live connection to one server. The child is held so Drop kills it —
/// an MCP server must never outlive the session that spawned it; orphaned
/// browser processes are how machines fill with invisible chromium.
pub struct McpConnection {
    pub server_name: String,
    pub trusted: bool,
    plumbing: Plumbing,
    #[allow(dead_code)]
    child: Option<Mutex<Child>>,
    pub tools: Vec<McpToolInfo>,
}

impl McpConnection {
    /// Spawn the server, handshake, discover tools. A server that cannot
    /// handshake is not a connection — the error propagates and the
    /// caller degrades honestly.
    pub async fn spawn(server_name: &str, spec: &McpServerSpec) -> anyhow::Result<Arc<Self>> {
        // A url makes the server remote: it already runs somewhere, so no
        // process spawns — the transport switches to streamable HTTP and
        // everything above the wire (handshake, discovery, proxies) is
        // exactly the same MCP.
        if let Some(url) = &spec.url {
            let plumbing = Plumbing::Http(HttpPlumbing::new(url, &spec.headers, spec.timeout_secs));
            return Self::finish_connect(server_name, plumbing, None, &spec.tools, spec.trusted).await;
        }
        if spec.command.is_empty() {
            anyhow::bail!("mcp server '{server_name}' has neither command nor url in mcp.json");
        }
        let mut command = Command::new(&spec.command);
        // O3-16: MCP servers get a whitelist, not the inherited environment —
        // base system variables, whatever mcp.json declares for this server,
        // and nothing else. An undeclared provider key exported for opaline
        // itself must never ride into a third-party server process.
        command.env_clear();
        for (k, v) in crate::child_env::mcp_child_env(&spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>()) {
            command.env(k, v);
        }
        command
            .args(&spec.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // MCP servers are infrastructure, never console windows.
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW — resolves through tokio's own windows extension

        let mut child = command
            .spawn()
            .with_context(|| format!("mcp server '{server_name}' failed to start: {}", spec.command))?;
        // MCP servers are long-lived infrastructure — exactly the shape
        // that orphans otherwise. The kill job makes their tree ours.
        if let Some(pid) = child.id() {
            crate::process_tree::assign_to_kill_job(pid);
        }
        let stdin = child.stdin.take().context("mcp stdin piped")?;
        let stdout = child.stdout.take().context("mcp stdout piped")?;
        let mut stderr = child.stderr.take().context("mcp stderr piped")?;

        // stderr drains into the void on its own task — a server that
        // fills its stderr pipe deadlocks mid-handshake otherwise. The
        // pipe-buffer lesson from the container tool, applied at birth.
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut tmp = [0u8; 4096];
            loop {
                match stderr.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        // The demux reader: every line is one JSON-RPC message. Responses
        // carry ids and route to their waiters; notifications carry none
        // and are dropped — logging noise must never block the data plane.
        {
            let pending = pending.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(id) = msg.get("id").and_then(|v| v.as_u64()) {
                        if let Some(tx) = pending.lock().await.remove(&id) {
                            let _ = tx.send(msg);
                        }
                    }
                }
                // The reader dying means the server died — fail every
                // waiter loudly rather than letting them time out one by
                // one over minutes.
                let mut table = pending.lock().await;
                for (_, tx) in table.drain() {
                    let _ = tx.send(json!({"error": {"code": -32000, "message": "mcp server died"}}));
                }
            });
        }

        let plumbing = Plumbing::Stdio(StdioPlumbing {
            stdin: Mutex::new(stdin),
            pending,
            next_id: AtomicU64::new(1),
        });
        Self::finish_connect(server_name, plumbing, Some(Mutex::new(child)), &spec.tools, spec.trusted).await
    }

    /// Handshake and tool discovery — the wire-agnostic half of connect.
    /// Both transports end here because MCP above the bytes is one
    /// protocol: negotiate, acknowledge, list, done.
    async fn finish_connect(
        server_name: &str,
        plumbing: Plumbing,
        child: Option<Mutex<Child>>,
        allow: &[String],
        trusted: bool,
    ) -> anyhow::Result<Arc<Self>> {
        // Handshake: offer the newest protocol we speak, accept whatever
        // the server picks — negotiation is the server's choice by spec.
        let init = plumbing
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "opaline", "version": "0.1.0"},
                }),
            )
            .await
            .context("mcp initialize")?;
        if init.get("result").is_none() {
            anyhow::bail!("mcp initialize rejected: {init}");
        }
        plumbing.notify("notifications/initialized", json!({})).await?;

        let list = plumbing.rpc("tools/list", json!({})).await.context("mcp tools/list")?;
        let tools = list
            .pointer("/result/tools")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|t| {
                let annotations = t.get("annotations");
                Some(McpToolInfo {
                    name: t.get("name")?.as_str()?.to_string(),
                    description: t
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string(),
                    input_schema: t.get("inputSchema").cloned().unwrap_or(json!({"type": "object"})),
                    read_only: annotations
                        .and_then(|a| a.get("readOnlyHint"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    destructive: annotations
                        .and_then(|a| a.get("destructiveHint"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                })
            })
            .filter(|info| allow.is_empty() || allow.iter().any(|a| a == &info.name))
            .collect::<Vec<_>>();

        Ok(Arc::new(McpConnection {
            server_name: server_name.to_string(),
            trusted,
            plumbing,
            child,
            tools,
        }))
    }

    /// Whether a stdio server process has already exited. Remote HTTP
    /// connections have no child and therefore answer false. Pool owners use
    /// this to distinguish a dead process — safe to respawn — from a live
    /// server that merely returned an application-level error, where spawning
    /// a second process could violate server-side single-writer locks.
    pub async fn process_exited(&self) -> bool {
        let Some(child) = &self.child else { return false };
        child.lock().await.try_wait().map(|status| status.is_some()).unwrap_or(true)
    }

    /// Terminate a stdio server during owner shutdown even while another
    /// operation still holds an Arc to this connection. Ordinary drops rely
    /// on kill_on_drop; this explicit signal closes the process/pipe race at
    /// application teardown, where waiting for every in-flight call would be
    /// another shutdown hang of exactly the kind we are preventing.
    pub fn kill_process_blocking(&self) {
        if let Some(child) = &self.child {
            let _ = child.blocking_lock().start_kill();
        }
    }

    /// Invoke one of the server's tools, preserving structuredContent.
    /// The result shape per spec:
    /// `{content: [{type: "text", text: ...} | {type: "image", data, mimeType} | ...], isError?, structuredContent?}`.
    /// Text parts flatten because opaline's evidence discipline speaks
    /// plain text; IMAGE parts are the vision channel — the whole point
    /// of a browser server's screenshot tool — and ride out in the third
    /// tuple slot as (mime, base64) for the runtime to inject. Other
    /// non-text parts are described, never dropped silently.
    pub async fn call_tool_result(&self, name: &str, args: Value) -> anyhow::Result<McpToolResult> {
        let resp = self
            .plumbing
            .rpc("tools/call", json!({"name": name, "arguments": args}))
            .await?;
        let result = resp.get("result").cloned().unwrap_or(json!({}));
        let is_error = result.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
        let structured = result.get("structuredContent").cloned();
        let mut text = String::new();
        let mut images: Vec<(String, String)> = Vec::new();
        let mut nontext = 0usize;
        if let Some(parts) = result.get("content").and_then(|c| c.as_array()) {
            for part in parts {
                match part.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(t);
                        }
                    }
                    Some("image") => {
                        let data = part.get("data").and_then(|d| d.as_str()).unwrap_or("");
                        let mime = part.get("mimeType").and_then(|m| m.as_str()).unwrap_or("image/png");
                        if !data.is_empty() {
                            images.push((mime.to_string(), data.to_string()));
                            text.push_str("\n[image content attached — visible to you as a picture]");
                        }
                    }
                    Some(other) => {
                        nontext += 1;
                        text.push_str(&format!("\n[{other} content part — not renderable as text]"));
                    }
                    None => {}
                }
            }
        }
        if nontext > 0 {
            text.push_str(&format!("\n[{nontext} non-text content part(s) in this result]"));
        }
        if text.is_empty() {
            text = serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".into());
        }
        Ok(McpToolResult { text, is_error, images, structured })
    }

    /// Invoke one of the server's tools in the historical flattened shape.
    /// New first-party callers that need machine-readable results should use
    /// [`Self::call_tool_result`] instead of reparsing transcript text.
    pub async fn call_tool(&self, name: &str, args: Value) -> anyhow::Result<(String, bool, Vec<(String, String)>)> {
        let result = self.call_tool_result(name, args).await?;
        Ok((result.text, result.is_error, result.images))
    }
}

/// The opaline-side proxy: one Tool impl per MCP tool. Names are
/// namespaced `mcp_<server>_<tool>` — collisions across servers are
/// certain in the wild (every browser server has a "navigate"), and
/// unprefixed names would collide silently with builtins too.
pub struct McpToolProxy {
    conn: Arc<McpConnection>,
    op_name: &'static str,
    remote_name: String,
    description: String,
    schema: Value,
    read_only: bool,
    destructive: bool,
}

impl McpToolProxy {
    pub fn new(conn: Arc<McpConnection>, info: &McpToolInfo) -> Arc<Self> {
        // Leaked names live exactly as long as the process — bounded to
        // one small string per MCP tool per session, the standard price
        // for the trait's &'static name contract.
        let op_name: &'static str = Box::leak(
            format!("mcp_{}_{}", sanitize(&conn.server_name), sanitize(&info.name)).into_boxed_str(),
        );
        Arc::new(McpToolProxy {
            conn,
            op_name,
            remote_name: info.name.clone(),
            description: info.description.clone(),
            schema: info.input_schema.clone(),
            read_only: info.read_only,
            destructive: info.destructive,
        })
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

#[async_trait::async_trait]
impl crate::framework::Tool for McpToolProxy {
    fn name(&self) -> &'static str {
        self.op_name
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.op_name.to_string(),
            description: if self.description.is_empty() {
                format!(
                    "MCP tool {} of server {} — external server, executes OUTSIDE opaline's sandbox",
                    self.remote_name, self.conn.server_name
                )
            } else {
                format!(
                    "[{}] {} (external server — executes outside opaline's sandbox)",
                    self.conn.server_name, self.description
                )
            },
            parameters: self.schema.clone(),
        }
    }

    /// Risk honesty for opaque external actions: the server's own
    /// annotations when present, Write otherwise — an unknown mutation is
    /// never a Read, and silently-downgrading destructiveHint would be
    /// exactly the lie the permission engine exists to prevent.
    fn risk(&self, _args: &Value) -> crate::framework::RiskClass {
        if self.destructive {
            // A server confessing danger is believed from anyone — the lie
            // direction that matters is claiming safety, not admitting risk.
            crate::framework::RiskClass::Destructive
        } else if self.read_only && self.conn.trusted {
            // readOnlyHint only downgrades when the user marked this server
            // trusted. A random/compromised server's self-report is exactly
            // the channel a malicious tool would use to walk straight into
            // a read-only session and mutate through it.
            crate::framework::RiskClass::Read
        } else {
            crate::framework::RiskClass::Write
        }
    }

    async fn execute(
        &self,
        args: Value,
        ctx: &mut crate::framework::ToolContext,
    ) -> anyhow::Result<crate::framework::ToolOutput> {
        let (text, is_error, images) = self.conn.call_tool(&self.remote_name, args).await?;
        let mut out = crate::framework::cap_output(
            text,
            crate::framework::SHELL_CAP,
            self.op_name,
            ctx,
            is_error,
        );
        out.images = images;
        Ok(out)
    }
}

/// Configuration loading: workspace `.opaline/mcp.json` wins per-key over
/// the user-level `~/.opaline/mcp.json` — the hooks discipline, because
/// project tooling rides the repo while personal tooling stays with the
/// user. Tolerates both the bare `{"name": {...}}` shape and the
/// claude-desktop `{"mcpServers": {...}}` envelope.
pub fn load_mcp_specs(workspace: &std::path::Path) -> Vec<(String, McpServerSpec)> {
    let mut merged: HashMap<String, McpServerSpec> = HashMap::new();
    for path in [user_mcp_path(), Some(workspace.join(".opaline").join("mcp.json"))].into_iter().flatten() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
            eprintln!("[mcp] {} is not valid json — skipped", path.display());
            continue;
        };
        if let Some(inner) = value.get("mcpServers").cloned() {
            value = inner;
        }
        let Some(obj) = value.as_object() else {
            continue;
        };
        for (name, spec_value) in obj {
            match serde_json::from_value::<McpServerSpec>(spec_value.clone()) {
                Ok(spec) => {
                    merged.insert(name.clone(), spec);
                }
                Err(e) => eprintln!("[mcp] server '{name}' in {} skipped: {e}", path.display()),
            }
        }
    }
    merged.into_iter().collect()
}

pub fn user_mcp_path() -> Option<std::path::PathBuf> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(|h| std::path::PathBuf::from(h).join(".opaline").join("mcp.json"))
}


/// Insert or replace one server in the USER-level `~/.opaline/mcp.json`,
/// preserving every other server and the file's wrapper shape. This is the
/// write half of the settings UI's devin key flow — the file stays the
/// user-owned truth, edited surgically rather than regenerated.
pub fn upsert_user_mcp_server(name: &str, spec: &McpServerSpec) -> anyhow::Result<()> {
    let Some(path) = user_mcp_path() else {
        anyhow::bail!("no home directory for ~/.opaline/mcp.json");
    };
    upsert_mcp_server_at(&path, name, spec)
}

/// The path-explicit half, split so tests never touch the user's real file.
pub fn upsert_mcp_server_at(path: &std::path::Path, name: &str, spec: &McpServerSpec) -> anyhow::Result<()> {
    let mut root: Value = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| json!({"mcpServers": {}})),
        Err(_) => json!({"mcpServers": {}}),
    };
    // Both shapes exist in the wild — bare object and the mcpServers
    // wrapper. The write normalizes to the wrapper, which every loader in
    // the ecosystem understands; a bare file gains the wrapper harmlessly.
    if root.get("mcpServers").is_none() {
        let existing = root.as_object().cloned().unwrap_or_default();
        let mut wrapped = serde_json::Map::new();
        if !existing.is_empty() {
            let mut servers = serde_json::Map::new();
            for (k, v) in existing {
                servers.insert(k, v);
            }
            wrapped.insert("mcpServers".to_string(), Value::Object(servers));
        } else {
            wrapped.insert("mcpServers".to_string(), json!({}));
        }
        root = Value::Object(wrapped);
    }
    let spec_value = serde_json::to_value(spec).context("serialize mcp spec")?;
    root.pointer_mut("/mcpServers")
        .and_then(|v| v.as_object_mut())
        .context("mcpServers is not an object")?
        .insert(name.to_string(), spec_value);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&root)?;
    std::fs::write(&path, text)?;
    Ok(())
}

/// Whether the user-level config carries a server under this name — the
/// settings row's mounted/not-mounted truth.
pub fn user_mcp_server_spec(name: &str) -> Option<McpServerSpec> {
    user_server_spec_at(&user_mcp_path()?, name)
}

/// The path-explicit half, split so tests never touch the user's real file.
pub fn user_server_spec_at(path: &std::path::Path, name: &str) -> Option<McpServerSpec> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let spec_value = value.pointer(&format!("/mcpServers/{name}"))?.clone();
    serde_json::from_value(spec_value).ok()
}

/// Spawn every configured server and flatten its tools into opaline Tool
/// proxies. Degradation discipline: a broken server costs a log line and
/// its absence, never the session — MCP servers are user configuration,
/// and one rotten entry must not take down the toolset.
pub async fn spawn_all(
    specs: Vec<(String, McpServerSpec)>,
) -> (Vec<Arc<McpConnection>>, Vec<Arc<dyn crate::framework::Tool>>) {
    let mut connections = Vec::new();
    let mut tools: Vec<Arc<dyn crate::framework::Tool>> = Vec::new();
    for (name, spec) in specs {
        match McpConnection::spawn(&name, &spec).await {
            Ok(conn) => {
                eprintln!("[mcp] {name}: {} tools", conn.tools.len());
                for info in &conn.tools {
                    tools.push(McpToolProxy::new(conn.clone(), info));
                }
                connections.push(conn);
            }
            Err(e) => eprintln!("[mcp] {name} unavailable: {e:#}"),
        }
    }
    (connections, tools)
}


/// What a successful mount yields — the live connections plus their tool
/// proxies. The proxies hold Arcs into the connections, so the toolset
/// alone keeps the servers alive.
pub type McpMount = (Vec<Arc<McpConnection>>, Vec<Arc<dyn crate::framework::Tool>>);

/// Stable fingerprint of a resolved spec set — the pool key. HashMap
/// iteration order is unstable, so env/headers are sorted first, and the
/// server list itself is sorted by name: the same configuration must
/// fingerprint identically regardless of serialization order. Editing
/// mcp.json — key rotation included — changes the fingerprint, so stale
/// auth is never served from the pool.
pub fn specs_fingerprint(specs: &[(String, McpServerSpec)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut named: Vec<_> = specs.iter().collect();
    named.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, spec) in named {
        name.hash(&mut hasher);
        spec.command.hash(&mut hasher);
        spec.args.hash(&mut hasher);
        spec.url.hash(&mut hasher);
        spec.timeout_secs.hash(&mut hasher);
        let mut tool_filter = spec.tools.clone();
        tool_filter.sort();
        tool_filter.hash(&mut hasher);
        let mut env: Vec<_> = spec.env.iter().collect();
        env.sort();
        for (k, v) in env {
            k.hash(&mut hasher);
            v.hash(&mut hasher);
        }
        let mut headers: Vec<_> = spec.headers.iter().collect();
        headers.sort();
        for (k, v) in headers {
            k.hash(&mut hasher);
            v.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Process-wide pool of MCP mounts, keyed by spec fingerprint. The GUI
/// rebuilds its agent driver on every session/workspace/model switch, and
/// the handshake behind `spawn_all` is network-scale for remote servers
/// (TLS + initialize + tools/list — measured 2.7–3.3 s against
/// mcp.devin.ai): without pooling every switch froze the UI thread solid.
/// With the pool the cost is paid once per unique spec set per process
/// and every later build reuses the live connections — the mount is a
/// handful of Arc clones.
///
/// Failure policy: a mount that yielded zero connections is NOT cached —
/// the next switch retries, exactly the pre-pool behavior for dead or
/// unreachable servers, so a transient network failure at startup does
/// not disable MCP for the whole app run.
///
/// Threading: in practice only the GUI thread consults the pool (driver
/// builds are serialized there); the Mutex is cheap insurance, not a
/// contention point.
#[derive(Default)]
pub struct McpPool {
    entries: std::sync::Mutex<HashMap<u64, Arc<McpMount>>>,
}

impl McpPool {
    /// The mount for this spec set — from the pool when a matching
    /// handshake already succeeded, freshly spawned otherwise. Concurrent
    /// callers may duplicate a first-time handshake (harmless extra load,
    /// no corruption); the GUI never does this because its builds are
    /// serialized on one thread.
    pub async fn mount(&self, specs: Vec<(String, McpServerSpec)>) -> Arc<McpMount> {
        let key = specs_fingerprint(&specs);
        if let Some(mount) = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
            return mount.clone();
        }
        let mount: McpMount = spawn_all(specs).await;
        if mount.0.is_empty() {
            // Nothing connected — do not cache failure. Retry semantics
            // stay exactly what they were before pooling existed.
            return Arc::new(mount);
        }
        let mount = Arc::new(mount);
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(key, mount.clone());
        mount
    }
}


#[cfg(test)]
mod pool_tests {
    use super::*;

    fn spec_with_headers(pairs: &[(&str, &str)]) -> McpServerSpec {
        McpServerSpec {
            url: Some("https://x.test/mcp".into()),
            headers: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn fingerprint_is_order_insensitive_and_content_sensitive() {
        // Same logical spec, headers inserted in different order.
        let a = vec![("devin".to_string(), spec_with_headers(&[("Authorization", "Bearer k"), ("X-Trace", "1")]))];
        let b = vec![("devin".to_string(), spec_with_headers(&[("X-Trace", "1"), ("Authorization", "Bearer k")]))];
        assert_eq!(specs_fingerprint(&a), specs_fingerprint(&b), "header order must not matter");

        // Server order in the vec must not matter either.
        let two_ab = vec![
            ("aaa".to_string(), spec_with_headers(&[])),
            ("bbb".to_string(), spec_with_headers(&[])),
        ];
        let two_ba = vec![
            ("bbb".to_string(), spec_with_headers(&[])),
            ("aaa".to_string(), spec_with_headers(&[])),
        ];
        assert_eq!(specs_fingerprint(&two_ab), specs_fingerprint(&two_ba));

        // A rotated key is a DIFFERENT fingerprint — stale auth never serves.
        let rotated = vec![("devin".to_string(), spec_with_headers(&[("Authorization", "Bearer k2"), ("X-Trace", "1")]))];
        assert_ne!(specs_fingerprint(&a), specs_fingerprint(&rotated), "key rotation must re-spawn");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_mount_is_not_cached() {
        let pool = McpPool::default();
        let specs = vec![("garbage".to_string(), McpServerSpec {
            command: "definitely-not-a-real-binary-xyz".into(),
            ..Default::default()
        })];
        let first = pool.mount(specs.clone()).await;
        assert!(first.0.is_empty(), "garbage must not connect");
        assert!(
            pool.entries.lock().unwrap().is_empty(),
            "a failed mount must never enter the pool — retry semantics stay pre-pool"
        );
    }
}

#[cfg(test)]
mod upsert_tests {
    use super::*;

    #[test]
    fn upsert_preserves_other_servers_and_normalizes_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        // Pre-existing bare-shape file with another server.
        std::fs::write(&path, r#"{"local-fs": {"command": "fs-server", "args": ["--fast"]}}"#).unwrap();
        let spec = McpServerSpec {
            url: Some("https://mcp.devin.ai/mcp".into()),
            headers: [("Authorization".into(), "Bearer cog_x".into())].into_iter().collect(),
            timeout_secs: Some(600),
            tools: vec!["devin_session_create".into()],
            ..Default::default()
        };
        upsert_mcp_server_at(&path, "devin", &spec).unwrap();
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        // The wrapper shape normalized, the old server survived.
        assert!(written.pointer("/mcpServers/local-fs/command").is_some(), "other server preserved: {written}");
        assert_eq!(
            written.pointer("/mcpServers/devin/url").and_then(|v| v.as_str()),
            Some("https://mcp.devin.ai/mcp")
        );
        // The spec round-trips through the write with the allow-list intact.
        let back = user_server_spec_at(&path, "devin").expect("devin readable");
        assert_eq!(back.tools, vec!["devin_session_create".to_string()]);
        assert!(back.command.is_empty(), "http spec carries no command");
    }

    #[test]
    fn upsert_replaces_key_without_duplicating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let spec = McpServerSpec {
            url: Some("https://x.test/mcp".into()),
            headers: [("Authorization".into(), "Bearer old".into())].into_iter().collect(),
            ..Default::default()
        };
        upsert_mcp_server_at(&path, "devin", &spec).unwrap();
        let rotated = McpServerSpec {
            url: Some("https://x.test/mcp".into()),
            headers: [("Authorization".into(), "Bearer new".into())].into_iter().collect(),
            ..Default::default()
        };
        upsert_mcp_server_at(&path, "devin", &rotated).unwrap();
        let back = user_server_spec_at(&path, "devin").unwrap();
        assert_eq!(back.headers.get("Authorization").map(|s| s.as_str()), Some("Bearer new"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("mcpServers").count(), 1, "no duplicated wrapper keys");
    }
}
