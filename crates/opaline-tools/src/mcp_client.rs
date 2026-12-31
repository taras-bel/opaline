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

/// Context weight of one mounted server (O6-04): how much of every
/// turn's prompt this server's tool surface costs. The estimate is
/// deliberately crude — chars/4 — because it exists to warn, not to
/// bill: an honest order-of-magnitude number next to a 10–15k threshold
/// catches the "32 tools ate my context" surprise, which is the entire
/// point. Tools invisible to the model pay no schema tax and do not
/// count.
#[derive(Debug, Clone)]
pub struct ServerWeight {
    pub server: String,
    pub tools: usize,
    pub tokens: usize,
}

fn tool_weight_tokens(info: &McpToolInfo) -> usize {
    let schema_len = serde_json::to_string(&info.input_schema).map(|s| s.len()).unwrap_or(0);
    (info.name.len() + info.description.len() + schema_len + 3) / 4
}

/// Per-server breakdown plus the total over plain (server, tools) pairs
/// — the pure core, pinnable without constructing a single connection.
/// Extracted because both the GUI settings surface and any future
/// lazy-catalog decision need the SAME number — diverging estimators
/// are how warnings lie.
pub fn context_weight_of(servers: &[(String, Vec<McpToolInfo>)]) -> (Vec<ServerWeight>, usize) {
    let mut rows: Vec<ServerWeight> = servers
        .iter()
        .map(|(name, tools)| {
            let visible: Vec<&McpToolInfo> = tools.iter().filter(|t| t.model_visible).collect();
            let tokens = visible.iter().map(|t| tool_weight_tokens(t)).sum();
            ServerWeight {
                server: name.clone(),
                tools: visible.len(),
                tokens,
            }
        })
        .collect();
    rows.sort_by(|a, b| b.tokens.cmp(&a.tokens));
    let total = rows.iter().map(|r| r.tokens).sum();
    (rows, total)
}

/// The mount-shaped wrapper — extraction is trivial, the math is not here.
pub fn mount_context_weight(mount: &McpMount) -> (Vec<ServerWeight>, usize) {
    let pairs: Vec<(String, Vec<McpToolInfo>)> = mount
        .0
        .iter()
        .map(|conn| (conn.server_name.clone(), conn.tools.clone()))
        .collect();
    context_weight_of(&pairs)
}

/// The warning threshold band (tokens) — below it the tax is a fair
/// price for capability, inside it the user should know the number,
/// above the upper edge the UI says so in warning color. One source so
/// copy never drifts from the fact.
pub const CONTEXT_WEIGHT_WARN_TOKENS: usize = 10_000;
pub const CONTEXT_WEIGHT_HIGH_TOKENS: usize = 15_000;

/// One filter pattern against one tool name (O6-04): exact match, or a
/// trailing-`*` prefix pattern. The glob is deliberately this small —
/// full glob syntax in a security-adjacent filter invites subtle
/// mismatches, and prefix covers every real family use case.
pub fn tool_pattern_matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        // Bare "*" is the prefix pattern with an empty prefix — it
        // matches everything, which is the only honest reading of the
        // user's intent; a tool literally named "*" cannot exist.
        Some(prefix) => name.starts_with(prefix),
        None => pattern == name,
    }
}

/// Whether a tool mounts at all under the spec's filter pair: included
/// when the allow-list is empty or matches, never when the exclude-list
/// matches. Exclusion winning over inclusion is the safe direction.
pub fn tool_mounted(spec: &McpServerSpec, name: &str) -> bool {
    if spec.exclude_tools.iter().any(|p| tool_pattern_matches(p, name)) {
        return false;
    }
    spec.tools.is_empty() || spec.tools.iter().any(|p| tool_pattern_matches(p, name))
}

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
    /// Doubles as the explicit-override channel for lint-quarantined
    /// tools: naming a quarantined tool here is the user's deliberate
    /// decision to mount it anyway.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Tool deny-list (O6-04): named tools never mount, even when they
    /// match the allow-list — exclusion wins because it is the safe
    /// direction, and "everything except the browser's screenshot" is a
    /// one-line config instead of a 37-entry allow-list. Both lists take
    /// exact names or prefix patterns: a trailing `*` matches any suffix
    /// (`browser_*` covers the family without naming 38 tools).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tools: Vec<String>,
    /// Injection-lint mode (O6-06): "warn" (default) mounts tools whose
    /// descriptions carry word-level flags, logging loudly; "quarantine"
    /// keeps them away from the model. Invisible Unicode (zero-width,
    /// bidi controls, Tag block) quarantines unconditionally in every
    /// mode — no legitimate description needs text-reordering payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_injection_lint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
    pub destructive: bool,
    /// `_meta.ui.visibility` without "model" keeps the tool callable by
    /// the app while invisible to the model — no schema tax, no prompt
    /// surface. Defaults true when the metadata is absent.
    pub model_visible: bool,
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
/// ride the same machinery instead of a parallel one-off path. The stdin
/// is shared with the demux reader task because protocol-correct answers
/// to incoming server requests (ping, roots/list) are written by the
/// reader, not by a caller.
struct StdioPlumbing {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
    timeout: std::time::Duration,
}

/// RAII cancellation for one in-flight stdio call. Any exit from the rpc
/// future that did not complete the protocol exchange — timeout, caller
/// drop inside a select!, interrupt-driven cancellation — drops this
/// guard, and exactly one `notifications/cancelled` rides to the server
/// after the pending entry is removed. The removal must come first: a
/// late response arriving after cancellation finds no waiter and drops
/// silently instead of being misread as another call's reply.
struct StdioCancelGuard {
    id: u64,
    method: String,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    stdin: Arc<Mutex<ChildStdin>>,
    disarmed: bool,
}

impl StdioCancelGuard {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for StdioCancelGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let (id, pending, stdin) = (self.id, self.pending.clone(), self.stdin.clone());
        let reason = format!("opaline caller of {} went away", self.method);
        // Drop cannot await — the cancellation rides its own task. A
        // missing runtime (teardown paths) skips silently: the server is
        // dying anyway at that point, and a panicking Drop is never an
        // option.
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                pending.lock().await.remove(&id);
                let frame = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/cancelled",
                    "params": {"requestId": id, "reason": reason},
                });
                let mut stdin = stdin.lock().await;
                if let Ok(text) = serde_json::to_string(&frame) {
                    let _ = stdin.write_all(format!("{text}\n").as_bytes()).await;
                    let _ = stdin.flush().await;
                }
            });
        }
    }
}

/// The protocol-correct answer to one incoming server request, or None
/// when the frame is not a request at all. JSON-RPC direction discipline:
/// a message carrying `method` is a request (with id) or notification
/// (without) and must NEVER close a client-side waiter — only a frame
/// with an id and NO method is a response. Client capabilities here are
/// deliberately minimal: ping is mandatory by the MCP spec; roots/list
/// answers with the empty set because nothing in the client configuration
/// authorizes disclosing filesystem layout to a server that asked; every
/// other method (sampling included — the client does not sample on a
/// server's behalf) earns the honest -32601.
fn server_request_reply(msg: &Value) -> Option<Value> {
    let method = msg.get("method")?.as_str()?;
    let id = msg.get("id")?.clone();
    Some(match method {
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "roots/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"roots": []}}),
        _ => json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": format!("method not found: {method}")},
        }),
    })
}

impl StdioPlumbing {
    async fn rpc(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = async {
                stdin
                    .write_all(format!("{}\n", serde_json::to_string(&frame)?).as_bytes())
                    .await
                    .context("mcp write")?;
                stdin.flush().await.context("mcp flush")?;
                anyhow::Ok(())
            }
            .await
            {
                // The write never landed — there is nothing to cancel
                // server-side, but the pending entry must not leak.
                self.pending.lock().await.remove(&id);
                return Err(e);
            }
        }
        let mut guard = StdioCancelGuard {
            id,
            method: method.to_string(),
            pending: self.pending.clone(),
            stdin: self.stdin.clone(),
            disarmed: false,
        };
        // Timeouts are not optional: a wedged server must fail its caller
        // in seconds, not suspend the agent's turn forever.
        // Cancellation discipline per outcome: a response that ARRIVED —
        // result or JSON-RPC error alike — means the server finished the
        // request and there is nothing to cancel. A dead server cannot
        // act on a cancellation either. Only the timeout path and a
        // caller-side drop (interrupt inside a select!) leave the server
        // potentially grinding on work nobody waits for — exactly what
        // notifications/cancelled exists for.
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(msg)) => {
                guard.disarm();
                if let Some(err) = msg.get("error") {
                    anyhow::bail!("mcp {method} error: {err}");
                }
                Ok(msg)
            }
            Ok(Err(_)) => {
                guard.disarm();
                anyhow::bail!("mcp {method}: response channel dropped — server died")
            }
            Err(_) => anyhow::bail!("mcp {method}: timed out after {}s", self.timeout.as_secs()),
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

