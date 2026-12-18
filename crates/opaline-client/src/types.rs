//! Wire types for the OpenCode V2 server API.
//!
//! Only the fields the GUI renders are modelled. Everything else is ignored
//! by serde, so a server that grows new fields keeps working, and optional
//! fields stay optional.

use serde::Deserialize;
use serde_json::Value;

/// Every successful API response wraps its payload in `data`.
#[derive(Debug, Clone, Deserialize)]
pub struct Envelope<T> {
    pub data: T,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Cursor {
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionsPage {
    #[serde(default)]
    pub data: Vec<SessionInfo>,
    #[serde(default)]
    pub cursor: Cursor,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MessagesPage {
    #[serde(default)]
    pub data: Vec<Message>,
    #[serde(default)]
    pub cursor: Cursor,
}

/// `Location.PublicRef`: the directory a session belongs to.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LocationRef {
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default, rename = "projectID")]
    pub project_id: Option<String>,
}

/// Timestamps are epoch milliseconds on the wire; older or newer servers may
/// send them as strings, so they are kept as JSON and parsed lazily.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionTime {
    #[serde(default)]
    pub created: Option<Value>,
    #[serde(default)]
    pub updated: Option<Value>,
    #[serde(default)]
    pub busy: Option<Value>,
    #[serde(default)]
    pub idle: Option<Value>,
    #[serde(default)]
    pub viewed: Option<Value>,
    #[serde(default)]
    pub archived: Option<Value>,
}

impl SessionTime {
    pub fn created_millis(&self) -> Option<i64> {
        millis(self.created.as_ref())
    }
    pub fn updated_millis(&self) -> Option<i64> {
        millis(self.updated.as_ref()).or_else(|| self.created_millis())
    }
    pub fn busy(&self) -> bool {
        self.busy.is_some() && self.idle.is_none()
    }
}

/// A timestamp in milliseconds from a JSON number or numeric string.
pub fn millis(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    #[serde(default, rename = "parentID")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub location: LocationRef,
    #[serde(default)]
    pub time: SessionTime,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<Value>,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub tokens: Option<Value>,
}

impl SessionInfo {
    pub fn title_or_id(&self) -> String {
        match &self.title {
            Some(t) if !t.trim().is_empty() => t.clone(),
            _ => self.id.clone(),
        }
    }
    pub fn directory(&self) -> Option<&str> {
        self.location.directory.as_deref()
    }
    pub fn sort_key(&self) -> i64 {
        self.time.updated_millis().unwrap_or(0)
    }

    /// Spend of the session in USD (the server reports per-session cost).
    pub fn cost_usd(&self) -> f64 {
        self.cost.unwrap_or(0.0)
    }

    /// Input+output+reasoning tokens, for a compact usage label.
    pub fn token_total(&self) -> u64 {
        let Some(t) = &self.tokens else { return 0 };
        ["input", "output", "reasoning"]
            .iter()
            .filter_map(|k| t.get(*k).and_then(|v| v.as_u64()))
            .sum()
    }

    /// `$0.0123 · 12.3k tok` (empty when nothing was used yet).
    pub fn usage_label(&self) -> String {
        let cost = self.cost_usd();
        let tokens = self.token_total();
        if cost <= 0.0 && tokens == 0 {
            return String::new();
        }
        if cost > 0.0 {
            format!("${cost:.4} · {} tok", short_count(tokens))
        } else {
            format!("{} tok", short_count(tokens))
        }
    }
}

/// 999, 12.3k, 1.2M.
pub fn short_count(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        format!("{:.1}M", n as f64 / 1e6)
    }
}

/// One entry of the session timeline. `type` decides which of the optional
/// fields is meaningful, so it stays a flat lenient struct rather than a
/// tagged enum that would reject a message type it does not know yet.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Message {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    /// Plain text of user, synthetic, system and skill messages.
    #[serde(default)]
    pub text: Option<String>,
    /// Short human-readable label (system updates, synthetic messages).
    #[serde(default)]
    pub description: Option<String>,
    /// Assistant content parts (text, reasoning, tool calls).
    #[serde(default)]
    pub content: Vec<ContentPart>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<Value>,
    #[serde(default)]
    pub time: Option<Value>,
    #[serde(default)]
    pub error: Option<Value>,
    /// Shell command messages.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// Shell output: a string or the `{output, cursor, size, truncated}` page.
    #[serde(default)]
    pub output: Option<Value>,
    #[serde(default)]
    pub exit: Option<i32>,
    /// Attachments of a user message.
    #[serde(default)]
    pub files: Vec<MessageFile>,
}

