//! `opaline.json` — project configuration (§2.3). Read from the workspace
//! directory first, then the repo root: per-workspace overrides beat
//! project defaults, which is the only layering that makes sense when the
//! whole point of workspaces is divergence.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpalineConfig {
    #[serde(default)]
    pub scripts: Scripts,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Scripts {
    #[serde(default)]
    pub setup: String,
    #[serde(default)]
    pub run: Vec<RunAction>,
    #[serde(default)]
    pub archive: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunAction {
    pub name: String,
    pub command: String,
    /// How to stop it; empty means kill the process tree — honest default,
    /// since most dev servers die fine that way.
    #[serde(rename = "stopCommand", default)]
    pub stop_command: String,
    /// "non-concurrent" refuses a second copy while one runs; anything else
    /// (including absent) allows parallel instances.
    #[serde(default)]
    pub mode: String,
}

impl RunAction {
    pub fn non_concurrent(&self) -> bool {
        self.mode == "non-concurrent"
    }
}

/// Load the effective config for a workspace: workspace-local file wins
/// wholesale when present — merging JSON configs key-by-key produces
/// surprises nobody asked for; whole-file override is at least explainable.
pub fn load(workspace_path: &Path, repo_root: &Path) -> OpalineConfig {
    for base in [workspace_path, repo_root] {
        let path = base.join("opaline.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(config) = serde_json::from_str(&text) {
                return config;
            }
        }
    }
    OpalineConfig::default()
}

/// The environment every script runs with (§2.3) — scripts are written
/// against these names, so they are the contract.
pub fn script_env(
    workspace_path: &Path,
    workspace_name: &str,
    root_path: &Path,
    default_branch: &str,
    port: i64,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("OPALINE_ROOT_PATH".into(), root_path.display().to_string());
    env.insert("OPALINE_WORKSPACE_PATH".into(), workspace_path.display().to_string());
    env.insert("OPALINE_WORKSPACE_NAME".into(), workspace_name.into());
    env.insert("OPALINE_DEFAULT_BRANCH".into(), default_branch.into());
    env.insert("OPALINE_PORT".into(), port.to_string());
    env
}

/// A running script process with its output captured for streaming to the
/// terminal view. Synchronous reads on a dedicated thread: the GUI polls,
/// the process never blocks on a full pipe — the classic deadlock this
/// construction exists to avoid.
pub struct RunProcess {
    pub name: String,
    pub action_command: String,
    child: std::process::Child,
    output: std::sync::Arc<std::sync::Mutex<String>>,
    /// One reader thread PER PIPE (stdout, stderr). A single thread
    /// alternating blocking reads deadlocks exactly when it matters: a
    /// child flooding stderr while silent on stdout fills the stderr
    /// pipe and blocks, while the reader blocks waiting for stdout data
    /// that will never come — each side waiting for the other forever.
    readers: Vec<std::thread::JoinHandle<()>>,
    stop_command: String,
    workspace_path: PathBuf,
    env: HashMap<String, String>,
}

impl RunProcess {
    /// Spawn an action in the workspace directory with the contract env.
    /// Shells differ by platform — cmd on Windows, sh elsewhere — but the
    /// contract (a workspace-local shell command) is the same.
    pub fn spawn(
        action: &RunAction,
        workspace_path: &Path,
        env: HashMap<String, String>,
    ) -> anyhow::Result<RunProcess> {
        spawn_command(&action.command, &action.name, workspace_path, &env, action.stop_command.clone())
    }
}