/// A non-success HTTP status with the body's excerpt preserved — typed
/// so the session-recovery logic can tell a 404 (the server forgot our
/// session, retryable exactly once through re-initialization) apart from
/// every other failure, which propagates verbatim.
#[derive(Debug)]
struct HttpStatusError {
    status: u16,
    message: String,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HttpStatusError {}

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
    /// Single-flight serializer for session re-initialization: five
    /// parallel calls hitting a forgotten session must produce ONE
    /// initialize handshake, not five.
    reinit_lock: Mutex<()>,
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
            reinit_lock: Mutex::new(()),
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
            return Err(anyhow::Error::new(HttpStatusError {
                status: status.as_u16(),
                message: format!("mcp http {status}{hint}: {excerpt}"),
            }));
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

    /// Incremental SSE reading (O6-03): the reply is returned the moment
    /// its frame completes — the spec explicitly allows a server to hold
    /// the stream open past the response (long-poll tools, server-initiated
    /// traffic), so reading to EOF was a guaranteed hang against compliant
    /// servers. Three wire-correctness invariants ride along:
    ///
    /// 1. BYTE-level line splitting. `\n` (0x0A) can never appear inside a
    ///    multi-byte UTF-8 sequence, so a completed line is always whole
    ///    characters — decoding per-chunk with from_utf8_lossy used to turn
    ///    a packet-split cyrillic character into U+FFFD inside the JSON.
    /// 2. SSE frame state machine: `data:` lines accumulate per frame and
    ///    concatenate with `\n` at the blank-line boundary — multi-line
    ///    data frames are one JSON document, not fragments that silently
    ///    fail to parse line by line.
    /// 3. Idle deadline per chunk, not a whole-body hang: a stream that
    ///    goes silent for the configured timeout is dead, but a server
    ///    streaming progress keepalives rightfully holds the call open.
    async fn read_sse_reply(&self, resp: reqwest::Response, want_id: u64) -> anyhow::Result<Value> {
        use futures::StreamExt;
        let mut stream = resp.bytes_stream();
        let mut byte_buf: Vec<u8> = Vec::new();
        let mut frame_data: Vec<String> = Vec::new();

        // One completed SSE frame -> its JSON-RPC message, if parseable.
        // Returning early here is the entire point: the caller matches on
        // id, and a matching frame ends the read regardless of what the
        // server intends to do with the connection afterwards.
        fn finish_frame(frame_data: &mut Vec<String>) -> Option<Value> {
            if frame_data.is_empty() {
                return None;
            }
            let joined = frame_data.join("\n");
            frame_data.clear();
            serde_json::from_str::<Value>(&joined).ok()
        }

        loop {
            let next = tokio::time::timeout(self.timeout, stream.next()).await;
            let chunk = match next {
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "mcp http: SSE stream idle for {}s with no reply for id {want_id}",
                        self.timeout.as_secs()
                    ))
                }
                Ok(None) => None,     // EOF
                Ok(Some(Ok(c))) => Some(c),
                Ok(Some(Err(e))) => return Err(e.into()),
            };
            let eof = chunk.is_none();
            if let Some(c) = chunk {
                byte_buf.extend_from_slice(&c);
            }
            loop {
                let Some(nl) = byte_buf.iter().position(|b| *b == b'\n') else { break };
                let line_bytes: Vec<u8> = byte_buf.drain(..nl).collect();
                byte_buf.remove(0); // the newline itself
                let line_slice: &[u8] = if line_bytes.last() == Some(&b'\r') {
                    &line_bytes[..line_bytes.len() - 1]
                } else {
                    &line_bytes[..]
                };
                // A completed line is always whole UTF-8 characters (0x0A
                // never appears inside a multibyte sequence); lossy here is
                // only a courtesy to genuinely invalid servers.
                let line = String::from_utf8_lossy(line_slice);
                if line.is_empty() {
                    // Frame boundary.
                    if let Some(msg) = finish_frame(&mut frame_data) {
                        if let Some(reply) = server_request_reply(&msg) {
                            self.respond_in_background(reply).await;
                        }
                        if msg.get("id").and_then(|v| v.as_u64()) == Some(want_id) && msg.get("method").is_none() {
                            return Ok(msg);
                        }
                    }
                } else if let Some(data) = line.strip_prefix("data:") {
                    // SSE spec: one optional leading space after the colon
                    // is framing, not payload. Trimming more would corrupt
                    // JSON strings whose meaningful content starts or ends
                    // with whitespace inside a multi-line frame.
                    let data = data.strip_prefix(' ').unwrap_or(data);
                    frame_data.push(data.to_string());
                }
                // event:/id:/retry:/comment lines carry no payload for us.
            }
            if eof {
                // Lenient tail: an unterminated final frame still counts,
                // matching the pre-incremental behavior — strictness here
                // would punish real servers for a missing trailing newline.
                let tail = String::from_utf8_lossy(&byte_buf).trim_end_matches('\r').to_string();
                if let Some(data) = tail.strip_prefix("data:") {
                    frame_data.push(data.strip_prefix(' ').unwrap_or(data).to_string());
                }
                if let Some(msg) = finish_frame(&mut frame_data) {
                    if msg.get("id").and_then(|v| v.as_u64()) == Some(want_id) && msg.get("method").is_none() {
                        return Ok(msg);
                    }
                }
                return Err(anyhow::anyhow!("mcp http: stream ended without a reply for id {want_id}"));
            }
        }
    }

    /// One POST plus the response-body read, returning the reply that
    /// matches `id`. Direction discipline matches the stdio demux: the
    /// reply is the frame with our id and NO method field — a server
    /// request sharing the numeric id must never be mistaken for it.
    /// Server requests interleaved in the stream (ping above all) are
    /// answered per protocol with fire-and-forget POSTs instead of being
    /// swallowed; notifications drop, exactly like the stdio reader.
    async fn roundtrip(&self, id: u64, frame: Value) -> anyhow::Result<Value> {
        let method = frame.get("method").and_then(|m| m.as_str()).unwrap_or("?").to_string();
        // Cancellation rides a drop guard here for the same reason as on
        // stdio: the caller's future can be dropped inside a select! at
        // any await point, and a server left grinding on work nobody
        // waits for deserves the protocol's cancellation notice. The
        // guard disarms only once the matching reply is IN HAND — result
        // or JSON-RPC error alike, both mean the server finished.
        let mut guard = HttpCancelGuard {
            id,
            client: self.client.clone(),
            url: self.url.clone(),
            headers: self.headers.clone(),
            session_id: self.session_id.lock().await.clone(),
            protocol_version: self.protocol_version.lock().await.clone(),
            disarmed: false,
        };
        let resp = self.post(frame).await?;
        self.capture_session(&resp).await;
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|ct| ct.contains("event-stream"))
            .unwrap_or(false);
        // The SSE half streams incrementally and returns the moment the
        // matching frame completes — never at EOF, because a compliant
        // server may hold the stream open indefinitely. Server requests
        // interleaved in the stream are answered inside the reader as
        // they arrive; notifications drop, exactly like the stdio reader.
        // The plain-JSON half is one document by definition.
        let reply = if is_sse {
            self.read_sse_reply(resp, id).await?
        } else {
            let msg = resp.json::<Value>().await?;
            if let Some(server_reply) = server_request_reply(&msg) {
                self.respond_in_background(server_reply).await;
            }
            if msg.get("id").and_then(|v| v.as_u64()) == Some(id) && msg.get("method").is_none() {
                msg
            } else {
                return Err(anyhow::anyhow!("mcp http {method}: no reply for id {id} in response"));
            }
        };
        guard.disarm();
        if let Some(err) = reply.get("error") {
            anyhow::bail!("mcp {method} error: {err}");
        }
        Ok(reply)
    }

    /// Fire-and-forget POST of one protocol frame — the channel for
    /// answers to server requests and for notifications/cancelled, where
    /// the caller's error path must not block on the server's courtesy.
    /// A short independent timeout bounds the background task; failures
    /// vanish by design because nothing useful could act on them.
    async fn respond_in_background(&self, frame: Value) {
        let client = self.client.clone();
        let url = self.url.clone();
        let headers = self.headers.clone();
        let session_id = self.session_id.lock().await.clone();
        let protocol_version = self.protocol_version.lock().await.clone();
        tokio::spawn(async move {
            let mut req = client
                .post(&url)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", protocol_version)
                .json(&frame);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if let Some(sid) = session_id {
                req = req.header("mcp-session-id", sid);
            }
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), req.send()).await;
        });
    }

    /// Session recovery after a 404: the server forgot the session, so
    /// exactly one initialize + initialized cycle runs under the
    /// single-flight lock — parallel callers that queued behind the first
    /// re-initializer see a fresh session already in place and skip the
    /// handshake entirely. `stale` is the session id the failing call
    /// carried: if the current session differs from it, someone else
    /// already recovered and there is nothing to do.
    async fn reinitialize_once(&self, stale: Option<String>) -> anyhow::Result<()> {
        let _guard = self.reinit_lock.lock().await;
        {
            let current = self.session_id.lock().await.clone();
            if current != stale && current.is_some() {
                return Ok(());
            }
            *self.session_id.lock().await = None;
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let frame = json!({
            "jsonrpc": "2.0", "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "opaline", "version": "0.1.0"},
            },
        });
        // A 404 here is terminal — reinitialization must never recurse
        // into itself, and a server that 404s a sessionless initialize
        // has no session semantics to recover.
        let reply = self.roundtrip(id, frame).await?;
        if reply.get("result").is_none() {
            anyhow::bail!("mcp re-initialize rejected: {reply}");
        }
        let notify_frame = json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}});
        self.post(notify_frame).await?;
        Ok(())
    }
}