/// `FileSystem.Entry`: one child of a listed directory, relative to the
/// requested location.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FsEntry {
    pub path: String,
    #[serde(rename = "type", default)]
    pub kind: String,
}

impl FsEntry {
    pub fn is_dir(&self) -> bool {
        self.kind == "directory"
    }
    /// Last path component without a trailing separator.
    pub fn name(&self) -> String {
        let trimmed = self.path.trim_end_matches(['/', '\\']);
        trimmed
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(trimmed)
            .to_string()
    }
}

/// `Pty.Info`: one pseudo-terminal session of the server.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PtyInfo {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub pid: u32,
}

/// `Permission.Request`: the agent asks whether it may run an action.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    #[serde(default, rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub message: Option<String>,
}

impl PermissionRequest {
    /// One-line description for the prompt dialog.
    pub fn summary(&self) -> String {
        let res = self.resources.join(", ");
        if res.is_empty() {
            format!("{}: (no resources)", self.action)
        } else {
            format!("{}: {res}", self.action)
        }
    }
}

/// Decisions the server accepts for a permission request.
pub const PERMISSION_DECISIONS: [&str; 3] = ["once", "always", "reject"];

/// `Mcp.Server`: one configured MCP server.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpServer {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: McpStatus,
}

/// `Mcp.Status`: connected / pending / disabled / failed / needs_auth.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpStatus {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

impl McpServer {
    pub fn label(&self) -> String {
        self.title.clone().unwrap_or_else(|| self.name.clone())
    }
}

/// `Command.Info`: one slash command the server offers.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

impl CommandInfo {
    pub fn label(&self) -> String {
        match &self.description {
            Some(d) if !d.is_empty() => format!("/{}  {d}", self.name),
            _ => format!("/{}", self.name),
        }
    }
}

/// `Skill.Info`: one skill registered on the server.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SkillInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Whether the model may load the skill on its own.
    #[serde(default)]
    pub autoinvoke: Option<bool>,
    #[serde(default)]
    pub path: String,
    /// The SKILL.md body (empty for skills that load their files on demand).
    #[serde(default)]
    pub content: String,
}

/// `Reference.Info`: a project directory or repository the server exposes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReferenceInfo {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source: Value,
}

impl ReferenceInfo {
    /// `source.type == "local"` (a directory) versus `"git"`.
    pub fn kind(&self) -> String {
        self.source
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or("local")
            .to_string()
    }
}

/// `Model.Info`: one model the server can run.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default, rename = "providerID")]
    pub provider_id: String,
    #[serde(default, rename = "modelID")]
    pub model_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub capabilities: Option<Value>,
}

impl ModelInfo {
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            format!("{}/{}", self.provider_id, self.id)
        } else {
            format!("{} ({})", self.name, self.provider_id)
        }
    }

    /// Whether the model accepts image input (drives the attachment hint).
    pub fn accepts_images(&self) -> bool {
        self.capabilities
            .as_ref()
            .and_then(|c| c.get("input"))
            .and_then(|i| i.as_array())
            .map(|a| a.iter().any(|v| v.as_str() == Some("image")))
            .unwrap_or(false)
    }
}

/// `Agent.Info`: one agent of the server.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub hidden: bool,
}

/// `Vcs.Info`: version-control provider and branches.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VcsInfo {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub branch: VcsBranch,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct VcsBranch {
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
}

/// `Vcs.FileStatus`: one changed file in the working tree.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VcsFileStatus {
    pub file: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub status: String,
}

/// `FileDiff.Info`: unified patch of one file.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileDiff {
    pub file: String,
    #[serde(default)]
    pub patch: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub status: String,
}