/// Run newline-separated script lines sequentially, to completion, in the
/// given directory — the execution shape of setup/archive (§2.3), unlike
/// run actions which are managed long-runners. Returns (success, output);
/// the first failing line stops the sequence, because a setup that
/// half-completed is worse than one that never started.
pub fn run_script_lines(
    script: &str,
    cwd: &Path,
    env: std::collections::HashMap<String, String>,
) -> (bool, String) {
    let mut all_output = String::new();
    for line in script.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        all_output.push_str(&format!("$ {line}
"));
        let mut command = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.args(["/c", line]);
            c
        } else {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", line]);
            c
        };
        command.current_dir(cwd).envs(&env);
        match command.output() {
            Ok(out) => {
                all_output.push_str(&String::from_utf8_lossy(&out.stdout));
                all_output.push_str(&String::from_utf8_lossy(&out.stderr));
                if !out.status.success() {
                    all_output.push_str(&format!("
[exit {}]
", out.status.code().unwrap_or(-1)));
                    return (false, all_output);
                }
            }
            Err(e) => {
                all_output.push_str(&format!("
[spawn failed: {e}]
"));
                return (false, all_output);
            }
        }
    }
    (true, all_output)
}

/// Append with a tail cap: a dev server running for hours prints
/// megabytes, and the terminal view only ever shows the end. 64KB of tail
/// is generous for 24 lines and finite for memory — the trade is explicit.
fn push_capped(output: &std::sync::Arc<std::sync::Mutex<String>>, bytes: &[u8]) {
    const CAP: usize = 64 * 1024;
    let mut guard = output.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.push_str(&String::from_utf8_lossy(bytes));
    if guard.len() > CAP {
        let cut = guard.len() - CAP;
        // Cut on a char boundary — UTF-8 continuation bytes are not text.
        let mut idx = cut;
        while idx < guard.len() && !guard.is_char_boundary(idx) {
            idx += 1;
        }
        guard.drain(..idx);
    }
}

/// Kill a script process AND everything it spawned. The direct-child
/// kill this replaces leaked grandchildren on every stop: the shell
/// (cmd/sh) died, its dev-server child kept the port, the pipes, and the
/// workspace's illusion of cleanliness. Windows gets taskkill's tree;
/// unix gets the process group the shell was made leader of at spawn.
fn kill_child_tree(child: &std::process::Child) {
    let pid = child.id();
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn spawn_command(
    command: &str,
    name: &str,
    workspace_path: &Path,
    env: &HashMap<String, String>,
    stop_command: String,
) -> anyhow::Result<RunProcess> {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(workspace_path);
    cmd.envs(env);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.stdin(std::process::Stdio::null());
    // The shell leads its own process group on unix so stop() can signal
    // the whole tree, not just the shell — dev servers spawn children
    // that would otherwise outlive every stop and every workspace switch.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("spawn '{command}': {e}"))?;

    let output = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    // One drain thread per pipe — see the `readers` field for the
    // deadlock this avoids. Interleaving order between the streams is
    // approximate either way; a terminal view does not need better.
    let mut readers = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let out = output.clone();
        readers.push(std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => push_capped(&out, &buf[..n]),
                }
            }
        }));
    }
    if let Some(mut pipe) = child.stderr.take() {
        let out = output.clone();
        readers.push(std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => push_capped(&out, &buf[..n]),
                }
            }
        }));
    }

    Ok(RunProcess {
        name: name.to_string(),
        action_command: command.to_string(),
        child,
        output,
        readers,
        stop_command,
        workspace_path: workspace_path.to_path_buf(),
        env: env.clone(),
    })
}