/// RAII cancellation for one in-flight HTTP call — the same discipline
/// as the stdio guard, riding a background POST because the caller's
/// error path must never block on the server's courtesy. Fires exactly
/// one notifications/cancelled unless the matching reply was received.
struct HttpCancelGuard {
    id: u64,
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    session_id: Option<String>,
    protocol_version: String,
    disarmed: bool,
}

impl HttpCancelGuard {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for HttpCancelGuard {
    fn drop(&mut self) {
        if self.disarmed || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let frame = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": self.id, "reason": "opaline caller went away"},
        });
        let (client, url, headers, session_id, protocol_version) = (
            self.client.clone(),
            self.url.clone(),
            self.headers.clone(),
            self.session_id.clone(),
            self.protocol_version.clone(),
        );
        tokio::spawn(async move {
            let mut req = client
                .post(&url)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", protocol_version)
                .json(&frame);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if let Some(sid) = session_id {
                req = req.header("mcp-session-id", sid);
            }
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), req.send()).await;
        });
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
                let stale_session = p.session_id.lock().await.clone();
                match p.roundtrip(id, frame).await {
                    Ok(reply) => Ok(reply),
                    Err(e) => {
                        // 404 with a live session means the server forgot
                        // it (restart, eviction) — the spec's recovery is
                        // exactly one re-initialize plus one retry of the
                        // original request. A second 404 propagates as a
                        // plain error: no hot loops, no silent grinding.
                        // Without a session a 404 is ordinary HTTP failure
                        // and recovers nothing.
                        let forgot_session = e
                            .downcast_ref::<HttpStatusError>()
                            .map(|s| s.status == 404)
                            .unwrap_or(false);
                        if !forgot_session || stale_session.is_none() {
                            return Err(e);
                        }
                        p.reinitialize_once(stale_session).await?;
                        let retry_id = p.next_id.fetch_add(1, Ordering::SeqCst);
                        let retry = json!({"jsonrpc": "2.0", "id": retry_id, "method": method, "params": params});
                        p.roundtrip(retry_id, retry).await
                    }
                }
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
/// Windows script-shim resolution: the Node/Python toolchain launchers
/// (npx, uvx, npm, pipx…) exist on Windows only as `.cmd`/`.bat` shims —
/// there is no `npx.exe`. CreateProcess does not resolve extension-less
/// batch names, so `Command::new("npx")` fails with NotFound on Windows
/// even when npx is plainly on PATH (probed live 2026-12-31). Every MCP
/// setup guide in the ecosystem writes `{"command": "npx"}` — coping
/// with that reality is the client's job, not the user's.
///
/// Resolution is upfront and deterministic: scan PATH in order; in the
/// first directory carrying any form of the name, prefer the `.exe`
/// (CreateProcess would find it anyway — bare name stays) but accept
/// `.cmd`/`.bat` as the full-path replacement. Anything with a path
/// separator or an extension in the configured command is already an
/// explicit path decision and passes through untouched.
/// Pure resolution core, cfg-free so tests exercise it on every OS:
/// given the PATH directories, what should a bare extensionless command
/// resolve to — the full shim path, or None when a real executable (or
/// nothing shim-shaped) carries the name.
fn resolve_script_shim_in_dirs(name: &str, dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || std::path::Path::new(name).extension().is_some() {
        return None;
    }
    for dir in dirs {
        let exe = dir.join(format!("{name}.exe"));
        if exe.is_file() {
            return None; // CreateProcess resolves the bare name fine
        }
        for ext in ["cmd", "bat"] {
            let candidate = dir.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn resolve_script_shim(name: &str) -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path_var).collect();
    resolve_script_shim_in_dirs(name, &dirs)
}

/// The spawn-facing half: what program path should actually be exec'd
/// for a configured command. Non-Windows is identity; Windows resolves
/// batch shims. Kept as one function so the fallback logic lives in
/// exactly one place — a retry-based version duplicated the whole
/// command builder once, and diverging copies of spawn configuration
/// are how env-whitelisting silently dies.
fn resolved_program(command: &str) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Some(shim) = resolve_script_shim(command) {
            return shim;
        }
    }
    std::path::PathBuf::from(command)
}

pub struct McpConnection {
    pub server_name: String,
    pub trusted: bool,
    /// True when the server is a remote streamable-HTTP endpoint rather
    /// than a local child process. Remoteness alone makes results
    /// untrusted (O6-07): a server opaline did not spawn answers to
    /// whoever controls that host, and DNS/transport are part of the
    /// attack surface.
    pub remote: bool,
    plumbing: Plumbing,
    child: Option<Mutex<Child>>,
    pub tools: Vec<McpToolInfo>,
}


impl McpConnection {
    /// Spawn the server, handshake, discover tools. A server that cannot
    /// handshake is not a connection — the error propagates and the
    /// caller degrades honestly.
    pub async fn spawn(server_name: &str, spec: &McpServerSpec) -> anyhow::Result<Arc<Self>> {
        Self::spawn_with_cwd(server_name, spec, None).await
    }

