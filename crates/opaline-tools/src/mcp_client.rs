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
/// instead of learning yet another format.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpServerSpec {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
    pub destructive: bool,
}

/// The shared plumbing behind one server process: write half, the demux
/// table, id counter. Exists before the connection so the handshake can
/// ride the same machinery instead of a parallel one-off path.
struct Plumbing {
    stdin: Mutex<ChildStdin>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: AtomicU64,
}

impl Plumbing {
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

/// Live connection to one server. The child is held so Drop kills it —
/// an MCP server must never outlive the session that spawned it; orphaned
/// browser processes are how machines fill with invisible chromium.
pub struct McpConnection {
    pub server_name: String,
    plumbing: Plumbing,
    #[allow(dead_code)]
    child: Mutex<Child>,
    pub tools: Vec<McpToolInfo>,
}

impl McpConnection {
    /// Spawn the server, handshake, discover tools. A server that cannot
    /// handshake is not a connection — the error propagates and the
    /// caller degrades honestly.
    pub async fn spawn(server_name: &str, spec: &McpServerSpec) -> anyhow::Result<Arc<Self>> {
        let mut command = Command::new(&spec.command);
        command
            .args(&spec.args)
            .envs(&spec.env)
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

        let plumbing = Plumbing {
            stdin: Mutex::new(stdin),
            pending,
            next_id: AtomicU64::new(1),
        };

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
            .collect::<Vec<_>>();

        Ok(Arc::new(McpConnection {
            server_name: server_name.to_string(),
            plumbing,
            child: Mutex::new(child),
            tools,
        }))
    }

    /// Invoke one of the server's tools. The result shape per spec:
    /// `{content: [{type: "text", text: ...} | {type: "image", data, mimeType} | ...], isError?}`.
    /// Text parts flatten because opaline's evidence discipline speaks
    /// plain text; IMAGE parts are the vision channel — the whole point
    /// of a browser server's screenshot tool — and ride out in the third
    /// tuple slot as (mime, base64) for the runtime to inject. Other
    /// non-text parts are described, never dropped silently.
    pub async fn call_tool(&self, name: &str, args: Value) -> anyhow::Result<(String, bool, Vec<(String, String)>)> {
        let resp = self
            .plumbing
            .rpc("tools/call", json!({"name": name, "arguments": args}))
            .await?;
        let result = resp.get("result").cloned().unwrap_or(json!({}));
        let is_error = result.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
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
        Ok((text, is_error, images))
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
                format!("MCP tool {} of server {}", self.remote_name, self.conn.server_name)
            } else {
                format!("[{}] {}", self.conn.server_name, self.description)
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
            crate::framework::RiskClass::Destructive
        } else if self.read_only {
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

fn user_mcp_path() -> Option<std::path::PathBuf> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .map(|h| std::path::PathBuf::from(h).join(".opaline").join("mcp.json"))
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
