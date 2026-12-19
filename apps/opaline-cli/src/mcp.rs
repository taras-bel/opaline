//! `opaline mcp` — an MCP server over stdio exposing the fleet (§2.9).
//!
//! The supervisor pattern: an external agent — even another Opaline
//! session — reads workspaces, statuses and histories through the same
//! truth the CLI prints. The protocol is the MCP stdio shape: newline-
//! delimited JSON-RPC 2.0 on stdin/stdout, everything else on stderr,
//! because one stray byte on stdout is a protocol violation.
//!
//! This surface is read-only on purpose. Writes through the supervisor
//! channel need the permission contour the doc mentions, and shipping
//! reads first is what makes the pattern useful before it is powerful.

use anyhow::Context as _;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// One JSON-RPC request in, one JSON-RPC response value out (or none for
/// notifications). Transport-independent — the stdio loop below is a thin
/// shell around this, which is what makes the server testable without
/// plumbing.
pub fn handle_request(request: &Value) -> Option<Value> {
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    let id = request.get("id").cloned();

    // Notifications carry no id and expect no answer.
    let is_notification = id.is_none();
    let respond = |result: Value| {
        id.clone().map(|i| {
            json!({
                "jsonrpc": "2.0",
                "id": i,
                "result": result,
            })
        })
    };
    let fail = |code: i64, message: &str| {
        id.clone().map(|i| {
            json!({
                "jsonrpc": "2.0",
                "id": i,
                "error": { "code": code, "message": message },
            })
        })
    };

    match method {
        "initialize" => respond(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "opaline-fleet",
                "version": env!("CARGO_PKG_VERSION"),
            },
        })),
        "notifications/initialized" | "notifications/cancelled" => None,
        "ping" => respond(json!({})),
        "tools/list" => respond(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let params = request.get("params").cloned().unwrap_or_default();
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_default();
            match call_tool(name, &args) {
                Ok(content) => respond(json!({
                    "content": [{ "type": "text", "text": content }],
                })),
                Err(e) => respond(json!({
                    "content": [{ "type": "text", "text": format!("error: {e:#}") }],
                    "isError": true,
                })),
            }
        }
        _ if is_notification => None,
        _ => fail(-32601, &format!("method not found: {method}")),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "fleet_repos",
            "description": "List registered repositories: name, path, forge, default branch.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "fleet_workspaces",
            "description": "List fleet workspaces: repo, kind, status, lane, unread, branch, path, port. The control tower's data.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_archived": { "type": "boolean", "description": "include archived workspaces (default false)" },
                },
            },
        },
        {
            "name": "workspace_status",
            "description": "Ship inspection of one workspace addressed repo/workspace: dirty, conflicts, ahead/behind, PR state and the next sensible action.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "repo-name/workspace-name" },
                },
                "required": ["workspace"],
            },
        },
        {
            "name": "workspace_history",
            "description": "Sessions of one workspace with per-session message tails — what the agents here actually did.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "repo-name/workspace-name" },
                },
                "required": ["workspace"],
            },
        },
    ])
}

fn call_tool(name: &str, args: &Value) -> anyhow::Result<String> {
    match name {
        "fleet_repos" => {
            let (fleet, _) = crate::fleet_cli::open_fleet()?;
            let repos = fleet.repos()?;
            Ok(serde_json::to_string_pretty(&repos)?)
        }
        "fleet_workspaces" => {
            let (fleet, _) = crate::fleet_cli::open_fleet()?;
            let include_archived = args
                .get("include_archived")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut rows = fleet.workspaces()?;
            if !include_archived {
                rows.retain(|w| w.status != opaline_fleet::WorkspaceStatus::Archived);
            }
            Ok(serde_json::to_string_pretty(&rows)?)
        }
        "workspace_status" => {
            let address = args
                .get("workspace")
                .and_then(Value::as_str)
                .context("missing required argument: workspace")?;
            let (fleet, _) = crate::fleet_cli::open_fleet()?;
            let ws = crate::fleet_cli::resolve(&fleet, address)?;
            let repo = fleet.repo(&ws.repo_id)?.context("repo row missing")?;
            let path = std::path::PathBuf::from(&ws.path);
            let base = format!("origin/{}", repo.default_branch);
            let mut state = opaline_fleet::ship::inspect_local(&path, &base);
            if state.ahead == 0 && state.behind == 0 {
                // remote-less clones degrade to local-base comparison —
                // the CLI's honest fallback, mirrored.
                state = opaline_fleet::ship::inspect_local(&path, &repo.default_branch);
            }
            let next = opaline_fleet::ship::next_action(&state).map(|a| a.label());
            Ok(serde_json::to_string_pretty(&json!({
                "workspace": ws.name,
                "branch": ws.branch,
                "status": state,
                "next_action": next,
            }))?)
        }
        "workspace_history" => {
            let address = args
                .get("workspace")
                .and_then(Value::as_str)
                .context("missing required argument: workspace")?;
            let (fleet, _) = crate::fleet_cli::open_fleet()?;
            let ws = crate::fleet_cli::resolve(&fleet, address)?;
            let path = std::path::PathBuf::from(&ws.path);
            let store = opaline_storage::Store::open(&path)?;
            let sessions = opaline_core::SessionStore::new(store.clone());
            let rows = sessions.list_sessions()?;
            let mut out = Vec::new();
            for session in rows.iter().take(20) {
                let messages = sessions.load_messages(&session.id).unwrap_or_default();
                let tail: Vec<Value> = messages
                    .iter()
                    .rev()
                    .take(4)
                    .rev()
                    .map(|m| {
                        let text: String = m
                            .parts
                            .iter()
                            .filter_map(|p| match p {
                                opaline_providers::Part::Text { text } => Some(text.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        json!({
                            "role": format!("{:?}", m.role).to_lowercase(),
                            "text": text.chars().take(400).collect::<String>(),
                        })
                    })
                    .collect();
                out.push(json!({
                    "session": session.id,
                    "model": session.model,
                    "message_count": messages.len(),
                    "tail": tail,
                }));
            }
            Ok(serde_json::to_string_pretty(&out)?)
        }
        _ => anyhow::bail!("unknown tool '{name}'"),
    }
}

/// The stdio loop: newline-delimited JSON-RPC. stderr carries diagnostics
/// because stdout is protocol — the one inviolable rule of MCP stdio.
pub fn serve_stdio() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[mcp] unparseable line skipped: {e}");
                continue;
            }
        };
        if let Some(response) = handle_request(&request) {
            writeln!(out, "{}", serde_json::to_string(&response)?)?;
            out.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_handshakes() {
        let response = handle_request(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}
        }))
        .expect("initialize answers");
        assert_eq!(response["result"]["serverInfo"]["name"], "opaline-fleet");
    }

    #[test]
    fn tools_list_exposes_the_supervisor_surface() {
        let response = handle_request(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list"
        }))
        .expect("tools/list answers");
        let names: Vec<&str> = response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"fleet_workspaces"));
        assert!(names.contains(&"workspace_status"));
        assert!(names.contains(&"workspace_history"));
    }

    #[test]
    fn notifications_get_no_response() {
        assert!(
            handle_request(&json!({
                "jsonrpc": "2.0", "method": "notifications/initialized"
            }))
            .is_none()
        );
    }

    #[test]
    fn unknown_method_errors_cleanly() {
        let response = handle_request(&json!({
            "jsonrpc": "2.0", "id": 3, "method": "bogus/method"
        }))
        .expect("error answers");
        assert_eq!(response["error"]["code"], -32601);
    }
}
