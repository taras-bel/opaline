//! Blocking HTTP client for one OpenCode server.
//!
//! The GUI runs every call on a worker thread, so a blocking client keeps the
//! event loop free of an async runtime. Requests carry the optional Basic
//! credentials (`opencode` user) and the optional `x-opencode-directory`
//! header that selects the location of a request.

use crate::event::EventStream;
use crate::types::{Envelope, Message, MessagesPage, SessionInfo, SessionsPage};
use anyhow::{bail, Context, Result};
use reqwest::blocking::{Client as HttpClient, RequestBuilder, Response};
use reqwest::Method;
use serde_json::Value;

const MAX_ERROR_BODY: usize = 600;

#[derive(Clone)]
pub struct Client {
    base: String,
    http: HttpClient,
    password: Option<String>,
    directory: Option<String>,
}

impl Client {
    /// `base` is like `http://127.0.0.1:4096` (no trailing slash required).
    pub fn new(base: &str, password: Option<String>, directory: Option<String>) -> Result<Self> {
        let base = base.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            bail!("empty server URL");
        }
        let http = HttpClient::builder()
            .user_agent(concat!("opaline/", env!("CARGO_PKG_VERSION")))
            // Local servers answer immediately; do not hang a worker forever.
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(600))
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            base,
            http,
            password,
            directory,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn directory(&self) -> Option<&str> {
        self.directory.as_deref()
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{}{}", self.base, path)
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let mut r = self.http.request(method, self.url(path));
        if let Some(p) = &self.password {
            r = r.basic_auth("opencode", Some(p));
        }
        if let Some(d) = &self.directory {
            r = r.header("x-opencode-directory", d);
        }
        r
    }

    fn check(resp: Response) -> Result<Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().unwrap_or_default();
        let body = body.trim();
        let body = crate::types::truncate_utf8(body, MAX_ERROR_BODY);
        if body.is_empty() {
            bail!("server returned HTTP {status}");
        }
        bail!("server returned HTTP {status}: {body}");
    }

    fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self.request(Method::GET, path).send().context("GET request failed")?;
        let resp = Self::check(resp)?;
        resp.json::<T>()
            .with_context(|| format!("decoding response of {path}"))
    }

    fn post_json<T: serde::de::DeserializeOwned>(&self, path: &str, body: Value) -> Result<T> {
        let resp = self
            .request(Method::POST, path)
            .json(&body)
            .send()
            .context("POST request failed")?;
        let resp = Self::check(resp)?;
        resp.json::<T>().context("decoding response")
    }

    /// Newest sessions first.
    pub fn sessions(&self, limit: Option<usize>) -> Result<Vec<SessionInfo>> {
        let path = match limit {
            Some(n) => format!("/api/session?limit={n}"),
            None => "/api/session".to_string(),
        };
        let page: SessionsPage = self.get_json(&path)?;
        let mut sessions = page.data;
        sessions.sort_by_key(|s| std::cmp::Reverse(s.sort_key()));
        Ok(sessions)
    }

    pub fn session(&self, id: &str) -> Result<SessionInfo> {
        let e: Envelope<SessionInfo> = self.get_json(&format!("/api/session/{id}"))?;
        Ok(e.data)
    }

    pub fn create_session(&self, title: Option<&str>) -> Result<SessionInfo> {
        let mut body = serde_json::Map::new();
        if let Some(t) = title {
            body.insert("title".into(), serde_json::json!(t));
        }
        // session.create defaults to the SERVER's working directory; the
        // x-opencode-directory header does not select its location. Send it
        // explicitly so sessions land where this client points.
        if let Some(d) = &self.directory {
            body.insert("location".into(), serde_json::json!({ "directory": d }));
        }
        let e: Envelope<SessionInfo> = self.post_json("/api/session", Value::Object(body))?;
        Ok(e.data)
    }

    /// Same client pointed at another location (directory). Used to open a
    /// session inside a worktree without rebuilding the connection.
    pub fn with_directory(&self, directory: Option<String>) -> Self {
        let mut c = self.clone();
        c.directory = directory;
        c
    }

    /// Projects known to the server (`GET /api/project`).
    pub fn projects(&self) -> Result<Vec<crate::types::ProjectInfo>> {
        self.get_json("/api/project")
    }

    /// Worktrees of one project (`GET /api/worktree?projectID=`).
    pub fn worktrees(&self, project_id: &str) -> Result<Vec<crate::types::WorktreeEntry>> {
        self.get_json(&format!("/api/worktree?projectID={project_id}"))
    }

    /// Create a git worktree for a project; returns its directory.
    pub fn create_worktree(
        &self,
        project_id: &str,
        name: Option<&str>,
        branch: Option<&str>,
    ) -> Result<String> {
        let mut body = serde_json::Map::new();
        body.insert("projectID".into(), serde_json::json!(project_id));
        if let Some(n) = name.filter(|n| !n.is_empty()) {
            body.insert("name".into(), serde_json::json!(n));
        }
        if let Some(b) = branch.filter(|b| !b.is_empty()) {
            body.insert("branch".into(), serde_json::json!(b));
        }
        let info: serde_json::Value = self.post_json("/api/worktree", Value::Object(body))?;
        info.get("directory")
            .and_then(|d| d.as_str())
            .map(|s| s.to_string())
            .context("worktree.create returned no directory")
    }

    /// Remove a worktree (`force` for dirty trees).
    pub fn remove_worktree(&self, project_id: &str, directory: &str, force: bool) -> Result<()> {
        let resp = self
            .request(Method::DELETE, "/api/worktree")
            .json(&serde_json::json!({
                "projectID": project_id,
                "directory": directory,
                "force": force,
            }))
            .send()
            .context("DELETE worktree failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Update mutable session properties (only the title is exposed here).
    pub fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let resp = self
            .request(Method::PATCH, &format!("/api/session/{id}"))
            .json(&serde_json::json!({ "title": title }))
            .send()
            .context("PATCH request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    pub fn delete_session(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/session/{id}"))
            .send()
            .context("DELETE request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Full timeline of a session, oldest first (the server pages newest
    /// first by default; the GUI wants chronological order). With `limit` set
    /// this is the newest `limit` messages, not the oldest: the server applies
    /// the limit before the order is reversed.
    pub fn messages(&self, id: &str, limit: Option<usize>) -> Result<Vec<Message>> {
        let mut page = self.messages_page(id, limit, None)?;
        page.data.reverse();
        Ok(page.data)
    }

    /// One page of messages, newest first (`order=desc`), plus the cursor of
    /// the next (older) page. With a cursor the server carries the filters of
    /// the first request, so `order` must not be sent again.
    pub fn messages_page(
        &self,
        id: &str,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Result<MessagesPage> {
        let mut path = format!("/api/session/{id}/message");
        let mut query = Vec::new();
        if let Some(n) = limit {
            query.push(format!("limit={n}"));
        }
        match cursor {
            Some(c) => query.push(format!("cursor={}", percent_encode(c))),
            None => query.push("order=desc".to_string()),
        }
        path.push('?');
        path.push_str(&query.join("&"));
        self.get_json(&path)
    }

    /// Queue a user message; returns once it is queued, not when the agent
    /// finishes. `resume` starts the agent (default on the server).
    pub fn prompt(&self, id: &str, text: &str) -> Result<()> {
        self.prompt_with_files(id, text, &[])
    }

    /// Like [`Client::prompt`] but attaches local files (images, documents)
    /// the model can read. `resume=false` keeps the message in the inbox
    /// without starting the agent, which is useful for tests.
    pub fn prompt_with_files(
        &self,
        id: &str,
        text: &str,
        files: &[crate::media::PromptFile],
    ) -> Result<()> {
        match self.prompt_files_raw(id, text, files, true) {
            Err(e) if files.is_empty() => Err(e),
            other => other.map(|_| ()),
        }
    }

    /// Send a prompt with explicit `resume`; returns the queued inbox item.
    pub fn prompt_files_raw(
        &self,
        id: &str,
        text: &str,
        files: &[crate::media::PromptFile],
        resume: bool,
    ) -> Result<Value> {
        let mut body = serde_json::Map::new();
        body.insert("text".into(), serde_json::json!(text));
        if !files.is_empty() {
            let list: Vec<Value> = files
                .iter()
                .map(|f| serde_json::json!({ "uri": f.uri, "name": f.name }))
                .collect();
            body.insert("files".into(), Value::Array(list));
        }
        if !resume {
            body.insert("resume".into(), serde_json::json!(false));
        }
        self.post_json(&format!("/api/session/{id}/prompt"), Value::Object(body))
    }

    /// Pending inbox items of a session (not yet delivered to the agent).
    pub fn inbox(&self, id: &str) -> Result<Vec<Value>> {
        let page: Value = self.get_json(&format!("/api/session/{id}/inbox"))?;
        Ok(page
            .get("data")
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// Cancel one pending inbox item.
    pub fn cancel_inbox(&self, id: &str, inbox_id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/session/{id}/inbox/{inbox_id}"))
            .send()
            .context("DELETE inbox failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Stop the session's agent if it runs in this server process.
    pub fn interrupt(&self, id: &str) -> Result<bool> {
        let v: Value = self.post_json(&format!("/api/session/{id}/interrupt"), Value::Null)?;
        Ok(v.get("interrupted").and_then(|b| b.as_bool()).unwrap_or(false))
    }

    /// Run one shell command in the session's working directory (no model is
    /// involved). The result appears in the timeline as a `shell` message.
    pub fn shell(&self, id: &str, command: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/shell"))
            .json(&serde_json::json!({ "command": command }))
            .send()
            .context("session.shell request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Run a non-interactive shell command on the server (same shell as the
    /// terminal, working directory = location); returns its info.
    pub fn shell_create(&self, command: &str) -> Result<Value> {
        let v: Value = self.post_json("/api/shell", serde_json::json!({ "command": command }))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// One shell command's info: status (running/exited/timeout/killed) and
    /// the exit code once it exited.
    pub fn shell_get(&self, id: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!("/api/shell/{id}"))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Captured combined stdout/stderr of a shell command.
    pub fn shell_output(&self, id: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!("/api/shell/{id}/output"))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Terminate and remove one shell command and its retained output.
    pub fn shell_remove(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/shell/{id}"))
            .send()
            .context("shell remove request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Add a message the model reads as user input but the user didn't type.
    /// `resume=false` keeps it in the inbox without starting the agent.
    pub fn synthetic(&self, id: &str, text: &str, resume: bool) -> Result<Value> {
        let mut body = serde_json::Map::new();
        body.insert("text".into(), serde_json::json!(text));
        if !resume {
            body.insert("resume".into(), serde_json::json!(false));
        }
        self.post_json(&format!("/api/session/{id}/synthetic"), Value::Object(body))
    }

    /// SSE stream of server events (all types unless filtered server-side).
    pub fn events(&self) -> Result<EventStream> {
        let resp = self
            .request(Method::GET, "/api/event")
            .header("accept", "text/event-stream")
            .send()
            .context("opening event stream")?;
        let resp = Self::check(resp)?;
        Ok(EventStream::new(Box::new(resp)))
    }

    /// List a directory of the location (`path`: absolute or relative to the
    /// location directory, empty for the root).
    pub fn fs_list(&self, path: Option<&str>) -> Result<Vec<crate::types::FsEntry>> {
        let query = match path {
            Some(p) if !p.is_empty() => format!("?path={}", percent_encode(p)),
            _ => String::new(),
        };
        let v: Value = self.get_json(&format!("/api/fs/list{query}"))?;
        let data = v.get("data").cloned().unwrap_or(Value::Array(Vec::new()));
        serde_json::from_value(data).context("decoding fs.list")
    }

    /// Ranked file search by name/content (`fs.find`), used by quick open.
    pub fn fs_find(&self, query: &str, limit: usize) -> Result<Vec<crate::types::FsEntry>> {
        let v: Value = self.get_json(&format!(
            "/api/fs/find?query={}&limit={}",
            percent_encode(query),
            limit.max(1)
        ))?;
        let data = v.get("data").cloned().unwrap_or(Value::Array(Vec::new()));
        serde_json::from_value(data).context("decoding fs.find")
    }

    /// Read one file of the location; the path is confined to it server-side.
    pub fn fs_read(&self, path: &str) -> Result<Vec<u8>> {
        let resp = self
            .request(Method::GET, &format!("/api/fs/read/{}", percent_encode(path)))
            .send()
            .context("fs.read request failed")?;
        let resp = Self::check(resp)?;
        Ok(resp.bytes().context("reading fs.read body")?.to_vec())
    }

    /// Write a file of the location (path relative to it, or absolute);
    /// missing parent directories are created. Returns the resolved path.
    pub fn fs_write(&self, path: &str, data: &[u8]) -> Result<String> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/experimental/fs/write?path={}", percent_encode(path)),
            )
            .header("content-type", "application/octet-stream")
            .body(data.to_vec())
            .send()
            .context("fs.write request failed")?;
        let resp = Self::check(resp)?;
        let v: Value = resp.json().context("decoding fs.write")?;
        Ok(match v.get("data") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        })
    }

    /// Fork a session: a child session with its history before `before`
    /// (the whole history when omitted).
    pub fn fork_session(&self, id: &str, before: Option<&str>) -> Result<SessionInfo> {
        let body = match before {
            Some(m) => serde_json::json!({ "before": m }),
            None => serde_json::json!({}),
        };
        let e: Envelope<SessionInfo> =
            self.post_json(&format!("/api/session/{id}/fork"), body)?;
        Ok(e.data)
    }

    /// Pending permission requests of a session.
    pub fn permission_requests(&self, id: &str) -> Result<Vec<crate::types::PermissionRequest>> {
        let v: Value = self.get_json(&format!("/api/session/{id}/permission"))?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding permission requests")
    }

    /// Answer a permission request: once, always or reject.
    pub fn reply_permission(
        &self,
        session: &str,
        request: &str,
        decision: &str,
        message: Option<&str>,
    ) -> Result<()> {
        if !crate::types::PERMISSION_DECISIONS.contains(&decision) {
            bail!("invalid permission decision {decision}");
        }
        let mut body = serde_json::Map::new();
        body.insert("decision".into(), Value::String(decision.to_string()));
        if let Some(m) = message.filter(|m| !m.is_empty()) {
            body.insert("message".into(), Value::String(m.to_string()));
        }
        let resp = self
            .request(
                Method::POST,
                &format!("/api/session/{session}/permission/{request}/reply"),
            )
            .json(&Value::Object(body))
            .send()
            .context("permission reply request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Pending forms of a session (structured questions for the user).
    pub fn forms(&self, id: &str) -> Result<Vec<Value>> {
        let v: Value = self.get_json(&format!("/api/session/{id}/form"))?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Answer a form with `{ field key: value }`.
    pub fn reply_form(&self, session: &str, form: &str, answer: Value) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{session}/form/{form}/reply"))
            .json(&serde_json::json!({ "answer": answer }))
            .send()
            .context("form reply request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Dismiss a form, optionally telling the asker why.
    pub fn cancel_form(&self, session: &str, form: &str, message: Option<&str>) -> Result<()> {
        let query = match message.filter(|m| !m.is_empty()) {
            Some(m) => format!("?message={}", percent_encode(m)),
            None => String::new(),
        };
        let resp = self
            .request(Method::DELETE, &format!("/api/session/{session}/form/{form}{query}"))
            .send()
            .context("form cancel request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Start a shell session (default command of the server).
    pub fn pty_create(&self, title: Option<&str>) -> Result<crate::types::PtyInfo> {
        let body = match title {
            Some(t) => serde_json::json!({ "title": t }),
            None => serde_json::json!({}),
        };
        let v: Value = self.post_json("/api/pty", body)?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Null))
            .context("decoding pty info")
    }

    /// Single-use WebSocket ticket for a PTY (valid ~60 s).
    pub fn pty_ticket(&self, id: &str) -> Result<String> {
        let resp = self
            .request(Method::POST, &format!("/api/pty/{id}/connect-token"))
            .header("x-opencode-ticket", "1")
            .send()
            .context("pty ticket request failed")?;
        let resp = Self::check(resp)?;
        let v: Value = resp.json().context("decoding pty ticket")?;
        v.get("data")
            .and_then(|d| d.get("ticket"))
            .and_then(|t| t.as_str())
            .map(|s| s.to_string())
            .context("pty ticket missing in response")
    }

    /// WebSocket URL of a PTY connection (`cursor=-1`: live output only).
    pub fn pty_ws_url(&self, id: &str, ticket: &str) -> String {
        let base = self.base.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1);
        let mut url = format!("{base}/api/pty/{id}/connect?ticket={ticket}&cursor=-1");
        if let Some(d) = &self.directory {
            url.push_str(&format!("&location[directory]={}", percent_encode(d)));
        }
        url
    }

    /// Resize the terminal viewport.
    pub fn pty_resize(&self, id: &str, cols: u32, rows: u32) -> Result<()> {
        let resp = self
            .request(Method::PUT, &format!("/api/pty/{id}"))
            .json(&serde_json::json!({ "size": { "cols": cols, "rows": rows } }))
            .send()
            .context("pty resize request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Terminals attached to a session (persistent PTY prototype).
    pub fn session_terminals(&self, session: &str) -> Result<Vec<Value>> {
        let v: Value =
            self.get_json(&format!("/api/experimental/session/{session}/terminal"))?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Create a terminal attached to a session; returns its info.
    pub fn create_session_terminal(
        &self,
        session: &str,
        title: &str,
        cols: u32,
        rows: u32,
    ) -> Result<Value> {
        let v: Value = self.post_json(
            &format!("/api/experimental/session/{session}/terminal"),
            serde_json::json!({
                "args": [],
                "env": {},
                "title": title,
                "size": { "cols": cols.max(1), "rows": rows.max(1) },
            }),
        )?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Single-use ticket for a persistent PTY WebSocket connection.
    pub fn persistent_pty_ticket(&self, id: &str) -> Result<String> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/experimental/persistent-pty/{id}/connect-token"),
            )
            .header("x-opencode-ticket", "1")
            .send()
            .context("persistent pty ticket request failed")?;
        let resp = Self::check(resp)?;
        let v: Value = resp.json().context("decoding persistent pty ticket")?;
        v.get("data")
            .and_then(|d| d.get("ticket"))
            .and_then(|t| t.as_str())
            .map(|s| s.to_string())
            .context("persistent pty ticket missing in response")
    }

    /// WebSocket URL of a persistent PTY; `cursor` 0 replays the retained
    /// output, -1 streams only new output.
    pub fn persistent_pty_ws_url(&self, id: &str, ticket: &str, cursor: i64) -> String {
        let base = self.base.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1);
        let mut url =
            format!("{base}/api/experimental/persistent-pty/{id}/connect?ticket={ticket}&cursor={cursor}");
        if let Some(d) = &self.directory {
            url.push_str(&format!("&location[directory]={}", percent_encode(d)));
        }
        url
    }

    /// Resize (and keep the user title of) a persistent PTY.
    pub fn resize_persistent_pty(&self, id: &str, cols: u32, rows: u32) -> Result<()> {
        let resp = self
            .request(Method::PUT, &format!("/api/experimental/persistent-pty/{id}"))
            .json(&serde_json::json!({ "size": { "cols": cols.max(1), "rows": rows.max(1) } }))
            .send()
            .context("persistent pty resize request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Remove a persistent PTY and its shell.
    pub fn remove_persistent_pty(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/experimental/persistent-pty/{id}"))
            .send()
            .context("persistent pty remove request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Terminate and remove a PTY session.
    pub fn pty_remove(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/pty/{id}"))
            .send()
            .context("pty remove request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Export a complete projected transcript (`{ info, messages }`).
    /// `sanitize` redacts titles, text, file data, paths and metadata.
    pub fn session_export(&self, id: &str, sanitize: bool) -> Result<Value> {
        let v: Value = self.get_json(&format!(
            "/api/experimental/session/{id}/export?sanitize={}",
            if sanitize { "true" } else { "false" }
        ))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Configured MCP servers and their status.
    pub fn mcp_servers(&self) -> Result<Vec<crate::types::McpServer>> {
        let v: Value = self.get_json("/api/mcp")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding mcp servers")
    }

    /// Skills registered on the server (disk, built-in and MCP sources).
    pub fn skills(&self) -> Result<Vec<crate::types::SkillInfo>> {
        let v: Value = self.get_json("/api/skill")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding skills")
    }

    /// One file of a skill, `SKILL.md` when `file` is empty (the body without
    /// frontmatter). The path may contain slashes.
    pub fn skill_file(&self, id: &str, file: &str) -> Result<Vec<u8>> {
        let file = if file.is_empty() { "SKILL.md" } else { file };
        let resp = self
            .request(
                Method::GET,
                &format!("/api/experimental/skill/{}/file/{}", percent_encode(id), percent_encode(file)),
            )
            .send()
            .context("skill file request failed")?;
        let resp = Self::check(resp)?;
        Ok(resp.bytes().context("reading skill file")?.to_vec())
    }

    /// Activate a skill in a session (appends a skill message and resumes the
    /// agent unless `resume` is false).
    pub fn activate_skill(&self, session: &str, id: &str, resume: bool) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/experimental/session/{session}/skill"))
            .json(&serde_json::json!({ "id": id, "resume": resume }))
            .send()
            .context("skill activation request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Durable instruction entries attached to a session: API-managed memory
    /// the model sees at the next step boundary.
    pub fn instruction_entries(&self, session: &str) -> Result<Vec<Value>> {
        let v: Value = self.get_json(&format!(
            "/api/experimental/session/{session}/instructions/entries"
        ))?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Attach or replace one instruction entry (`key`: lowercase letters,
    /// digits, `.`, `_`, `-`; the server namespaces it as `api/<key>`).
    pub fn put_instruction(&self, session: &str, key: &str, value: Value) -> Result<()> {
        let resp = self
            .request(
                Method::PUT,
                &format!("/api/experimental/session/{session}/instructions/entries/{key}"),
            )
            .json(&serde_json::json!({ "value": value }))
            .send()
            .context("instruction put request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Remove one instruction entry.
    pub fn remove_instruction(&self, session: &str, key: &str) -> Result<()> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/experimental/session/{session}/instructions/entries/{key}"),
            )
            .send()
            .context("instruction remove request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Import a projected session transcript (`{info, messages}`, the shape
    /// [`Client::session_export`] returns) as a new session; returns it.
    pub fn import_session(&self, export: &Value, location: Option<&str>) -> Result<SessionInfo> {
        let mut body = serde_json::Map::new();
        body.insert("info".into(), export.get("info").cloned().unwrap_or(Value::Null));
        body.insert(
            "messages".into(),
            export.get("messages").cloned().unwrap_or(Value::Array(Vec::new())),
        );
        if let Some(loc) = location {
            body.insert("location".into(), serde_json::json!({ "directory": loc }));
        }
        let e: Envelope<SessionInfo> = self
            .post_json("/api/experimental/session/import", Value::Object(body))
            .context("importing the session transcript")?;
        Ok(e.data)
    }

    /// References of the location: local workspace directories and git repos
    /// the server exposes (the personal memory workspace is one of them).
    pub fn references(&self) -> Result<Vec<crate::types::ReferenceInfo>> {
        let v: Value = self.get_json("/api/reference")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding references")
    }

    /// Integrations (model providers and other services) with their auth
    /// methods and existing connections.
    pub fn integrations(&self) -> Result<Vec<Value>> {
        let v: Value = self.get_json("/api/integration")?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Stored credentials. The server includes secret values: callers must
    /// never show or persist them.
    pub fn credentials(&self) -> Result<Vec<Value>> {
        let v: Value = self.get_json("/api/credential")?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Connect an integration with an API key. The key is sent once and is
    /// not stored by this client.
    pub fn connect_integration_key(
        &self,
        integration: &str,
        key: &str,
        label: Option<&str>,
    ) -> Result<()> {
        let mut body = serde_json::Map::new();
        body.insert("key".into(), Value::String(key.to_string()));
        if let Some(l) = label.filter(|l| !l.is_empty()) {
            body.insert("label".into(), Value::String(l.to_string()));
        }
        let resp = self
            .request(
                Method::POST,
                &format!("/api/integration/{integration}/connect/key"),
            )
            .json(&Value::Object(body))
            .send()
            .context("integration connect request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Make one stored credential the active one of its integration.
    pub fn activate_credential(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/credential/{id}/activate"))
            .send()
            .context("credential activate request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Remove one stored credential.
    pub fn remove_credential(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/credential/{id}"))
            .send()
            .context("credential remove request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Configured providers of the server (id, name, activation, integration).
    pub fn providers(&self) -> Result<Vec<Value>> {
        let v: Value = self.get_json("/api/provider")?;
        Ok(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// One integration with its auth methods and connections.
    pub fn integration(&self, id: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!("/api/integration/{id}"))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Connect an integration through an external credential source.
    pub fn connect_integration_external(&self, integration: &str, method: &str) -> Result<()> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/integration/{integration}/connect/external"),
            )
            .json(&serde_json::json!({ "methodID": method }))
            .send()
            .context("integration external connect failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Begin an OAuth attempt; the result has `attemptID`, `url`, `instructions`,
    /// `mode` (auto/code), optionally `paste` and `notice`.
    pub fn oauth_start(&self, integration: &str, method: &str) -> Result<Value> {
        let v: Value = self.post_json(
            &format!("/api/integration/{integration}/connect/oauth"),
            serde_json::json!({ "methodID": method }),
        )?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Current status of an OAuth attempt: `{status: pending|complete|failed|expired, message?, time}`.
    pub fn oauth_status(&self, integration: &str, attempt: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!(
            "/api/integration/{integration}/connect/oauth/{attempt}"
        ))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Finish a code-based attempt (or paste the redirect URL for an `auto`
    /// attempt that also accepts `paste`).
    pub fn oauth_complete(&self, integration: &str, attempt: &str, code: Option<&str>) -> Result<()> {
        let body = match code {
            Some(c) => serde_json::json!({ "code": c }),
            None => serde_json::json!({}),
        };
        let resp = self
            .request(
                Method::POST,
                &format!("/api/integration/{integration}/connect/oauth/{attempt}/complete"),
            )
            .json(&body)
            .send()
            .context("oauth complete request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Cancel an OAuth attempt.
    pub fn oauth_cancel(&self, integration: &str, attempt: &str) -> Result<()> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/integration/{integration}/connect/oauth/{attempt}"),
            )
            .send()
            .context("oauth cancel request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Begin a command-based auth attempt; returns `{attemptID, time}`.
    pub fn command_start(&self, integration: &str, method: &str) -> Result<Value> {
        let v: Value = self.post_json(
            &format!("/api/integration/{integration}/connect/command"),
            serde_json::json!({ "methodID": method }),
        )?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Poll a command attempt: `{status: pending|complete|failed|expired, message?, time}`.
    pub fn command_status(&self, integration: &str, attempt: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!(
            "/api/integration/{integration}/connect/command/{attempt}"
        ))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Cancel a command attempt (kills its process).
    pub fn command_cancel(&self, integration: &str, attempt: &str) -> Result<()> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/integration/{integration}/connect/command/{attempt}"),
            )
            .send()
            .context("command cancel request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Connect or disconnect one MCP server.
    pub fn mcp_set_connected(&self, name: &str, connected: bool) -> Result<()> {
        let verb = if connected { "connect" } else { "disconnect" };
        let resp = self
            .request(
                Method::POST,
                &format!("/api/experimental/mcp/{}/{}", percent_encode(name), verb),
            )
            .json(&serde_json::json!({}))
            .send()
            .context("mcp connect request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Watch one file of the location: the server publishes
    /// `filesystem.changed` when it changes (24 h).
    pub fn fs_watch(&self, path: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, "/api/experimental/fs/watch")
            .json(&serde_json::json!({ "path": path }))
            .send()
            .context("fs.watch request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Stop watching a file.
    pub fn fs_unwatch(&self, path: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, "/api/experimental/fs/watch")
            .json(&serde_json::json!({ "path": path }))
            .send()
            .context("fs.unwatch request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Archive (`true`) or restore a session; it disappears from the default
    /// session list while archived.
    pub fn archive_session(&self, id: &str, archived: bool) -> Result<()> {
        let resp = self
            .request(Method::PATCH, &format!("/api/session/{id}"))
            .json(&serde_json::json!({ "archived": archived }))
            .send()
            .context("archive request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Queue a summary (compaction) of the session history.
    pub fn compact(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/compact"))
            .json(&serde_json::json!({}))
            .send()
            .context("compact request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Stage a revert boundary at a message: the session is rewound to it
    /// (optionally restoring the affected files). A staged revert is applied
    /// with [`Client::revert_commit`] or dropped with [`Client::revert_clear`].
    pub fn revert_stage(&self, id: &str, message: &str, files: bool) -> Result<Value> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/revert/stage"))
            .json(&serde_json::json!({ "messageID": message, "files": files }))
            .send()
            .context("revert stage request failed")?;
        let resp = Self::check(resp)?;
        let v: Value = resp.json().context("decoding revert stage")?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Drop a staged revert.
    pub fn revert_clear(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/session/{id}/revert"))
            .send()
            .context("revert clear request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Apply a staged revert.
    pub fn revert_commit(&self, id: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/revert/commit"))
            .json(&serde_json::json!({}))
            .send()
            .context("revert commit request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Models the server can run at this location.
    pub fn models(&self) -> Result<Vec<crate::types::ModelInfo>> {
        let v: Value = self.get_json("/api/model")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding model list")
    }

    /// The server's default model, if one is configured.
    pub fn default_model(&self) -> Result<Option<crate::types::ModelInfo>> {
        let v: Value = self.get_json("/api/model/default")?;
        let data = v.get("data").cloned().unwrap_or(Value::Null);
        if data.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(data).ok())
    }

    /// Agents available at this location.
    pub fn agents(&self) -> Result<Vec<crate::types::AgentInfo>> {
        let v: Value = self.get_json("/api/agent")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding agent list")
    }

    /// Slash commands registered on the server.
    pub fn commands(&self) -> Result<Vec<crate::types::CommandInfo>> {
        let v: Value = self.get_json("/api/command")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding command list")
    }

    /// Run a named slash command in a session; `text` is its argument string.
    /// Most commands send a prompt, so this returns before the agent finishes.
    pub fn command(&self, id: &str, name: &str, text: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/command"))
            .json(&serde_json::json!({ "name": name, "text": text }))
            .send()
            .context("command request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Switch the model the session uses from its next call on.
    pub fn switch_model(&self, id: &str, provider_id: &str, model_id: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/model"))
            .json(&serde_json::json!({ "model": { "id": model_id, "providerID": provider_id } }))
            .send()
            .context("switch model request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Switch the session's agent.
    pub fn switch_agent(&self, id: &str, agent: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, &format!("/api/session/{id}/agent"))
            .json(&serde_json::json!({ "agent": agent }))
            .send()
            .context("switch agent request failed")?;
        Self::check(resp)?;
        Ok(())
    }

    /// Git/VCS summary of the location (provider, current and default branch).
    pub fn vcs_info(&self) -> Result<crate::types::VcsInfo> {
        let v: Value = self.get_json("/api/vcs")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Null))
            .context("decoding vcs info")
    }

    /// Changed files of the working tree with line counts.
    pub fn vcs_status(&self) -> Result<Vec<crate::types::VcsFileStatus>> {
        let v: Value = self.get_json("/api/vcs/status")?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding vcs status")
    }

    /// Unified diffs of the working tree (`mode`: working, branch, committed).
    pub fn vcs_diff(&self, mode: &str) -> Result<Vec<crate::types::FileDiff>> {
        let v: Value = self.get_json(&format!("/api/vcs/diff?mode={}", percent_encode(mode)))?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding vcs diff")
    }

    /// Structured per-file diffs of the files one turn changed. A turn runs
    /// from the first prompt after the session was idle to its next idle
    /// marker; `from`/`to` are user message ids (defaults: the newest turn).
    pub fn session_diff(
        &self,
        id: &str,
        from: Option<&str>,
        to: Option<&str>,
        context: Option<u32>,
    ) -> Result<Vec<crate::types::FileDiff>> {
        let mut q = Vec::new();
        if let Some(f) = from {
            q.push(format!("from={}", percent_encode(f)));
        }
        if let Some(t) = to {
            q.push(format!("to={}", percent_encode(t)));
        }
        if let Some(c) = context {
            q.push(format!("context={c}"));
        }
        let path = if q.is_empty() {
            format!("/api/session/{id}/diff")
        } else {
            format!("/api/session/{id}/diff?{}", q.join("&"))
        };
        let v: Value = self.get_json(&path)?;
        serde_json::from_value(v.get("data").cloned().unwrap_or(Value::Array(Vec::new())))
            .context("decoding session diff")
    }

    /// Context occupancy of a session (experimental endpoint).
    pub fn context_usage(&self, id: &str) -> Result<crate::types::ContextUsage> {
        let e: Envelope<crate::types::ContextUsage> =
            self.get_json(&format!("/api/experimental/session/{id}/context/usage"))?;
        Ok(e.data)
    }

    /// Wire-ordered index of everything in the session's context: system
    /// prompt slices, tool definitions and active messages with their token
    /// counts (experimental).
    pub fn context_raw(&self, id: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!(
            "/api/experimental/session/{id}/context/raw?includePrompt=true"
        ))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    /// The context usage breakdown with verbatim text and the largest items
    /// per bucket (experimental).
    pub fn context_usage_full(&self, id: &str) -> Result<Value> {
        let v: Value = self.get_json(&format!(
            "/api/experimental/session/{id}/context/usage?includeText=true&topItems=50"
        ))?;
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }


    /// Server info: version and capabilities (`/api/info`).
    pub fn info(&self) -> Result<Value> {
        self.get_json("/api/info")
    }
}

/// Fetch a text resource from an arbitrary URL (not the OpenCode server),
/// capped at 4 MiB. Used to import design systems from web pages.
pub fn fetch_text(url: &str) -> Result<String> {
    use std::io::Read;
    let http = HttpClient::builder()
        .user_agent(concat!("opaline/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("building HTTP client")?;
    let resp = http
        .get(url)
        .send()
        .with_context(|| format!("fetching {url}"))?
        .error_for_status()
        .with_context(|| format!("fetching {url}"))?;
    let mut bytes = Vec::new();
    resp.take(4 << 20)
        .read_to_end(&mut bytes)
        .context("reading response body")?;
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

/// Percent-encode for a URL path/query: unreserved characters and `/` stay,
/// everything else (spaces, backslashes, non-ASCII) becomes %XX.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{millis, SessionInfo};

    #[test]
    fn session_info_parses_real_shape() {
        // Subset of a Session.Info response, including unknown fields.
        let raw = r#"{
            "id": "ses_123",
            "parentID": null,
            "projectID": "prj_1",
            "title": "Fix the build",
            "location": {"directory": "D:/work/project", "workspaceID": null},
            "time": {"created": 1700000000000, "updated": 1700000001000},
            "cost": 0.25,
            "tokens": {"input": 10, "output": 4},
            "newField": "ignored"
        }"#;
        let s: SessionInfo = serde_json::from_str(raw).unwrap();
        assert_eq!(s.id, "ses_123");
        assert_eq!(s.title_or_id(), "Fix the build");
        assert_eq!(s.directory(), Some("D:/work/project"));
        assert_eq!(s.time.updated_millis(), Some(1700000001000));
        assert!(!s.time.busy());
    }

    #[test]
    fn usage_label_from_cost_and_tokens() {
        let s: SessionInfo = serde_json::from_str(
            r#"{"id":"ses_1","cost":0.0123,"tokens":{"input":1000,"output":234,"reasoning":50,"cache":{"read":0,"write":0}}}"#,
        )
        .unwrap();
        assert_eq!(s.token_total(), 1284);
        assert_eq!(s.usage_label(), "$0.0123 · 1.3k tok");
        let empty: SessionInfo = serde_json::from_str(r#"{"id":"ses_2"}"#).unwrap();
        assert_eq!(empty.usage_label(), "");
        assert_eq!(crate::types::short_count(1_250_000), "1.2M");
    }

    #[test]
    fn session_title_falls_back_to_id() {
        let s: SessionInfo = serde_json::from_str(r#"{"id":"ses_9"}"#).unwrap();
        assert_eq!(s.title_or_id(), "ses_9");
        assert_eq!(s.sort_key(), 0);
    }

    #[test]
    fn timestamps_accept_numbers_and_strings() {
        assert_eq!(millis(Some(&serde_json::json!(1700000000000i64))), Some(1700000000000));
        assert_eq!(millis(Some(&serde_json::json!("1700000000000"))), Some(1700000000000));
        assert_eq!(millis(Some(&serde_json::json!(null))), None);
        assert_eq!(millis(None), None);
    }

    #[test]
    fn message_and_parts_parse() {
        let raw = r#"{
            "id": "msg_2",
            "type": "assistant",
            "agent": "build",
            "content": [
                {"type": "text", "text": "Hello"},
                {"type": "reasoning", "text": "thinking"},
                {"type": "tool", "tool": "bash", "state": {"status": "completed", "input": {"command": "ls"}, "output": "a b"}}
            ],
            "time": {"created": 1700000000000}
        }"#;
        let m: Message = serde_json::from_str(raw).unwrap();
        assert!(m.is_assistant());
        assert_eq!(m.content.len(), 3);
        assert_eq!(m.content[1].text.as_deref(), Some("thinking"));
        assert_eq!(m.content[2].tool.as_deref(), Some("bash"));
        assert_eq!(m.content[2].tool_status(), "completed");
        assert_eq!(m.content[2].tool_detail().as_deref(), Some("a b"));
        assert_eq!(m.created_millis(), Some(1700000000000));
    }

    #[test]
    fn shell_output_decodes_as_string_or_page() {
        let m: Message = serde_json::from_str(
            r#"{"id":"m","type":"shell","command":"ls","status":"exited","exit":0,
                "output":{"output":"a b\r\n","cursor":5,"size":5,"truncated":false}}"#,
        )
        .unwrap();
        assert_eq!(m.output_text(), "a b\r\n");
        let m: Message = serde_json::from_str(r#"{"id":"m","type":"shell","output":"plain"}"#).unwrap();
        assert_eq!(m.output_text(), "plain");
        let m: Message = serde_json::from_str(r#"{"id":"m","type":"shell"}"#).unwrap();
        assert_eq!(m.output_text(), "");
    }

    #[test]
    fn unknown_message_type_is_kept() {
        let m: Message = serde_json::from_str(r#"{"id":"msg_3","type":"future-thing","extra":1}"#).unwrap();
        assert_eq!(m.kind, "future-thing");
        assert_eq!(m.id, "msg_3");
    }

    #[test]
    fn fetch_rejects_invalid_url() {
        // No network: an invalid URL fails while building the request.
        assert!(super::fetch_text("not a url").is_err());
    }

    #[test]
    fn client_rejects_empty_url() {
        assert!(Client::new("  ", None, None).is_err());
    }

    /// Live server from the environment; skipped when none is configured.
    /// `OPENCODE_SERVER` (and optional `OPENCODE_PASSWORD`, `OPENCODE_DIRECTORY`)
    /// point the tests at a running V2 server.
    fn live() -> Option<Client> {
        let server = std::env::var("OPENCODE_SERVER").ok()?;
        let password = std::env::var("OPENCODE_PASSWORD").ok();
        let directory = std::env::var("OPENCODE_DIRECTORY").ok();
        Client::new(&server, password, directory).ok()
    }

    #[test]
    fn live_session_roundtrip() {
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline integration test")).unwrap();
        let list = c.sessions(Some(50)).unwrap();
        assert!(list.iter().any(|x| x.id == s.id), "created session missing from list");
        assert!(c.messages(&s.id, Some(10)).unwrap().is_empty());
        c.rename_session(&s.id, "opaline renamed").unwrap();
        assert_eq!(c.session(&s.id).unwrap().title.as_deref(), Some("opaline renamed"));
        c.delete_session(&s.id).unwrap();
        assert!(c.messages(&s.id, None).is_err(), "deleted session still readable");
    }

    #[test]
    fn live_event_stream_connects() {
        let Some(c) = live() else { return; };
        let mut stream = c.events().unwrap();
        let first = stream.next_event().expect("stream ended immediately").unwrap();
        assert_eq!(first.kind, "server.connected");
    }

    #[test]
    fn context_usage_prefers_measured_window() {
        use crate::types::ContextUsage;
        let u: ContextUsage = serde_json::from_str(
            r#"{"estimatedTotal": 267, "window": {"measured": 1024, "limit": 131072,
                "lastOutput": 20, "lastReasoning": 3}, "buckets": []}"#,
        )
        .unwrap();
        assert_eq!(u.used(), 1024);
        assert_eq!(u.window.limit, 131072);
        let e: ContextUsage =
            serde_json::from_str(r#"{"estimatedTotal": 267, "window": {"measured": 0, "limit": 0}}"#).unwrap();
        assert_eq!(e.used(), 267);
    }

    #[test]
    fn permission_request_parses_and_summarizes() {
        let raw = r#"{"id":"per_1","sessionID":"ses_1","action":"bash",
            "resources":["git status","ls -la"],"message":"may I run this?","source":"user"}"#;
        let r: crate::types::PermissionRequest = serde_json::from_str(raw).unwrap();
        assert_eq!(r.id, "per_1");
        assert_eq!(r.action, "bash");
        assert_eq!(r.summary(), "bash: git status, ls -la");
        assert_eq!(r.message.as_deref(), Some("may I run this?"));
    }

    #[test]
    fn reply_rejects_unknown_decision_before_any_request() {
        // No server is contacted: the decision is validated first.
        let c = Client::new("http://127.0.0.1:1", None, None).unwrap();
        assert!(c.reply_permission("ses", "per", "maybe", None).is_err());
    }

    #[test]
    fn live_session_export() {
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline export test")).unwrap();
        let export = c.session_export(&s.id, false).unwrap();
        assert_eq!(
            export.get("info").and_then(|i| i.get("id")).and_then(|i| i.as_str()),
            Some(s.id.as_str())
        );
        assert!(export.get("messages").and_then(|m| m.as_array()).is_some());
        let redacted = c.session_export(&s.id, true).unwrap();
        assert_eq!(
            redacted.get("info").and_then(|i| i.get("id")).and_then(|i| i.as_str()),
            Some(s.id.as_str())
        );
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_pty_create_ticket_remove() {
        let Some(c) = live() else { return; };
        let p = c.pty_create(Some("opaline test")).unwrap();
        assert!(!p.id.is_empty());
        assert_eq!(p.status, "running");
        let ticket = c.pty_ticket(&p.id).unwrap();
        assert!(!ticket.is_empty());
        let url = c.pty_ws_url(&p.id, &ticket);
        assert!(url.starts_with("ws://"), "unexpected ws url {url}");
        assert!(url.contains("/api/pty/") && url.contains("ticket="));
        c.pty_remove(&p.id).unwrap();
    }

    #[test]
    fn live_form_list_is_available() {
        let Some(c) = live() else { return; };
        let s = c.create_session(None).unwrap();
        assert!(c.forms(&s.id).unwrap().is_empty());
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_permission_list_is_available() {
        let Some(c) = live() else { return; };
        let s = c.create_session(None).unwrap();
        // A fresh session has nothing pending; the call must still succeed.
        assert!(c.permission_requests(&s.id).unwrap().is_empty());
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn utf8_truncation_never_splits_a_character() {
        // 2-byte Cyrillic: cutting at byte 1 would panic on a naive slice.
        assert_eq!(crate::types::truncate_utf8("привет", 1), "");
        assert_eq!(crate::types::truncate_utf8("привет", 4), "пр");
        assert_eq!(crate::types::truncate_utf8("привет", 6), "при");
        assert_eq!(crate::types::truncate_utf8("привет", 12), "привет");
        assert_eq!(crate::types::truncate_utf8("abc", 10), "abc");
        // 3-byte CJK and 4-byte emoji.
        assert_eq!(crate::types::truncate_utf8("日本語", 4), "日");
        assert_eq!(crate::types::truncate_utf8("🔥🔥", 5), "🔥");
        let f = crate::types::MessageFile {
            name: Some("файл-".repeat(30)),
            mime: Some("text/plain".into()),
            ..Default::default()
        };
        let label = f.label();
        assert!(label.ends_with("... (text/plain)"), "{label}");
        assert!(!label.contains('\u{fffd}'));
    }

    #[test]
    fn ws_url_upgrades_to_wss_for_https() {
        let c = Client::new("https://example.com", None, None).unwrap();
        let u = c.pty_ws_url("pty_1", "tk");
        assert_eq!(u, "wss://example.com/api/pty/pty_1/connect?ticket=tk&cursor=-1");
        let c = Client::new("http://127.0.0.1:4096", None, None).unwrap();
        assert!(c.pty_ws_url("p", "t").starts_with("ws://127.0.0.1:4096/api/pty/p/connect"));
    }

    #[test]
    fn percent_encoding_keeps_paths_and_escapes_the_rest() {
        assert_eq!(percent_encode("src/main.rs"), "src/main.rs");
        assert_eq!(percent_encode("a b\\c.txt"), "a%20b%5Cc.txt");
        assert_eq!(percent_encode("файл.md"), "%D1%84%D0%B0%D0%B9%D0%BB.md");
    }

    #[test]
    fn live_fs_find_finds_readme() {
        let Some(c) = live() else { return; };
        let entries = c.fs_find("README", 20).unwrap();
        assert!(
            entries.iter().any(|e| e.name() == "README.md"),
            "README.md not found in {entries:?}"
        );
        // An empty result is fine, but the call must not fail.
        let _ = c.fs_find("zzz-no-such-name-4711", 5).unwrap();
    }

    #[test]
    fn live_mcp_list_and_file_watch() {
        let Some(c) = live() else { return; };
        // Both calls must succeed whether or not servers are configured.
        let servers = c.mcp_servers().unwrap();
        for s in &servers {
            assert!(!s.name.is_empty());
        }
        let entries = c.fs_list(None).unwrap();
        if let Some(f) = entries.iter().find(|e| !e.is_dir()) {
            c.fs_watch(&f.path).unwrap();
            c.fs_unwatch(&f.path).unwrap();
        }
    }

    #[test]
    fn live_fs_list_and_read() {
        let Some(c) = live() else { return; };
        let entries = c.fs_list(None).unwrap();
        assert!(!entries.is_empty(), "location root is empty");
        if let Some(e) = entries.iter().find(|e| e.name() == "README.md" && !e.is_dir()) {
            let bytes = c.fs_read(&e.path).unwrap();
            assert!(!bytes.is_empty());
            assert!(String::from_utf8_lossy(&bytes).contains("opaline sandbox"));
        }
    }

    #[test]
    fn live_fs_write_and_read_back() {
        let Some(c) = live() else { return; };
        let Some(dir) = c.directory().map(|d| d.to_string()) else { return; };
        let rel = format!("opaline-write-{}.txt", std::process::id());
        let abs = std::path::Path::new(&dir).join(&rel);
        let payload = b"written through the V2 API";
        c.fs_write(&rel, payload).unwrap();
        assert_eq!(std::fs::read(&abs).unwrap(), payload);
        assert_eq!(c.fs_read(&rel).unwrap(), payload);
        std::fs::remove_file(&abs).unwrap();
    }

    #[test]
    fn live_session_location_follows_client_directory() {
        let Some(c) = live() else { return; };
        let Some(dir) = c.directory().map(crate::types::normalize_path) else { return; };
        let s = c.create_session(Some("opaline location test")).unwrap();
        let got = s.location.directory.as_deref().map(crate::types::normalize_path);
        assert_eq!(got.as_deref(), Some(dir.as_str()), "session created at the wrong location");
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_message_page_is_newest_first() {
        // Two shell messages need no model; the newest must come first even
        // with limit=1, and the full timeline must stay chronological.
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline paging test")).unwrap();
        c.shell(&s.id, "echo opaline-page-1").unwrap();
        c.shell(&s.id, "echo opaline-page-2").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut newest = None;
        while std::time::Instant::now() < deadline {
            let p = c.messages_page(&s.id, Some(1), None).unwrap();
            if let Some(m) = p.data.first()
                && m.command.as_deref().unwrap_or("").contains("opaline-page-2") {
                    newest = Some(p);
                    break;
                }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let page = newest.expect("second shell message did not arrive");
        assert_eq!(page.data[0].kind, "shell");
        assert!(page.cursor.next.is_some(), "no cursor for the older page");
        // The older page reached through the cursor holds the first command.
        let older = c.messages_page(&s.id, Some(1), page.cursor.next.as_deref()).unwrap();
        assert!(older.data[0].command.as_deref().unwrap_or("").contains("opaline-page-1"));
        // The full timeline is oldest first.
        let all = c.messages(&s.id, Some(10)).unwrap();
        let last = all.last().unwrap().command.clone().unwrap_or_default();
        assert!(last.contains("opaline-page-2"), "timeline tail: {last}");
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_command_list_and_unknown_command() {
        let Some(c) = live() else { return; };
        let commands = c.commands().unwrap();
        assert!(commands.iter().any(|x| x.name == "init"), "commands: {commands:?}");
        assert!(commands.iter().any(|x| x.description.is_some()));
        // An unknown command is rejected without running a model.
        let s = c.create_session(None).unwrap();
        let err = c.command(&s.id, "no-such-command-opaline", "").unwrap_err().to_string();
        assert!(err.contains("404"), "unexpected error: {err}");
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_skills_references_and_instructions() {
        let Some(c) = live() else { return; };
        let skills = c.skills().unwrap();
        assert!(skills.iter().all(|s| !s.id.is_empty()));
        // At least one skill must serve its SKILL.md file.
        let served = skills
            .iter()
            .filter(|s| c.skill_file(&s.id, "").map(|b| !b.is_empty()).unwrap_or(false))
            .count();
        assert!(served > 0, "no skill served a non-empty SKILL.md");
        let refs = c.references().unwrap();
        assert!(refs.iter().all(|r| !r.name.is_empty() && !r.path.is_empty()));
        assert!(refs.iter().all(|r| ["local", "git"].contains(&r.kind().as_str())));
        // Instruction entries roundtrip without running a model.
        let s = c.create_session(None).unwrap();
        assert!(c.instruction_entries(&s.id).unwrap().is_empty());
        c.put_instruction(&s.id, "opaline.test", serde_json::json!({"n": 1})).unwrap();
        let entries = c.instruction_entries(&s.id).unwrap();
        assert!(
            entries.iter().any(|e| e.get("key").and_then(|k| k.as_str()) == Some("opaline.test")),
            "{entries:?}"
        );
        c.remove_instruction(&s.id, "opaline.test").unwrap();
        assert!(c.instruction_entries(&s.id).unwrap().is_empty());
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_context_inspector() {
        let Some(c) = live() else { return; };
        let s = c.create_session(None).unwrap();
        let raw = c.context_raw(&s.id).unwrap();
        let parts = raw.get("parts").and_then(|p| p.as_array()).expect("parts array");
        assert!(!parts.is_empty(), "a session always has a system prompt");
        assert!(parts.iter().any(|p| p.get("tokens").and_then(|t| t.as_u64()).unwrap_or(0) > 0));
        let usage = c.context_usage_full(&s.id).unwrap();
        assert!(usage.get("estimatedTotal").and_then(|e| e.as_u64()).unwrap_or(0) > 0);
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_session_diff_is_available() {
        let Some(c) = live() else { return; };
        let s = c.create_session(None).unwrap();
        // No turn ran, so the newest turn is empty; the call must succeed.
        assert!(c.session_diff(&s.id, None, None, Some(3)).unwrap().is_empty());
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_persistent_pty_roundtrip() {
        let Some(c) = live() else { return; };
        let s = c.create_session(None).unwrap();
        let info = c.create_session_terminal(&s.id, "opaline test", 80, 24).unwrap();
        let id = info.get("id").and_then(|i| i.as_str()).unwrap().to_string();
        let list = c.session_terminals(&s.id).unwrap();
        assert!(list.iter().any(|t| t.get("id").and_then(|i| i.as_str()) == Some(id.as_str())));
        let ticket = c.persistent_pty_ticket(&id).unwrap();
        let url = c.persistent_pty_ws_url(&id, &ticket, 0);
        assert!(url.contains("/api/experimental/persistent-pty/") && url.contains("cursor=0"));
        c.resize_persistent_pty(&id, 100, 30).unwrap();
        c.remove_persistent_pty(&id).unwrap();
        assert!(c.session_terminals(&s.id).unwrap().is_empty());
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_integrations_and_credentials_list() {
        let Some(c) = live() else { return; };
        let ints = c.integrations().unwrap();
        assert!(ints.iter().all(|i| i.get("id").is_some()));
        assert!(ints.iter().any(|i| i.get("methods").and_then(|m| m.as_array()).map(|a| !a.is_empty()).unwrap_or(false)));
        // Listing credentials is safe; their secret values are never shown.
        let _ = c.credentials().unwrap();
    }

    #[test]
    fn live_providers_list() {
        let Some(c) = live() else { return; };
        let providers = c.providers().unwrap();
        assert!(!providers.is_empty(), "the server always exposes at least opencode");
        for p in &providers {
            assert!(p.get("id").and_then(|i| i.as_str()).is_some_and(|i| !i.is_empty()));
            assert!(p.get("activation").and_then(|a| a.as_str()).is_some());
        }
        // One provider by id resolves through the integration endpoint too.
        if let Some(id) = providers[0].get("integrationID").and_then(|i| i.as_str()) {
            let info = c.integration(id).unwrap();
            assert_eq!(info.get("id").and_then(|i| i.as_str()), Some(id));
        }
    }

    #[test]
    fn oauth_and_command_on_unknown_integration_fail_cleanly() {
        let Some(c) = live() else { return; };
        // Unknown integrations are rejected before anything starts, so this
        // exercises the request/error path without opening a login.
        assert!(c.oauth_start("no-such-integration-opaline", "m").is_err());
        assert!(c.command_start("no-such-integration-opaline", "m").is_err());
        assert!(c.connect_integration_external("no-such-integration-opaline", "m").is_err());
    }

    #[test]
    fn live_shell_create_output_remove() {
        let Some(c) = live() else { return; };
        let info = c.shell_create("git --version").unwrap();
        let id = info.get("id").and_then(|i| i.as_str()).unwrap().to_string();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let got = c.shell_get(&id).unwrap();
            let status = got.get("status").and_then(|s| s.as_str()).unwrap_or("");
            if status != "running" {
                assert_eq!(status, "exited", "{got}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "shell did not finish");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let out = c.shell_output(&id).unwrap();
        assert!(out.get("output").and_then(|o| o.as_str()).unwrap_or("").contains("git version"));
        c.shell_remove(&id).unwrap();
    }

    #[test]
    fn live_revert_stage_and_clear() {
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline revert test")).unwrap();
        c.shell(&s.id, "echo revert-me").unwrap();
        // Wait for the shell message to land in the timeline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut first = None;
        while std::time::Instant::now() < deadline {
            if let Some(m) = c.messages(&s.id, Some(5)).unwrap().first() {
                first = Some(m.id.clone());
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let message = first.expect("shell message did not arrive");
        let staged = c.revert_stage(&s.id, &message, false).unwrap();
        assert_eq!(staged.get("messageID").and_then(|m| m.as_str()), Some(message.as_str()));
        c.revert_clear(&s.id).unwrap();
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_import_restores_a_deleted_session() {
        // The documented purpose: import a transcript where the session does
        // not exist (another machine, or after deletion). Importing over an
        // existing session is a 409 by design.
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline import test")).unwrap();
        c.shell(&s.id, "echo imported").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline && c.messages(&s.id, Some(5)).unwrap().is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let export = c.session_export(&s.id, false).unwrap();
        let before = c.messages(&s.id, Some(10)).unwrap().len();
        c.delete_session(&s.id).unwrap();
        let back = c.import_session(&export, c.directory()).unwrap();
        assert_eq!(back.id, s.id, "import keeps the transcript's session id");
        assert_eq!(c.messages(&back.id, Some(10)).unwrap().len(), before);
        c.delete_session(&back.id).unwrap();
    }

    #[test]
    fn live_archive_roundtrip() {
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline archive test")).unwrap();
        c.archive_session(&s.id, true).unwrap();
        // Archived sessions stay readable by id; the flag is a list filter.
        assert_eq!(c.session(&s.id).unwrap().id, s.id);
        c.archive_session(&s.id, false).unwrap();
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_fork_requires_a_non_empty_session() {
        // The server refuses to fork an empty session; creating a non-empty
        // one would run a model, so the documented rejection is what is
        // verified here (the fork request itself is the same code path).
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline fork test")).unwrap();
        let err = c.fork_session(&s.id, None).unwrap_err().to_string();
        assert!(err.contains("empty session"), "unexpected error: {err}");
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_model_and_agent_switch() {
        let Some(c) = live() else { return; };
        let models = c.models().unwrap();
        let agents = c.agents().unwrap();
        if models.is_empty() || agents.is_empty() {
            return;
        }
        let s = c.create_session(None).unwrap();
        let m = models.iter().find(|m| !m.id.is_empty()).unwrap();
        c.switch_model(&s.id, &m.provider_id, &m.id).unwrap();
        let a = &agents[0];
        c.switch_agent(&s.id, &a.id).unwrap();
        let fresh = c.session(&s.id).unwrap();
        let selected = fresh
            .model
            .as_ref()
            .and_then(|v| v.get("id"))
            .and_then(|i| i.as_str());
        assert_eq!(selected, Some(m.id.as_str()));
        assert_eq!(fresh.agent.as_deref(), Some(a.id.as_str()));
        c.delete_session(&s.id).unwrap();
    }

    #[test]
    fn live_vcs_status_and_diff() {
        let Some(c) = live() else { return; };
        let info = c.vcs_info().unwrap();
        assert!(info.branch.current.is_some() || info.branch.default.is_some());
        let status = c.vcs_status().unwrap();
        let diff = c.vcs_diff("working").unwrap();
        // Every status entry must have a diff entry (same working tree).
        for s in &status {
            assert!(
                diff.iter().any(|d| d.file == s.file),
                "status file without diff: {}",
                s.file
            );
        }
        for d in &diff {
            if d.status != "deleted" {
                assert!(d.patch.contains("diff --git"), "bad patch for {}", d.file);
            }
        }
    }

    #[test]
    fn normalize_path_unifies_separators() {
        assert_eq!(
            crate::types::normalize_path(r"D:\Work\proj\"),
            crate::types::normalize_path("D:/Work/proj")
        );
    }

    /// Attachments reach the server without running the agent: queue with
    /// `resume=false`, check the inbox, cancel, clean up.
    #[test]
    fn live_attachment_inbox_roundtrip() {
        let Some(c) = live() else { return; };
        let s = c.create_session(Some("opaline attachment test")).unwrap();
        // Canonical valid 1x1 transparent PNG.
        use base64::Engine as _;
        let png_1x1 = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .unwrap();
        let dir = std::env::temp_dir().join(format!("opaline-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dot.png");
        std::fs::write(&path, png_1x1).unwrap();
        let file = crate::media::PromptFile::from_path(&path).unwrap();
        assert!(file.uri.starts_with("data:image/png;base64,"));
        let item = c.prompt_files_raw(&s.id, "what is on this image?", &[file], false).unwrap();
        let inbox = c.inbox(&s.id).unwrap();
        assert_eq!(inbox.len(), 1, "attachment prompt not queued: {inbox:?}");
        assert_eq!(inbox[0].get("type").and_then(|t| t.as_str()), Some("user"));
        let inbox_id = item
            .get("data")
            .and_then(|d| d.get("id"))
            .and_then(|i| i.as_str())
            .unwrap()
            .to_string();
        c.cancel_inbox(&s.id, &inbox_id).unwrap();
        assert!(c.inbox(&s.id).unwrap().is_empty());
        c.delete_session(&s.id).unwrap();
        let _ = std::fs::remove_file(&path);
    }

    /// Create and remove a real worktree; mutates the project, so opt-in.
    #[test]
    fn live_worktree_roundtrip() {
        if std::env::var("OPENCODE_TEST_WORKTREE").is_err() {
            return;
        }
        let Some(c) = live() else { return; };
        let projects = c.projects().unwrap();
        let here = c.directory().map(crate::types::normalize_path);
        let project = projects
            .iter()
            .find(|p| match (p.directory(), &here) {
                (Some(a), Some(b)) => &a == b,
                _ => false,
            })
            .or_else(|| projects.first())
            .expect("server knows no project");
        let name = format!("opaline-test-{}", std::process::id());
        let wt = c.create_worktree(&project.id, Some(&name), None).unwrap();
        let listed = c.worktrees(&project.id).unwrap();
        assert!(
            listed
                .iter()
                .any(|w| crate::types::normalize_path(&w.directory) == crate::types::normalize_path(&wt)),
            "created worktree not listed: {wt}"
        );
        c.remove_worktree(&project.id, &wt, true).unwrap();
        let listed = c.worktrees(&project.id).unwrap();
        assert!(
            !listed
                .iter()
                .any(|w| crate::types::normalize_path(&w.directory) == crate::types::normalize_path(&wt)),
            "removed worktree still listed: {wt}"
        );
    }
}
