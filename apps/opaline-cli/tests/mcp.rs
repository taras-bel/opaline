//! End-to-end verification of `opaline mcp`: a real subprocess speaking
//! newline-delimited JSON-RPC over real pipes, against a real fleet
//! registry seeded in a tempdir. No mocks — the whole point of the
//! supervisor surface is that external agents can actually speak it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn tempdir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "opaline-mcp-test-{}-{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct McpChild {
    _child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<serde_json::Value>,
}

fn spawn_mcp(fleet_dir: &std::path::Path) -> McpChild {
    let bin = env!("CARGO_BIN_EXE_opaline");
    let mut child = Command::new(bin)
        .arg("mcp")
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("opaline mcp spawns");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    // Responses arrive interleaved with nothing — stdout is pure protocol.
    // A reader thread parses each line into a value and queues it.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                if tx.send(value).is_err() {
                    break;
                }
            }
        }
    });
    McpChild { _child: child, stdin, rx }
}

impl McpChild {
    fn request(&mut self, value: serde_json::Value) -> serde_json::Value {
        writeln!(self.stdin, "{}", serde_json::to_string(&value).unwrap()).unwrap();
        self.stdin.flush().unwrap();
        self.rx
            .recv_timeout(Duration::from_secs(15))
            .expect("response within 15s")
    }
}

fn seed_fleet(fleet_dir: &std::path::Path) -> (opaline_fleet::store::FleetStore, opaline_fleet::Repo, opaline_fleet::Workspace) {
    let store = opaline_fleet::store::FleetStore::open(fleet_dir).unwrap();
    // A real git repository — the registry refuses anything less in the CLI,
    // and the status tool's inspection is only meaningful against one.
    let repo_path = fleet_dir.join("seeded-repo");
    std::fs::create_dir_all(&repo_path).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo_path)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "test@opaline.dev"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo_path.join("README.md"), "seed\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    let repo = store.add_repo("repo-seed", "seeded", &repo_path).unwrap();
    let ws_root = fleet_dir.join("workspaces");
    std::fs::create_dir_all(&ws_root).unwrap();
    let created = opaline_fleet::lifecycle::create_worktree_workspace(
        &store,
        &repo.id,
        "feature-one",
        &ws_root,
        None,
    )
    .unwrap();
    opaline_fleet::lifecycle::provision_blocking(&store, &created.workspace.id).unwrap();
    let ws = store.workspace_by_name("repo-seed", "feature-one").unwrap().unwrap();
    (store, repo, ws)
}

#[test]
fn mcp_server_speaks_jsonrpc_over_stdio() {
    let fleet_dir = tempdir("stdio");
    let (store, _repo, _ws) = seed_fleet(&fleet_dir);
    drop(store);

    let mut mcp = spawn_mcp(&fleet_dir);

    // Handshake.
    let init = mcp.request(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }
    }));
    assert_eq!(init["result"]["serverInfo"]["name"], "opaline-fleet");

    // Tool discovery.
    let tools = mcp.request(serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/list"
    }));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"fleet_workspaces"), "tools: {names:?}");

    // fleet_workspaces against the seeded registry — the truth the tower shows.
    let list = mcp.request(serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "fleet_workspaces", "arguments": {} }
    }));
    let text = list["result"]["content"][0]["text"].as_str().unwrap();
    let rows: serde_json::Value = serde_json::from_str(text).unwrap();
    let arr = rows.as_array().unwrap();
    assert_eq!(arr.len(), 1, "one seeded workspace: {text}");
    assert_eq!(arr[0]["name"], "feature-one");

    // workspace_status through the same addressing the CLI documents.
    let status = mcp.request(serde_json::json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": { "name": "workspace_status", "arguments": { "workspace": "seeded/feature-one" } }
    }));
    let text = status["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed["workspace"], "feature-one", "status payload: {text}");
    assert!(
        parsed["branch"].as_str().unwrap().starts_with("opaline/"),
        "the worktree branch surfaces: {text}"
    );
    // A freshly-provisioned worktree has no drift — the honest zero-state
    // is what a supervisor compares against after the agents start moving.
    assert_eq!(parsed["status"]["dirty"], false);
}

#[test]
fn mcp_unknown_tool_is_an_error_result_not_a_crash() {
    let fleet_dir = tempdir("errors");
    let mut mcp = spawn_mcp(&fleet_dir);
    let response = mcp.request(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "no_such_tool", "arguments": {} }
    }));
    assert_eq!(response["result"]["isError"], true);
    // And the server survives to answer the next request — a crash here
    // would make this recv time out instead.
    let ping = mcp.request(serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }));
    assert!(ping["result"].is_object());
}