/// One attachment stored on a user message.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MessageFile {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

impl MessageFile {
    /// Short label for the transcript.
    pub fn label(&self) -> String {
        let full = self.name.clone().or_else(|| self.uri.clone()).unwrap_or_default();
        let cut = crate::types::truncate_utf8(&full, 60);
        let mut name = cut.to_string();
        if cut.len() < full.len() {
            name.push_str("...");
        }
        match &self.mime {
            Some(m) if !m.is_empty() => format!("{name} ({m})"),
            _ => name,
        }
    }
}

impl Message {
    pub fn created_millis(&self) -> Option<i64> {
        let t = self.time.as_ref()?;
        millis(t.get("created"))
    }
    /// True for messages the user wrote.
    pub fn is_user(&self) -> bool {
        self.kind == "user"
    }
    pub fn is_assistant(&self) -> bool {
        self.kind == "assistant"
    }
    pub fn is_idle(&self) -> bool {
        self.kind == "idle"
    }

    /// Shell output text: the plain string, or the `output` field of the
    /// `{output, cursor, size, truncated}` page the server sends.
    pub fn output_text(&self) -> String {
        match &self.output {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v
                .get("output")
                .and_then(|o| o.as_str())
                .unwrap_or_default()
                .to_string(),
            None => String::new(),
        }
    }
}

/// Context occupancy of one session (`session.contextUsage`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContextUsage {
    /// Token estimate over the whole prompt when no provider measurement
    /// exists yet.
    #[serde(default, rename = "estimatedTotal")]
    pub estimated_total: u64,
    #[serde(default)]
    pub window: ContextWindow,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContextWindow {
    /// Tokens measured by the provider at the last step.
    #[serde(default)]
    pub measured: u64,
    /// Model context window; zero when the session has no model yet.
    #[serde(default)]
    pub limit: u64,
    #[serde(default)]
    pub last_output: u64,
    #[serde(default)]
    pub last_reasoning: u64,
}

impl ContextUsage {
    /// Occupied tokens: the provider measurement when present, else the
    /// prompt estimate.
    pub fn used(&self) -> u64 {
        if self.window.measured > 0 {
            self.window.measured
        } else {
            self.estimated_total
        }
    }
}

/// `Project.Info`: one project the server knows about.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectInfo {
    pub id: String,
    #[serde(default)]
    pub canonical: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub sandboxes: Vec<String>,
}

impl ProjectInfo {
    /// Canonical directory with normalized separators for comparisons.
    pub fn directory(&self) -> Option<String> {
        self.canonical.as_deref().map(normalize_path)
    }
}

/// `Worktree.Directory`: a checkout root or linked worktree.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorktreeEntry {
    pub directory: String,
    #[serde(default)]
    pub strategy: Option<String>,
}

/// Longest prefix of `s` no longer than `max` bytes that ends on a character
/// boundary (str indexing panics inside a multi-byte character).
pub fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Path with unified separators, for comparing Windows and server paths.
pub fn normalize_path(p: &str) -> String {
    let n = p.replace('\\', "/");
    let n = n.trim_end_matches('/');
    if cfg!(windows) {
        n.to_lowercase()
    } else {
        n.to_string()
    }
}

/// One assistant content part.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContentPart {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    /// Tool name for tool parts.
    #[serde(default)]
    pub tool: Option<String>,
    /// Tool state: streaming / running / completed / error with input/output.
    #[serde(default)]
    pub state: Option<Value>,
}

impl ContentPart {
    /// Short one-line status for a tool part (`completed`, `running`, ...).
    pub fn tool_status(&self) -> &str {
        self.state
            .as_ref()
            .and_then(|s| s.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
    }

    /// Tool input or output text, when the tool part carries one.
    pub fn tool_detail(&self) -> Option<String> {
        let state = self.state.as_ref()?;
        for key in ["output", "input", "error"] {
            if let Some(v) = state.get(key) {
                match v {
                    Value::String(s) => return Some(s.clone()),
                    Value::Null => {}
                    other => return Some(other.to_string()),
                }
            }
        }
        None
    }
}