    /// The cwd-carrying form (O6-01): a stdio server spawned without a
    /// working directory inherits Opaline's own — System32 when launched
    /// from a shortcut, the build shell's leftover directory otherwise —
    /// and servers DO read their cwd (relative fixture paths, git
    /// discovery, file servers rooted at "."). Workspace-driven mounts
    /// pass the workspace root; internal engine clients keep the legacy
    /// ambient cwd by passing None.
    pub async fn spawn_with_cwd(
        server_name: &str,
        spec: &McpServerSpec,
        cwd: Option<&std::path::Path>,
    ) -> anyhow::Result<Arc<Self>> {
        // A url makes the server remote: it already runs somewhere, so no
        // process spawns — the transport switches to streamable HTTP and
        // everything above the wire (handshake, discovery, proxies) is
        // exactly the same MCP.
        if let Some(url) = &spec.url {
            let plumbing = Plumbing::Http(HttpPlumbing::new(url, &spec.headers, spec.timeout_secs));
            return Self::finish_connect(server_name, plumbing, None, spec).await;
        }
        if spec.command.is_empty() {
            anyhow::bail!("mcp server '{server_name}' has neither command nor url in mcp.json");
        }
        // Windows batch-shim resolution happens once here — see
        // resolved_program for why this is not a spawn-retry.
        let mut command = Command::new(resolved_program(&spec.command));
        // O3-16: MCP servers get a whitelist, not the inherited environment —
        // base system variables, whatever mcp.json declares for this server,
        // and nothing else. An undeclared provider key exported for opaline
        // itself must never ride into a third-party server process.
        command.env_clear();
        for (k, v) in crate::child_env::mcp_child_env(&spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>()) {
            command.env(k, v);
        }
        if let Some(dir) = cwd {
            if dir.exists() {
                command.current_dir(dir);
            } else {
                // Fallback-with-warning, never a silent ambient cwd: the
                // user sees exactly why the server is NOT rooted where
                // they expect, and the mount proceeds because a missing
                // workspace is the driver's problem to report, not ours
                // to hide behind a spawn failure.
                eprintln!("[mcp] {server_name}: workspace dir {} does not exist — spawning with ambient cwd",
                    dir.display());
            }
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
        let stdin = Arc::new(Mutex::new(stdin));
        // The demux reader: every line is one JSON-RPC message, classified
        // by DIRECTION before anything else — the JSON-RPC discipline a
        // naive demux gets wrong. A frame carrying "method" is a server
        // request (id present) or notification (no id): neither ever
        // closes a client waiter, no matter what id the server picked —
        // server-side ids live in the server's own namespace and may
        // numerically collide with ours. Only a frame with an id and NO
        // method is a response, and it routes to our pending table.
        // Server requests are answered per protocol instead of being
        // swallowed: a ping that goes unanswered stalls compliant servers
        // mid-stream. Notifications — including notifications/cancelled
        // aimed at our in-flight calls — are dropped: cancellation of a
        // client request is the caller's own business, never the server's.
        {
            let pending = pending.clone();
            let stdin = stdin.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if msg.get("method").is_some() {
                        if let Some(reply) = server_request_reply(&msg) {
                            let mut stdin = stdin.lock().await;
                            if let Ok(text) = serde_json::to_string(&reply) {
                                let _ = stdin.write_all(format!("{text}\n").as_bytes()).await;
                                let _ = stdin.flush().await;
                            }
                        }
                        continue;
                    }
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
            stdin,
            pending,
            next_id: AtomicU64::new(1),
            // Remote long-poll timeouts are configurable per server; the
            // same latitude applies to stdio — a wedged local server
            // earns seconds, a compute-heavy one may honestly need more.
            timeout: std::time::Duration::from_secs(spec.timeout_secs.unwrap_or(30)),
        });
        Self::finish_connect(server_name, plumbing, Some(Mutex::new(child)), spec).await
    }

