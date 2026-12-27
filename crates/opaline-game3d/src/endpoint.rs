//! Discovery of a running editor's MCP endpoint.
//!
//! The editor writes its MCP address and bearer token into the app-data
//! folder when the server starts (`PULSAR_MCP=1` for the sessions opaline
//! spawns). Measured on v0.3.3: the file is `endpoint.json` — singular,
//! without the project field the upstream guide promises, and future
//! versions may write `endpoint-<pid>.json` instead. The scanner therefore
//! accepts every `endpoint*.json` and matches by pid, never by name shape.

use serde::Deserialize;
use std::path::PathBuf;

/// The parsed endpoint file. Fields beyond the measured minimum stay
/// optional: upstream documents `project` and `client_config` blocks that
/// the v0.3.3 release does not write, and either shape must parse. The
/// patched engine (branch `opaline/headless-backend`) adds `capabilities`
/// — `"headless"` there means the editor spawned as an off-screen backend
/// and the supervisor needs no window banishing.
#[derive(Debug, Clone, Deserialize)]
pub struct McpEndpoint {
    pub url: String,
    pub token: String,
    pub pid: u32,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl McpEndpoint {
    /// The patched engine's announcement that it runs as a headless
    /// backend: windows exist but are born off-screen, invisible to the
    /// user, and the supervisor must not move them (it would only fight
    /// the engine's own placement).
    pub fn is_headless(&self) -> bool {
        self.capabilities.iter().any(|c| c == "headless")
    }
}

/// The directory the editor writes endpoint files into.
pub fn endpoint_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("APPDATA").ok().map(|root| {
            PathBuf::from(root)
                .join("Pulsar")
                .join("Pulsar_Engine")
                .join("data")
                .join("mcp")
        })
    }
    #[cfg(not(windows))]
    {
        // ProjectDirs "com", "Pulsar", "Pulsar_Engine" — the engine's own
        // directories crate layout on unixes.
        std::env::var("HOME").ok().map(|root| {
            PathBuf::from(root)
                .join(".local")
                .join("share")
                .join("Pulsar_Engine")
                .join("data")
                .join("mcp")
        })
    }
}

/// Every endpoint file currently present, parsed. Files left behind by
/// crashed editors are the caller's problem — they carry a pid to match
/// against, which is exactly what the supervisor does.
pub fn list_endpoints() -> Vec<(PathBuf, McpEndpoint)> {
    let mut out = Vec::new();
    let Some(dir) = endpoint_dir() else { return out };
    let Ok(entries) = std::fs::read_dir(&dir) else { return out };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("endpoint") && name.ends_with(".json")) {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            if let Ok(endpoint) = serde_json::from_str::<McpEndpoint>(&text) {
                out.push((entry.path(), endpoint));
            }
        }
    }
    out
}

/// The endpoint belonging to the editor process we spawned. Exact pid match
/// only — v0.3.3 writes one shared `endpoint.json` every editor overwrites,
/// so a file carrying another pid belongs to another editor (or its stale
/// corpse). Accepting it connected the smoke test to the wrong editor: the
/// fallback that was here is removed deliberately.
pub fn endpoint_for_pid(pid: u32) -> Option<McpEndpoint> {
    list_endpoints()
        .into_iter()
        .find(|(_, e)| e.pid == pid)
        .map(|(_, e)| e)
}

/// Forget every endpoint file. The editor deletes its own on a clean exit;
/// crash leftovers are ours to sweep before spawning so a stale file can
/// never be mistaken for the new server's. Only files whose pid is dead
/// are removed — a live editor's file is not ours to delete.
pub fn sweep_dead_endpoints() {
    for (path, endpoint) in list_endpoints() {
        if !pid_alive(endpoint.pid) {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    // OpenProcess with zero access is not a thing; PROCESS_QUERY_LIMITED_INFORMATION
    // is the least privilege that answers "does this pid exist".
    // Cheap route without unsafe WinAPI bindings: tasklist is always present,
    // Cost is one process spawn per sweep — sweeps are rare, correctness first.
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid), "/NH"])
        .output()
        .map(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            // The /FI pid filter is exact; a matching row carries the pid as
            // a whitespace-delimited token, the localized "no tasks" never does.
            let needle = pid.to_string();
            text.split_whitespace().any(|token| token == needle)
        })
        .unwrap_or(true) // cannot tell → treat as alive, never delete blindly
}

#[cfg(not(windows))]
fn pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parses_the_measured_v033_shape() {
        let raw = r#"{
            "url": "http://127.0.0.1:47832/mcp",
            "token": "5b80ec",
            "pid": 41256,
            "client_config": { "mcpServers": { "pulsar": { "type": "http" } } }
        }"#;
        let endpoint: McpEndpoint = serde_json::from_str(raw).unwrap();
        assert_eq!(endpoint.url, "http://127.0.0.1:47832/mcp");
        assert_eq!(endpoint.pid, 41256);
        assert!(endpoint.project.is_none(), "v0.3.3 writes no project field");
        assert!(!endpoint.is_headless(), "the release build advertises nothing");
    }

    #[test]
    fn patched_engine_advertises_headless_capability() {
        let raw = r#"{
            "url": "http://127.0.0.1:47833/mcp",
            "token": "abc",
            "pid": 41300,
            "capabilities": ["headless"]
        }"#;
        let endpoint: McpEndpoint = serde_json::from_str(raw).unwrap();
        assert!(endpoint.is_headless(), "the patch's capability is the negotiation channel");
    }
}