impl RunProcess {
    /// Everything the process has printed so far — the terminal view's
    /// data source. Append-only; the view tracks its own offset.
    pub fn output(&self) -> String {
        self.output.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Stop honestly: the configured stopCommand when there is one
    /// (databases need graceful shutdowns), process kill otherwise.
    pub fn stop(&mut self) {
        if !self.stop_command.is_empty() && self.is_alive() {
            let _ = spawn_detached(&self.stop_command, &self.workspace_path, &self.env);
            // Give the graceful stop a moment before escalating.
            for _ in 0..20 {
                if !self.is_alive() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        kill_child_tree(&self.child);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_detached(command: &str, dir: &Path, env: &HashMap<String, String>) -> anyhow::Result<()> {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(dir);
    cmd.envs(env);
    cmd.spawn()?;
    Ok(())
}

impl Drop for RunProcess {
    fn drop(&mut self) {
        // Dropping the handle without killing would leak dev servers every
        // time a workspace switches — the glow in the sidebar would be a lie.
        kill_child_tree(&self.child);
        let _ = self.child.kill();
        let _ = self.child.wait();
        for r in self.readers.drain(..) {
            let _ = r.join();
        }
    }
}

/// The per-workspace registry of running scripts — what the control
/// tower's "glow" reads and what `non-concurrent` consults.
///
/// Keys are INSTANCE keys (`"name#N"` with a monotonic counter), never
/// bare script names: the documented contract allows parallel instances
/// of one script, and a name-keyed map made every second start drop the
/// first RunProcess — whose Drop kills the process tree. The silent
/// kill was the exact opposite of the documented semantics.
#[derive(Default)]
pub struct RunTable {
    running: HashMap<String, RunProcess>,
    next_instance: u64,
}

impl RunTable {
    /// Start one instance; returns its instance key — the only honest
    /// handle for stopping or reading exactly this copy.
    pub fn start(
        &mut self,
        action: &RunAction,
        workspace_path: &Path,
        env: HashMap<String, String>,
    ) -> anyhow::Result<String> {
        if action.non_concurrent()
            && self
                .running
                .values_mut()
                .any(|p| p.name == action.name && p.is_alive())
        {
            anyhow::bail!("'{}' is already running (non-concurrent)", action.name);
        }
        let process = RunProcess::spawn(action, workspace_path, env)?;
        self.next_instance += 1;
        let key = format!("{}#{}", action.name, self.next_instance);
        self.running.insert(key.clone(), process);
        Ok(key)
    }

    /// Stop exactly one instance by the key `start` returned — other
    /// instances of the same script keep running, untouched.
    pub fn stop(&mut self, instance_key: &str) {
        if let Some(mut p) = self.running.remove(instance_key) {
            p.stop();
        }
    }

    /// Stop every live instance of a script name — the shape a UI
    /// stop button wants when it does not track instances.
    pub fn stop_named(&mut self, name: &str) {
        let keys: Vec<String> = self
            .running
            .iter()
            .filter(|(_, p)| p.name == name)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if let Some(mut p) = self.running.remove(&key) {
                p.stop();
            }
        }
    }

    pub fn stop_all(&mut self) {
        for (_, mut p) in self.running.drain() {
            p.stop();
        }
    }

    /// Per-instance detail: (script name, instance key, alive, output).
    /// Finished processes keep their rows — their output is exactly what
    /// the user wants to read after a crash; they leave only when stopped
    /// explicitly.
    pub fn snapshot_instances(&mut self) -> Vec<(String, String, bool, String)> {
        self.running
            .iter_mut()
            .map(|(key, p)| {
                let alive = p.is_alive();
                (p.name.clone(), key.clone(), alive, p.output())
            })
            .collect()
    }

    /// The control-tower snapshot, aggregated per script NAME because the
    /// UI's run/stop rows are name-keyed: (name, any-instance-alive,
    /// output). Parallel instances collapse into one row here by design —
    /// the glow answers "is this script running", and the instance detail
    /// stays available through snapshot_instances. Output prefers a live
    /// instance, falling back to the most recently finished one — the
    /// crash output is exactly what the user wants to read.
    pub fn snapshot(&mut self) -> Vec<(String, bool, String)> {
        let mut order: Vec<String> = Vec::new();
        for p in self.running.values() {
            if !order.contains(&p.name) {
                order.push(p.name.clone());
            }
        }
        order.into_iter()
            .map(|name| {
                let mut any_alive = false;
                let mut live_output = None;
                let mut dead_output = None;
                for p in self.running.values_mut().filter(|p| p.name == name) {
                    if p.is_alive() {
                        any_alive = true;
                        live_output = Some(p.output());
                    } else {
                        dead_output = Some(p.output());
                    }
                }
                (name, any_alive, live_output.or(dead_output).unwrap_or_default())
            })
            .collect()
    }

    /// Count of script instances actually alive — the sidebar glow's truth.
    pub fn active_count(&mut self) -> usize {
        let mut count = 0;
        for p in self.running.values_mut() {
            if p.is_alive() {
                count += 1;
            }
        }
        count
    }

    /// Names of scripts with at least one live instance, deduplicated.
    pub fn active_names(&mut self) -> Vec<String> {
        let mut names = Vec::new();
        for p in self.running.values_mut() {
            if p.is_alive() && !names.contains(&p.name) {
                names.push(p.name.clone());
            }
        }
        names
    }

    /// Instance keys actually alive right now — the stop handles.
    pub fn active_instances(&mut self) -> Vec<String> {
        let mut keys = Vec::new();
        for (key, p) in self.running.iter_mut() {
            if p.is_alive() {
                keys.push(key.clone());
            }
        }
        keys
    }

    /// Output of one instance by exact key, or — given a bare script
    /// name — of its first matching instance. Ambiguity across parallel
    /// instances is the caller's sign to use keys.
    pub fn output(&mut self, key_or_name: &str) -> Option<String> {
        if let Some(p) = self.running.get(key_or_name) {
            return Some(p.output());
        }
        self.running
            .values_mut()
            .find(|p| p.name == key_or_name)
            .map(|p| p.output())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_documented_shape() {
        let json = r#"{
          "scripts": {
            "setup": "cargo fetch",
            "run": [
              {"name": "Dev", "command": "cargo run", "stopCommand": "", "mode": "non-concurrent"},
              {"name": "Tests", "command": "cargo test", "mode": "non-concurrent"}
            ],
            "archive": "rm -rf target"
          }
        }"#;
        let config: OpalineConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.scripts.setup, "cargo fetch");
        assert_eq!(config.scripts.run.len(), 2);
        assert_eq!(config.scripts.run[0].name, "Dev");
        assert!(config.scripts.run[0].non_concurrent());
        assert_eq!(config.scripts.archive, "rm -rf target");
    }

    #[test]
    fn workspace_file_beats_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(repo.join("opaline.json"), r#"{"scripts": {"setup": "repo-setup"}}"#).unwrap();
        assert_eq!(load(&ws, &repo).scripts.setup, "repo-setup");
        std::fs::write(ws.join("opaline.json"), r#"{"scripts": {"setup": "ws-setup"}}"#).unwrap();
        assert_eq!(load(&ws, &repo).scripts.setup, "ws-setup");
    }

    #[test]
    fn env_carries_the_contract() {
        let env = script_env(Path::new("/ws"), "fix-auth", Path::new("/root"), "main", 4100);
        assert_eq!(env["OPALINE_WORKSPACE_NAME"], "fix-auth");
        assert_eq!(env["OPALINE_PORT"], "4100");
        assert_eq!(env["OPALINE_DEFAULT_BRANCH"], "main");
        assert_eq!(env["OPALINE_ROOT_PATH"], "/root");
        assert_eq!(env["OPALINE_WORKSPACE_PATH"], "/ws");
    }
}