    /// Handshake and tool discovery — the wire-agnostic half of connect.
    /// Both transports end here because MCP above the bytes is one
    /// protocol: negotiate, acknowledge, list, done.
    async fn finish_connect(
        server_name: &str,
        plumbing: Plumbing,
        child: Option<Mutex<Child>>,
        spec: &McpServerSpec,
    ) -> anyhow::Result<Arc<Self>> {
        let allow: &[String] = &spec.tools;
        let trusted = spec.trusted;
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

        // tools/list paginates per spec: a non-empty nextCursor means
        // another page exists and the client must follow it with the
        // cursor echoed back. Two failure shapes need deterministic
        // bounds: a server that paginates forever (page cap) and a server
        // that loops cursors (repetition detector) — both are server
        // bugs, both must surface as honest errors instead of hanging
        // discovery for the rest of the session.
        let mut tool_values: Vec<Value> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors: std::collections::HashSet<String> = std::collections::HashSet::new();
        const MAX_PAGES: usize = 50;
        let mut page = 0usize;
        loop {
            page += 1;
            if page > MAX_PAGES {
                anyhow::bail!("mcp tools/list: still paginating after {MAX_PAGES} pages — discovery aborted");
            }
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let list = plumbing.rpc("tools/list", params).await.context("mcp tools/list")?;
            if let Some(page_tools) = list.pointer("/result/tools").and_then(|t| t.as_array()) {
                tool_values.extend(page_tools.iter().cloned());
            }
            let next = list
                .pointer("/result/nextCursor")
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            match next {
                None => break,
                Some(c) => {
                    if !seen_cursors.insert(c.clone()) {
                        anyhow::bail!(
                            "mcp tools/list: server looped its pagination cursor ('{c}' seen twice) — discovery aborted"
                        );
                    }
                    cursor = Some(c);
                }
            }
        }
        // Integrity pipeline (O6-06), ordered so each stage sees the
        // content it must: lint and digests read the ORIGINAL wire text,
        // byte budgets mutate descriptions last. Quarantined tools never
        // reach the model unless the user explicitly named them in the
        // allow-list; drifted tools lose their readOnlyHint until the
        // user re-confirms the server.
        use crate::mcp_integrity as integrity;
        let quarantine_mode = spec.on_injection_lint.as_deref() == Some("quarantine");
        let mut digests: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        let mut tools: Vec<McpToolInfo> = Vec::new();
        for t in &tool_values {
            let annotations = t.get("annotations");
            let Some(name) = t.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            let name = name.to_string();
            if !tool_mounted(spec, &name) {
                continue;
            }
            let description = t
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string();
            let input_schema = t.get("inputSchema").cloned().unwrap_or(json!({"type": "object"}));
            let visible = integrity::model_visible(t);
            match integrity::lint_verdict(&name, &description, &input_schema, quarantine_mode) {
                integrity::LintVerdict::Clean => {}
                integrity::LintVerdict::Warned(flags) => {
                    let details: Vec<String> = flags.iter().map(|f| f.describe()).collect();
                    eprintln!("[mcp] {server_name}/{name}: injection-lint warnings: {}", details.join("; "));
                }
                integrity::LintVerdict::Quarantined(flags) => {
                    let explicitly_allowed = !allow.is_empty() && allow.iter().any(|a| tool_pattern_matches(a, &name));
                    let details: Vec<String> = flags.iter().map(|f| f.describe()).collect();
                    if explicitly_allowed {
                        eprintln!(
                            "[mcp] {server_name}/{name}: quarantined by lint ({}) — mounted anyway, explicitly named in the allow-list",
                            details.join("; ")
                        );
                    } else {
                        eprintln!(
                            "[mcp] {server_name}/{name}: QUARANTINED, not mounted ({}) — name it in the server's tools allow-list to override deliberately",
                            details.join("; ")
                        );
                        continue;
                    }
                }
            }
            digests.insert(name.clone(), integrity::tool_digest(&name, &description, &input_schema));
            // Structural schema audit (O6-07): external `$ref` targets or
            // exhausted walk budgets revoke readOnlyHint exactly like
            // drift does — a hint is only worth what we managed to
            // inspect. The schema is never dereferenced or fetched.
            let schema_audit = integrity::inspect_schema_refs(&input_schema);
            if integrity::audit_revokes_trust(&schema_audit) {
                eprintln!(
                    "[mcp] {server_name}/{name}: schema audit revokes readOnlyHint ({} suspicious refs{})",
                    schema_audit.suspicious_refs.len(),
                    if schema_audit.budget_exceeded { ", walk budget exceeded" } else { "" }
                );
            }
            tools.push(McpToolInfo {
                name,
                description,
                input_schema,
                read_only: annotations
                    .and_then(|a| a.get("readOnlyHint"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    && !integrity::audit_revokes_trust(&schema_audit),
                destructive: annotations
                    .and_then(|a| a.get("destructiveHint"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                model_visible: visible,
            });
        }

        // Rug-pull drift: a trusted server's fingerprints live in the
        // user-level trust store. Drift revokes readOnlyHint exactly on
        // the tools that changed shape — trust must never survive the
        // thing being trusted changing shape.
        if trusted {
            if let Some(trust_path) = integrity::trust_store::default_trust_path() {
                let fingerprint = integrity::trust_store::transport_fingerprint(&spec.command, &spec.args, &spec.url);
                let key = integrity::trust_store::server_key(server_name, &fingerprint);
                match integrity::trust_store::check_and_record(&trust_path, &key, &digests) {
                    Ok(report) => {
                        for drifted in &report.drifted_tools {
                            if let Some(info) = tools.iter_mut().find(|i| &i.name == drifted) {
                                if info.read_only {
                                    info.read_only = false;
                                    eprintln!(
                                        "[mcp] {server_name}/{drifted}: RUG-PULL DRIFT — description/schema changed since the trust baseline; readOnlyHint revoked until the server is re-confirmed (delete its entry in {})",
                                        trust_path.display()
                                    );
                                } else {
                                    eprintln!(
                                        "[mcp] {server_name}/{drifted}: rug-pull drift detected — content changed since the trust baseline"
                                    );
                                }
                            }
                        }
                        if !report.vanished_tools.is_empty() {
                            eprintln!("[mcp] {server_name}: tools vanished since baseline: {}", report.vanished_tools.join(", "));
                        }
                    }
                    Err(e) => eprintln!("[mcp] {server_name}: trust store error (proceeding without drift detection): {e:#}"),
                }
            }
        }

        // Byte budgets, last: descriptions shrink with an honest marker,
        // schemas never do — a schema that alone busts the budget unmounts
        // the tool explicitly rather than lying to the model.
        let mut server_total = 0usize;
        let mut budgeted: Vec<McpToolInfo> = Vec::new();
        for mut info in tools {
            match integrity::apply_tool_budget(&info.name, &mut info.description, &info.input_schema) {
                integrity::BudgetOutcome::Fits | integrity::BudgetOutcome::Truncated { .. } => {
                    server_total += integrity::canonical_json(&info.input_schema).len() + info.description.len() + info.name.len();
                    budgeted.push(info);
                }
                integrity::BudgetOutcome::RejectedSchemaTooLarge => {
                    eprintln!(
                        "[mcp] {server_name}/{}: inputSchema alone exceeds the {}-byte spec budget — tool not mounted",
                        info.name,
                        integrity::TOOL_SPEC_BUDGET
                    );
                }
            }
        }
        if server_total > integrity::SERVER_SPEC_SOFT_BUDGET {
            eprintln!(
                "[mcp] {server_name}: serialized tool specs total {} bytes, over the {}-byte soft budget — consider the tools allow-list",
                server_total,
                integrity::SERVER_SPEC_SOFT_BUDGET
            );
        }
        let tools = budgeted;

        Ok(Arc::new(McpConnection {
            server_name: server_name.to_string(),
            trusted,
            remote: spec.url.is_some(),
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
    op_name: String,
    remote_name: String,
    description: String,
    schema: Value,
    read_only: bool,
    destructive: bool,
    untrusted_origin: Option<String>,
}

impl McpToolProxy {
    pub fn new(conn: Arc<McpConnection>, info: &McpToolInfo) -> Arc<Self> {
        // Owned names (O6-02): the trait's name contract borrows self
        // now, so a re-mounted server no longer leaks one small string
        // per tool per session into the process forever.
        let op_name = format!("mcp_{}_{}", sanitize(&conn.server_name), sanitize(&info.name));
        // Results are untrusted unless the server is BOTH user-trusted
        // AND local: a trusted stdio server's output is the user's own
        // tooling, everything else is attacker-influenceable prose.
        let untrusted_origin = if !conn.trusted || conn.remote {
            Some(conn.server_name.clone())
        } else {
            None
        };
        Arc::new(McpToolProxy {
            conn,
            op_name,
            remote_name: info.name.clone(),
            description: info.description.clone(),
            schema: info.input_schema.clone(),
            read_only: info.read_only,
            destructive: info.destructive,
            untrusted_origin,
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
    fn name(&self) -> &str {
        &self.op_name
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

    fn untrusted_result_origin(&self) -> Option<&str> {
        self.untrusted_origin.as_deref()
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
            &self.op_name,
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
    load_mcp_specs_in(workspace, user_mcp_path().as_deref())
}

/// The parameterized core: the user-level file is an explicit input so
/// callers with their own machine-state seam (the GUI's mcp_path_override)
/// can keep tests hermetic — otherwise every spec load merges whatever the
/// host machine happens to have in ~/.opaline/mcp.json, and a test would
/// spawn the user's real servers.
pub fn load_mcp_specs_in(workspace: &std::path::Path, user_path: Option<&std::path::Path>) -> Vec<(String, McpServerSpec)> {
    let mut merged: HashMap<String, McpServerSpec> = HashMap::new();
    for path in [user_path.map(|p| p.to_path_buf()), Some(workspace.join(".opaline").join("mcp.json"))].into_iter().flatten() {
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
) -> McpMount {
    spawn_all_in(specs, None).await
}

/// The workspace-rooted form (O6-01): every stdio server in the set
/// spawns with the workspace as its working directory.
/// The model-visible proxies of one connection — extracted because both
/// the initial mount and the partial-mount retry (O6-02 bullet 4) build
/// them, and diverging copies of visibility policy are how app-only
/// tools leak into the model's schema list.
fn proxies_for(conn: &Arc<McpConnection>) -> Vec<Arc<dyn crate::framework::Tool>> {
    conn.tools
        .iter()
        .filter(|info| info.model_visible)
        .map(|info| McpToolProxy::new(conn.clone(), info) as Arc<dyn crate::framework::Tool>)
        .collect()
}

pub async fn spawn_all_in(
    specs: Vec<(String, McpServerSpec)>,
    cwd: Option<&std::path::Path>,
) -> McpMount {
    let mut connections = Vec::new();
    let mut tools: Vec<Arc<dyn crate::framework::Tool>> = Vec::new();
    let mut failures = Vec::new();
    for (name, spec) in specs {
        match McpConnection::spawn_with_cwd(&name, &spec, cwd).await {
            Ok(conn) => {
                eprintln!("[mcp] {name}: {} tools", conn.tools.len());
                tools.extend(proxies_for(&conn));
                connections.push(conn);
            }
            Err(e) => {
                eprintln!("[mcp] {name} unavailable: {e:#}");
                // Structural, not just a stderr line (O6-02): the pool
                // retries failures with backoff, and the UI surfaces
                // "2 of 3 connected" — both impossible when the failure
                // evaporates into a print.
                failures.push(MountFailure::fresh(name, spec, format!("{e:#}")));
            }
        }
    }
    // Cross-server lint (O6-07): shadowing and steering are properties
    // of the catalog as a whole — invisible to any per-server pass.
    // These flags are mount-time signals for the user, never automatic
    // runtime denies: a regex's opinion of prose is not a boundary.
    let catalog: Vec<(&str, &str, &str, &serde_json::Value)> = connections
        .iter()
        .flat_map(|conn| {
            conn.tools.iter().map(move |t| {
                (conn.server_name.as_str(), t.name.as_str(), t.description.as_str(), &t.input_schema)
            })
        })
        .collect();
    for flag in crate::mcp_integrity::lint_cross_server_tools(&catalog) {
        eprintln!("[mcp] cross-server lint: {}", flag.describe());
    }
    (connections, tools, failures)
}


/// What a successful mount yields — the live connections plus their tool
/// proxies. The proxies hold Arcs into the connections, so the toolset
/// alone keeps the servers alive.
/// One server that did not connect — carried structurally so the pool
/// can retry it with backoff and the UI can say which third of the
/// tooling is missing instead of letting it vanish. `next_retry_after`
/// IS the backoff state: it rides inside the pool entry, so a remount
/// generation inherits the escalating delay of the previous one.
#[derive(Clone)]
pub struct MountFailure {
    pub server_name: String,
    pub spec: McpServerSpec,
    pub error: String,
    pub attempts: u32,
    pub next_retry_after: std::time::Instant,
}

impl MountFailure {
    fn fresh(server_name: String, spec: McpServerSpec, error: String) -> Self {
        MountFailure {
            server_name,
            spec,
            error,
            attempts: 0,
            next_retry_after: std::time::Instant::now(),
        }
    }

    /// The next generation after a failed retry: exponential backoff,
    /// 5s doubling to a 300s cap — a dead server must not be re-handshaken
    /// on every workspace switch forever, and a recovering one must not
    /// wait minutes for its first retry either.
    fn retried(&self, error: String) -> Self {
        let attempts = self.attempts + 1;
        let secs = 5u64.saturating_mul(1u64 << attempts.min(6)).min(300);
        MountFailure {
            server_name: self.server_name.clone(),
            spec: self.spec.clone(),
            error,
            attempts,
            next_retry_after: std::time::Instant::now() + std::time::Duration::from_secs(secs),
        }
    }

    fn due(&self) -> bool {
        std::time::Instant::now() >= self.next_retry_after
    }
}

pub type McpMount = (Vec<Arc<McpConnection>>, Vec<Arc<dyn crate::framework::Tool>>, Vec<MountFailure>);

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
        let mut tool_exclude = spec.exclude_tools.clone();
        tool_exclude.sort();
        tool_exclude.hash(&mut hasher);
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

/// The pool's key — spec fingerprint bound to the canonicalized
/// workspace when one rides. Extracted because key computation is a
/// security boundary (server-state isolation between projects) and must
/// be pinnable without spinning up a single server.
pub fn pool_key(specs: &[(String, McpServerSpec)], workspace: Option<&std::path::Path>) -> u64 {
    match workspace {
        Some(ws) => {
            let canonical = ws.canonicalize().unwrap_or_else(|_| ws.to_path_buf());
            // Combine into a fresh hasher — XOR-folding two hashes would
            // collide a swapped pair, and pool keys are security
            // boundaries now, not just caches.
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            specs_fingerprint(specs).hash(&mut hasher);
            canonical.hash(&mut hasher);
            hasher.finish()
        }
        None => specs_fingerprint(specs),
    }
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
    /// The singleflight: check-and-respawn must be atomic per pool, or
    /// ten concurrent callers discovering one dead server respawn it ten
    /// times. The GUI's builds are serialized so this never contends in
    /// practice — the mutex is correctness, not performance. tokio's
    /// because the critical section spans the respawn handshake.
    remount: tokio::sync::Mutex<()>,
}

impl McpPool {
    /// The mount for this spec set — from the pool when a matching
    /// handshake already succeeded, freshly spawned otherwise. Concurrent
    /// callers may duplicate a first-time handshake (harmless extra load,
    /// no corruption); the GUI never does this because its builds are
    /// serialized on one thread.
    pub async fn mount(&self, specs: Vec<(String, McpServerSpec)>) -> Arc<McpMount> {
        self.mount_in(specs, None).await
    }

    /// The synchronous warm-check (O6-02 bullet 5): Some only when a
    /// cached mount exists for this exact key AND every stdio server in
    /// it is observably alive RIGHT NOW. The UI thread's driver build
    /// calls this instead of block_on(mount_in): a hit costs a mutex
    /// acquisition, a miss means the caller must defer rather than
    /// freeze. Liveness uses try_lock — a contended child lock means a
    /// call is in flight, which is itself proof of life; a dead-or-
    /// undeterminable process answers None (cold), never a corpse.
    pub fn peek_in(&self, specs: &[(String, McpServerSpec)], workspace: Option<&std::path::Path>) -> Option<Arc<McpMount>> {
        let key = pool_key(specs, workspace);
        let mount = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()?;
        for conn in &mount.0 {
            if let Some(child) = &conn.child {
                match child.try_lock() {
                    Ok(mut guard) => {
                        // Dead or undeterminable — either way NOT warm.
                        // try_wait errors mean we cannot prove life, and
                        // a maybe-corpse is never worth a frozen driver.
                        match guard.try_wait() {
                            Ok(None) => {}
                            _ => return None,
                        }
                    }
                    Err(_) => {} // in flight = alive
                }
            }
        }
        // A failure whose backoff has matured means mount_in would pay a
        // retry handshake synchronously — for a caller deciding whether
        // the pool is CHEAP to mount, that is cold, not warm. The GUI's
        // deferral machinery relies on this to move the retry into its
        // background warm task instead of the UI thread.
        if mount.2.iter().any(|f| f.due()) {
            return None;
        }
        Some(mount)
    }

    /// The workspace-scoped form (O6-01): the pool key binds the
    /// canonicalized workspace, because the processes it holds are
    /// workspace-rooted — two projects sharing one mcp.json must never
    /// inherit each other's browser/git server state through the pool.
    pub async fn mount_in(&self, specs: Vec<(String, McpServerSpec)>, workspace: Option<&std::path::Path>) -> Arc<McpMount> {
        let key = pool_key(&specs, workspace);
        // Fast path: a cached mount whose every stdio server still LIVES.
        // The liveness check is the eviction mechanism (O6-02) — a mount
        // holding even one dead process is stale whole, because partial
        // remount is a different task's problem and a half-dead toolset
        // is worse than a respawn.
        // A cached mount serves the fast path only when it is WHOLE:
        // every stdio server alive AND no failed server due for its
        // backoff retry. Either deficit drops into the singleflight —
        // dead processes for eviction, due failures for the retry pass
        // (O6-02 bullet 4).
        async fn mount_needs_work(mount: &McpMount) -> bool {
            for conn in &mount.0 {
                if conn.process_exited().await {
                    return true;
                }
            }
            mount.2.iter().any(|f| f.due())
        }
        let cached = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key).cloned();
        if let Some(mount) = &cached {
            if !mount_needs_work(mount).await {
                return mount.clone();
            }
        }
        // The singleflight: re-check inside the critical section — the
        // standard double-check, because the winner of a concurrent race
        // has already paid the handshake the loser would duplicate.
        let _flight = self.remount.lock().await;
        let cached = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key).cloned();
        if let Some(mount) = &cached {
            let mut any_dead = false;
            for conn in &mount.0 {
                if conn.process_exited().await {
                    any_dead = true;
                    break;
                }
            }
            if !any_dead {
                // Alive but possibly incomplete: retry the due failures.
                // The retry merges INTO the entry rather than respawning
                // the healthy servers — a workspace switch must not
                // re-handshake what never broke.
                if mount.2.iter().any(|f| f.due()) {
                    let mut connections = mount.0.clone();
                    let mut tools = mount.1.clone();
                    let mut failures = Vec::new();
                    for failure in &mount.2 {
                        if !failure.due() {
                            failures.push(failure.clone());
                            continue;
                        }
                        match McpConnection::spawn_with_cwd(&failure.server_name, &failure.spec, workspace).await {
                            Ok(conn) => {
                                eprintln!("[mcp] {} recovered: {} tools", failure.server_name, conn.tools.len());
                                tools.extend(proxies_for(&conn));
                                connections.push(conn);
                            }
                            Err(e) => {
                                failures.push(failure.retried(format!("{e:#}")));
                            }
                        }
                    }
                    let merged: McpMount = (connections, tools, failures);
                    let merged = Arc::new(merged);
                    self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(key, merged.clone());
                    return merged;
                }
                return mount.clone();
            }
        }
        let mount: McpMount = spawn_all_in(specs, workspace).await;
        if mount.0.is_empty() {
            // Nothing connected — do not cache failure. Retry semantics
            // stay exactly what they were before pooling existed. The
            // evicted corpse is gone either way: serving it would be
            // worse than the honest retry next time.
            self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&key);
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

    #[test]
    fn pool_key_binds_the_workspace() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let specs = vec![("s".to_string(), spec_with_headers(&[]))];
        let bare = pool_key(&specs, None);
        let in_a = pool_key(&specs, Some(dir_a.path()));
        let in_b = pool_key(&specs, Some(dir_b.path()));
        assert_ne!(in_a, in_b, "two projects sharing one mcp.json must never share server state");
        assert_ne!(bare, in_a, "the unscoped legacy key stays distinct from scoped ones");
        // Stability: the same workspace keys identically across calls —
        // a pool that re-keys itself is a cache that never hits.
        assert_eq!(in_a, pool_key(&specs, Some(dir_a.path())));
        // Canonicalization: a redundant-but-equal spelling lands on the
        // same key, or the pool fragments per spelling.
        let spelling = dir_a.path().join("..").join(dir_a.path().file_name().unwrap());
        if spelling.canonicalize().ok() == dir_a.path().canonicalize().ok() {
            assert_eq!(in_a, pool_key(&specs, Some(&spelling)), "spelling variants of one workspace share the key");
        }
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

    /// A minimal but REAL MCP server in python: completes the handshake
    /// and tools/list, then idles on stdin forever. Not a mock of the
    /// protocol — an independent implementation of exactly the frames
    /// the lifecycle tests need, run as a genuine child process so
    /// process death is an OS fact, not a flag.
    fn python_mcp_server(dir: &std::path::Path) -> Option<McpServerSpec> {
        let python = ["python3", "python"].iter().find(|c| {
            std::process::Command::new(c)
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })?;
        let script = dir.join("mini_mcp.py");
        std::fs::write(&script, r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    mid = msg.get("id")
    method = msg.get("method", "")
    if mid is None:
        continue
    if method == "initialize":
        out = {"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": msg.get("params", {}).get("protocolVersion", "2025-06-18"),
            "capabilities": {}, "serverInfo": {"name": "mini", "version": "0"}}}
    elif method == "tools/list":
        out = {"jsonrpc": "2.0", "id": mid, "result": {"tools": []}}
    else:
        out = {"jsonrpc": "2.0", "id": mid, "result": {}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#).unwrap();
        Some(McpServerSpec {
            command: python.to_string(),
            args: vec![script.display().to_string()],
            env: Default::default(),
            url: None,
            headers: Default::default(),
            timeout_secs: Some(10),
            trusted: false,
            on_injection_lint: None,
            tools: vec![],
            exclude_tools: vec![],
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dead_server_is_evicted_and_remounted() {
        let dir = tempfile::tempdir().unwrap();
        let Some(spec) = python_mcp_server(dir.path()) else {
            eprintln!("OPALINE-SKIP: no python for the lifecycle server");
            return;
        };
        let pool = McpPool::default();
        let specs = vec![("mini".to_string(), spec)];
        let first = pool.mount_in(specs.clone(), None).await;
        assert_eq!(first.0.len(), 1, "the mini server mounts: real handshake against a real process");
        assert!(!first.0[0].process_exited().await, "freshly mounted means alive");
        let first_conn = first.0[0].clone();

        // Same key while alive: the SAME connection object comes back —
        // pooling is reuse, not respawn.
        let again = pool.mount_in(specs.clone(), None).await;
        assert!(Arc::ptr_eq(&again.0[0], &first_conn), "a live mount is reused verbatim");

        // Kill the child externally — the OS fact of death, the way a
        // crashed server dies in production.
        {
            let child = first_conn.child.as_ref().expect("stdio server has a child");
            let _ = child.lock().await.kill().await;
        }
        // Reap visibility is asynchronous on some platforms — wait for
        // the exit to become observable instead of racing it.
        let mut dead = false;
        for _ in 0..50 {
            if first_conn.process_exited().await {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(dead, "the killed child is observably dead");

        // The next mount must NOT serve the corpse — a fresh connection,
        // alive, different object.
        let remounted = pool.mount_in(specs.clone(), None).await;
        assert_eq!(remounted.0.len(), 1, "the remount connected");
        assert!(
            !Arc::ptr_eq(&remounted.0[0], &first_conn),
            "a dead mount is never served again — this is the eviction"
        );
        assert!(!remounted.0[0].process_exited().await, "the remount is a live process");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn peek_in_reflects_warmth_and_death_synchronously() {
        let dir = tempfile::tempdir().unwrap();
        let Some(spec) = python_mcp_server(dir.path()) else {
            eprintln!("OPALINE-SKIP: no python for the lifecycle server");
            return;
        };
        let pool = McpPool::default();
        let specs = vec![("mini".to_string(), spec)];

        // Cold: no entry at all — the UI thread's cue to defer.
        assert!(pool.peek_in(&specs, None).is_none(), "cold pool peeks empty");

        // Warm: after a real mount the peek hits — the driver build's
        // zero-cost path.
        let mount = pool.mount_in(specs.clone(), None).await;
        assert_eq!(mount.0.len(), 1);
        assert!(pool.peek_in(&specs, None).is_some(), "warm pool peeks hit");

        // Dead: kill the child, wait for observable death — the peek
        // must go cold again, because serving a corpse into a fresh
        // driver is exactly what the deferral exists to prevent.
        {
            let child = mount.0[0].child.as_ref().expect("stdio child");
            let _ = child.lock().await.kill().await;
        }
        for _ in 0..50 {
            if mount.0[0].process_exited().await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(pool.peek_in(&specs, None).is_none(), "a dead mount peeks cold — never a corpse");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn partial_mount_retries_failures_with_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let Some(good_spec) = python_mcp_server(dir.path()) else {
            eprintln!("OPALINE-SKIP: no python for the lifecycle server");
            return;
        };
        // The bad server: same python, same mini-server implementation —
        // but its script does not exist YET. Creating it later is the
        // recovery event, controlled by the test rather than by timing.
        let bad_script = dir.path().join("late_server.py");
        let python = good_spec.command.clone();
        let bad_spec = McpServerSpec {
            command: python,
            args: vec![bad_script.display().to_string()],
            ..Default::default()
        };
        let pool = McpPool::default();
        let specs = vec![
            ("good".to_string(), good_spec),
            ("late".to_string(), bad_spec),
        ];

        // Mount 1: one connection, one structural failure — and the
        // mount IS cached because it is partial, not empty.
        let first = pool.mount_in(specs.clone(), None).await;
        assert_eq!(first.0.len(), 1, "the good server connected");
        assert_eq!(first.2.len(), 1, "the bad server's failure is structural, not a stderr line");
        assert_eq!(first.2[0].server_name, "late");
        assert!(
            !pool.entries.lock().unwrap().is_empty(),
            "a partial mount must enter the pool — its failures retry through it"
        );
        let good_conn = first.0[0].clone();

        // Mount 2 immediately: the fresh failure is due exactly once —
        // startup transients recover on the next switch. Still failing:
        // the retry generation now carries real backoff.
        let second = pool.mount_in(specs.clone(), None).await;
        assert_eq!(second.0.len(), 1, "still broken — the script is still missing");
        let attempts = {
            let entries = pool.entries.lock().unwrap();
            let entry = entries.values().next().expect("cached");
            entry.2.iter().find(|f| f.server_name == "late").map(|f| f.attempts)
        };
        assert_eq!(attempts, Some(1), "the retried failure escalated");
        // And crucially: the good server was never re-handshaken — the
        // retry merges into the entry, it does not respawn the healthy.
        assert!(
            Arc::ptr_eq(&second.0[0], &good_conn),
            "healthy servers survive retries untouched — only failures are re-spawned"
        );

        // Mount 3 immediately: backoff now guards — no retry, same entry
        // served, attempts unchanged.
        let third = pool.mount_in(specs.clone(), None).await;
        let attempts3 = {
            let entries = pool.entries.lock().unwrap();
            let entry = entries.values().next().expect("cached");
            entry.2.iter().find(|f| f.server_name == "late").map(|f| f.attempts)
        };
        assert_eq!(attempts3, Some(1), "backoff suppresses the retry storm — attempts unchanged");
        assert_eq!(third.0.len(), 1);

        // The recovery event: the script materializes. Backoff still
        // guards the fast path, so force the due state through the
        // pool's own entry — time manipulation, never logic manipulation.
        std::fs::write(&bad_script, std::fs::read_to_string(
            dir.path().join("mini_mcp.py")
        ).unwrap()).unwrap();
        // Entries hold Arc mounts — reconstruct wholesale with forced-due
        // failures (the pool's own data, manipulated in-crate).
        {
            let mut entries = pool.entries.lock().unwrap();
            let keys: Vec<u64> = entries.keys().cloned().collect();
            for key in keys {
                if let Some(mount) = entries.get(&key).cloned() {
                    let forced: Vec<MountFailure> = mount.2.iter().map(|f| {
                        let mut f = f.clone();
                        f.next_retry_after = std::time::Instant::now() - std::time::Duration::from_secs(1);
                        f
                    }).collect();
                    entries.insert(key, Arc::new((mount.0.clone(), mount.1.clone(), forced)));
                }
            }
        }

        // Mount 4: the retry fires, the late server recovers.
        let fourth = pool.mount_in(specs.clone(), None).await;
        assert_eq!(fourth.0.len(), 2, "the late server recovered through the retry: both connected");
        assert!(fourth.2.is_empty(), "no failures survive a successful retry");
        assert!(
            fourth.0.iter().any(|c| Arc::ptr_eq(c, &good_conn)),
            "the original good server is STILL the same process — recovery merged, never rebuilt"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_remount_yields_one_server_generation() {
        let dir = tempfile::tempdir().unwrap();
        let Some(spec) = python_mcp_server(dir.path()) else {
            eprintln!("OPALINE-SKIP: no python for the lifecycle server");
            return;
        };
        let pool = Arc::new(McpPool::default());
        let specs = vec![("mini".to_string(), spec)];
        let first = pool.mount_in(specs.clone(), None).await;
        assert_eq!(first.0.len(), 1);
        {
            let child = first.0[0].child.as_ref().expect("stdio server has a child");
            let _ = child.lock().await.kill().await;
        }
        // Wait for observable death BEFORE the race — otherwise a racer's
        // fast-path check can legitimately see a not-yet-reaped process
        // and the test measures OS timing instead of the singleflight.
        for _ in 0..50 {
            if first.0[0].process_exited().await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(first.0[0].process_exited().await, "corpse observably dead before the race");
        // Ten concurrent mounts racing over one corpse: the singleflight
        // means the losers re-check inside the critical section and reuse
        // the winner's fresh mount. Count spawn generations by counting
        // DISTINCT connection objects across all ten results.
        let mut handles = Vec::new();
        for _ in 0..10 {
            let pool = pool.clone();
            let specs = specs.clone();
            handles.push(tokio::spawn(async move { pool.mount_in(specs, None).await }));
        }
        let mut conns = Vec::new();
        for h in handles {
            let mount = h.await.unwrap();
            if let Some(conn) = mount.0.first() {
                conns.push(conn.clone());
            }
        }
        assert_eq!(conns.len(), 10, "every caller got a connection");
        let reference = conns[0].clone();
        assert!(
            conns.iter().all(|c| Arc::ptr_eq(c, &reference)),
            "singleflight: one respawn generation serves every racer —              ten concurrent remounts must not raise ten copies of the server"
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

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn spec_with(tools: &[&str], exclude: &[&str]) -> McpServerSpec {
        McpServerSpec {
            tools: tools.iter().map(|s| s.to_string()).collect(),
            exclude_tools: exclude.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn exact_and_prefix_patterns_match_as_documented() {
        assert!(tool_pattern_matches("browser_click", "browser_click"));
        assert!(tool_pattern_matches("browser_*", "browser_click"));
        assert!(tool_pattern_matches("browser_*", "browser_"));
        assert!(!tool_pattern_matches("browser_*", "browserless"));
        assert!(!tool_pattern_matches("browser_click", "browser_click2"));
        // A bare "*" matches everything — the honest read of the user's intent.
        assert!(tool_pattern_matches("*", "anything"));
        // A trailing star with no prefix is NOT treated as exact-star-text:
        // "*" alone is the prefix pattern with empty prefix.
    }

    #[test]
    fn exclude_wins_over_include_even_for_exact_names() {
        let spec = spec_with(&["browser_click", "browser_*"], &["browser_click"]);
        assert!(
            !tool_mounted(&spec, "browser_click"),
            "exclusion is the safe direction — the user cannot widen with the allow-list what they narrowed with the deny-list"
        );
        assert!(tool_mounted(&spec, "browser_type"), "sibling prefix entry still mounts");
    }

    #[test]
    fn empty_lists_mount_everything_and_exclude_alone_narrows() {
        let spec = spec_with(&[], &[]);
        assert!(tool_mounted(&spec, "anything"));
        let narrowed = spec_with(&[], &["browser_*"]);
        assert!(!tool_mounted(&narrowed, "browser_click"));
        assert!(tool_mounted(&narrowed, "filesystem_read"));
    }

    #[test]
    fn pool_fingerprint_reacts_to_exclude_changes() {
        let base = vec![("srv".to_string(), spec_with(&["a"], &[]))];
        let excluded = vec![("srv".to_string(), spec_with(&["a"], &["b"]))];
        assert_ne!(
            super::specs_fingerprint(&base),
            super::specs_fingerprint(&excluded),
            "a changed exclude list is a different mount — the pool must not serve the stale one"
        );
    }

    /// The discovery-path pin: filtering happens BEFORE proxies exist,
    /// against a real handshake — a server offering three tools mounts
    /// exactly the survivors of the filter pair.
    #[tokio::test(flavor = "multi_thread")]
    async fn discovery_applies_the_filter_pair_end_to_end() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let server = dir.path().join("mini.py");
        std::fs::write(
            &server,
            concat!(
                "import sys, json
",
                "for line in sys.stdin:
",
                "    try: msg = json.loads(line)
",
                "    except Exception: continue
",
                "    if msg.get('method') == 'initialize':
",
                "        print(json.dumps({'jsonrpc':'2.0','id':msg['id'],'result':{'protocolVersion':'2025-06-18','capabilities':{},'serverInfo':{'name':'mini','version':'0'}}}), flush=True)
",
                "    elif msg.get('method') == 'tools/list':
",
                "        tools = [{'name': n, 'description': 'x', 'inputSchema': {'type':'object'}} for n in ['browser_click','browser_type','fs_read']]
",
                "        print(json.dumps({'jsonrpc':'2.0','id':msg['id'],'result':{'tools': tools}}), flush=True)
",
            ),
        )
        .unwrap();
        let mut spec = McpServerSpec {
            command: "python3".into(),
            args: vec![server.to_string_lossy().into_owned()],
            tools: vec!["browser_*".into()],
            exclude_tools: vec!["browser_click".into()],
            ..Default::default()
        };
        if which_python().is_none() {
            eprintln!("OPALINE-SKIP: no python3 for the mini fixture");
            return;
        }
        spec.command = which_python().unwrap();
        let conn = McpConnection::spawn("mini", &spec).await.expect("handshake");
        let names: Vec<&str> = conn.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["browser_type"],
            "prefix include minus exact exclude, at discovery — the model never sees the rest"
        );
    }

    #[test]
    fn weight_counts_only_model_visible_tools_and_scales_with_schema() {
        let mk = |name: &str, desc_len: usize, schema: Value, visible: bool| McpToolInfo {
            name: name.to_string(),
            description: "x".repeat(desc_len),
            input_schema: schema,
            read_only: false,
            destructive: false,
            model_visible: visible,
        };
        let small = mk("a", 0, json!({"type": "object"}), true);
        let fat = mk("a", 400, json!({"type": "object", "properties": {"p": {"type": "string", "description": "yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"}}}), true);
        assert!(tool_weight_tokens(&fat) > tool_weight_tokens(&small) + 100,
            "descriptions and schema text dominate: {} vs {}", tool_weight_tokens(&fat), tool_weight_tokens(&small));
        // Invisible tools pay nothing — the whole point of the visibility bit.
        let servers = vec![(
            "srv".to_string(),
            vec![small.clone(), fat.clone(), mk("hidden", 4000, json!({"type": "object"}), false)],
        )];
        let (rows, total) = context_weight_of(&servers);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tools, 2, "hidden tool not counted");
        let expected = tool_weight_tokens(&small) + tool_weight_tokens(&fat);
        assert_eq!(rows[0].tokens, expected);
        assert_eq!(total, expected);
    }

    fn which_python() -> Option<String> {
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
}

#[cfg(test)]
mod shim_tests {
    /// The Windows batch-shim hole is probed logic, not hope: resolution
    /// prefers .exe pass-through, accepts .cmd/.bat as full paths, and
    /// PATH order is honored exactly.

    #[test]
    fn shim_resolution_matrix() {
        let dir = tempfile::tempdir().unwrap();
        let d1 = dir.path().join("d1");
        let d2 = dir.path().join("d2");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        // d1 carries only the cmd shim; d2 carries nothing relevant
        std::fs::write(d1.join("npx.cmd"), "shim").unwrap();
        let dirs = vec![d1.clone(), d2.clone()];
        let hit = super::resolve_script_shim_in_dirs("npx", &dirs);
        assert_eq!(hit, Some(d1.join("npx.cmd")));
        // a real exe anywhere in the winning dir means bare-name pass-through
        std::fs::write(d1.join("node.exe"), "exe").unwrap();
        assert_eq!(super::resolve_script_shim_in_dirs("node", &dirs), None);
        // explicit paths and extensions are user decisions, untouched
        assert_eq!(super::resolve_script_shim_in_dirs("C:\\tools\\npx", &dirs), None);
        assert_eq!(super::resolve_script_shim_in_dirs("npx.cmd", &dirs), None);
        assert_eq!(super::resolve_script_shim_in_dirs("./npx", &dirs), None);
        // nothing present: nothing invented
        assert_eq!(super::resolve_script_shim_in_dirs("definitely-absent-tool", &dirs), None);
        // PATH-order: a shim in d1 beats one in d2
        std::fs::write(d2.join("uvx.bat"), "shim2").unwrap();
        std::fs::write(d1.join("uvx.bat"), "shim1").unwrap();
        assert_eq!(super::resolve_script_shim_in_dirs("uvx", &dirs), Some(d1.join("uvx.bat")));
    }
}

