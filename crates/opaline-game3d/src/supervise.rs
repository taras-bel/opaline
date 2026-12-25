//! The editor process supervisor: spawn, endpoint wait, per-workspace pool.
//!
//! One editor per workspace — the same discipline Concat's project lock
//! enforces in the video studio, here enforced by us: Pulsar's MCP controls
//! one open project per editor process, and two editors on one project are
//! two writers on one scene file.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::client::PulsarClient;
use crate::endpoint;
use crate::resolve;

/// How long the editor may take to publish its MCP endpoint. First boots
/// scan content and build render pipelines — measured tens of seconds on a
/// template project — while later boots are a few seconds.
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(120);

pub struct PulsarBackend {
    pub client: PulsarClient,
    pub project_path: PathBuf,
    /// The editor process. Kept alive by the pool; dropping kills the
    /// editor (kill_on_drop), which is what opaline shutdown wants.
    child: tokio::process::Child,
}

impl PulsarBackend {
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }
}

#[derive(Clone, Default)]
pub struct PulsarBackendPool {
    backends: Arc<tokio::sync::Mutex<std::collections::HashMap<PathBuf, Arc<PulsarBackend>>>>,
}

impl PulsarBackendPool {
    /// Open (or reuse) the editor backend for one workspace. The mutex is
    /// held across the spawn — it is also the singleflight: editors are
    /// heavy, spawns are rare, and a raced double-spawn costs minutes, not
    /// the microseconds a finer lock would save.
    pub async fn open(&self, workspace: &Path) -> Result<Arc<PulsarBackend>> {
        let key = workspace.to_path_buf();
        let mut backends = self.backends.lock().await;
        if let Some(backend) = backends.get(&key) {
            // Liveness: a dead pid or a refused MCP call both mean respawn.
            if backend.pid().is_some() && backend.client.hierarchy().await.is_ok() {
                return Ok(backend.clone());
            }
            backends.remove(&key);
        }
        let backend = Arc::new(spawn_backend(workspace).await?);
        backends.insert(key, backend.clone());
        Ok(backend)
    }

    /// Drop every editor — opaline shutdown. kill_on_drop does the rest.
    pub async fn shutdown(&self) {
        self.backends.lock().await.clear();
    }
}

/// The process-wide pool: one editor per workspace across every consumer —
/// studios, tests, agent tools share it or they would spawn competing
/// editors on the same project files.
pub fn shared_pool() -> PulsarBackendPool {
    static POOL: std::sync::OnceLock<PulsarBackendPool> = std::sync::OnceLock::new();
    POOL.get_or_init(PulsarBackendPool::default).clone()
}

/// Spawn the editor for one workspace and connect its MCP client.
pub async fn spawn_backend(workspace: &Path) -> Result<PulsarBackend> {
    let exe = resolve::resolve_pulsar().ok_or_else(|| {
        anyhow!(
            "Pulsar не установлен. Выполните `opaline game-tools-install` или задайте OPALINE_PULSAR=/path/to/pulsar_engine.exe"
        )
    })?;
    let project_path = resolve::project_location(workspace);
    prepare_project(&project_path)?;

    // Crash leftovers must never be mistaken for the new server's file.
    endpoint::sweep_dead_endpoints();

    let mut command = tokio::process::Command::new(&exe);
    command
        .arg("--project-path")
        .arg(&project_path)
        .arg("--skip-compatibility-notice")
        .env("PULSAR_MCP", "1")
        // Measured: with the default port already taken by another editor,
        // the second server's documented free-port fallback does not happen
        // in v0.3.3 — no endpoint is ever published. Every workspace gets an
        // explicitly probed free port instead.
        .env("PULSAR_MCP_PORT", free_port().to_string())
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        // The editor is a GUI application; no console window either way.
        command.creation_flags(0x08000000);
    }
    let child = command
        .spawn()
        .with_context(|| format!("spawn Pulsar engine {}", exe.display()))?;
    let pid = child.id().ok_or_else(|| anyhow!("spawned editor has no pid"))?;

    let endpoint = wait_for_endpoint(pid, ENDPOINT_TIMEOUT).await?;
    let client = connect_when_ready(&endpoint, ENDPOINT_TIMEOUT).await?;
    go_headless(pid, &client).await;
    Ok(PulsarBackend { client, project_path, child })
}

/// Opaline owns the UI; the editor exists only to serve MCP. Two changes
/// turn it into a backend: its window leaves the screen and the taskbar,
/// and the renderer stops drawing frames nobody watches. Edits and
/// screenshots still render on demand — `keep_rendering` only drops the
/// unconditional per-frame draw.
async fn go_headless(pid: u32, client: &PulsarClient) {
    hide_editor_windows(pid).await;
    // keep_rendering=false stays out until its screenshot interaction is
    // measured — a static scene may not draw a fresh frame for the shot.
    let _ = client;
}

#[cfg(windows)]
async fn hide_editor_windows(pid: u32) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    // Measured, not assumed: SW_HIDE and minimising both stop the viewport
    // from drawing and the screenshot tool answers "the viewport did not
    // pick the request up … it is not drawing". The window must stay
    // VISIBLE to render — so it goes off-screen instead: the classic
    // -32000 corner every invisible-window utility uses. The OS still
    // counts the window as shown, frames keep drawing on demand, and the
    // user never sees it.
    unsafe extern "system" fn banish_if_ours(hwnd: HWND, lp: isize) -> i32 {
        unsafe {
            let mut owner_pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut owner_pid);
            if owner_pid == lp as u32 && IsWindowVisible(hwnd) != 0 {
                SetWindowPos(hwnd, std::ptr::null_mut(), -32000, -32000, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
            }
        }
        1
    }
    // The window appears after MCP readiness — poll briefly, then give up
    // silently: a visible editor window is a wart, not a correctness issue.
    for _ in 0..30 {
        unsafe { EnumWindows(Some(banish_if_ours), pid as isize) };
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[cfg(not(windows))]
async fn hide_editor_windows(_pid: u32) {}

/// Connect once the editor's tool surface is actually up. The MCP server
/// starts early in the boot, but the level_editor_* family registers with
/// the level panel — a client fast enough to connect at endpoint appearance
/// meets "unknown tool" refusals (the first live-test failure). The server
/// answers tools/call from its live registry, not ours, so readiness is
/// probed with a real call; a refused probe drops the connection (the tool
/// snapshot is handshake-time) and retries fresh.
async fn connect_when_ready(endpoint: &endpoint::McpEndpoint, timeout: Duration) -> Result<PulsarClient> {
    let start = Instant::now();
    loop {
        let client = PulsarClient::connect(endpoint).await?;
        match client.hierarchy().await {
            Ok(_) => return Ok(client),
            Err(_) if start.elapsed() < timeout => {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(err) => return Err(err.context("editor tools never became ready")),
        }
    }
}

async fn wait_for_endpoint(pid: u32, timeout: Duration) -> Result<endpoint::McpEndpoint> {
    let start = Instant::now();
    loop {
        if let Some(endpoint) = endpoint::endpoint_for_pid(pid) {
            return Ok(endpoint);
        }
        if start.elapsed() > timeout {
            bail!(
                "editor pid {pid} published no MCP endpoint within {}s",
                timeout.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The project folder must exist with a Pulsar.toml or the engine refuses
/// to start (measured: it prints the Hub hint and exits). The manifest we
/// write is the upstream template minimum; everything else the engine
/// generates on first sync.
fn prepare_project(project_path: &Path) -> Result<()> {
    std::fs::create_dir_all(project_path)
        .with_context(|| format!("create {}", project_path.display()))?;
    let manifest = project_path.join("Pulsar.toml");
    if !manifest.is_file() {
        std::fs::write(
            &manifest,
            "[project]\nversion = \"0.1.0\"\n\n# Plugins turned on or off by id, for example \"pulsar.voxel\" = false.\n[plugins]\n",
        )
        .with_context(|| format!("write {}", manifest.display()))?;
    }
    // The src tree is where game code lives; the engine's sync picks it up.
    std::fs::create_dir_all(project_path.join("src")).ok();

    // The editor opens <project>/scene/default.level at startup (measured in
    // upstream ui_level_editor): without it no level is open and the whole
    // level_editor_* tool family never registers — the live test failure that
    // motivated this file. The format is the upstream "2.1" object JSON;
    // an empty object list is a valid empty scene.
    let scene_dir = project_path.join("scene");
    std::fs::create_dir_all(&scene_dir).ok();
    let level = scene_dir.join("default.level");
    if !level.is_file() {
        std::fs::write(&level, "{
  \"version\": \"2.1\",
  \"objects\": []
}
")
            .with_context(|| format!("write {}", level.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Full live round trip against the real engine: spawn the editor for a
    /// fresh workspace, connect over the discovered endpoint, mutate the
    /// scene, render proof. Skips when no engine is installed — the same
    /// discipline as the Concat live smokes. Run with OPALINE_PULSAR pointing
    /// at the engine exe.
    #[tokio::test]
    async fn live_editor_spawn_scene_roundtrip() {
        if resolve::resolve_pulsar().is_none() {
            eprintln!("Pulsar not installed; live editor smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let backend = spawn_backend(dir.path()).await.expect("spawn editor backend");
        assert!(backend.project_path.join("Pulsar.toml").is_file());

        // The scene starts empty or template-shaped; either way our object
        // must appear in the list after spawning.
        let id = backend.client.spawn_object("opaline_smoke").await.expect("spawn object");
        let objects = backend.client.list_objects().await.expect("list objects");
        assert!(
            objects.iter().any(|o| o.id == id),
            "spawned object {id} is absent from the scene list"
        );

        backend
            .client
            .set_position(&id, [0.0, 3.0, 0.0])
            .await
            .expect("set position");

        let shot = dir.path().join("smoke.png");
        let info = backend.client.screenshot(&shot, 640, 360).await.expect("screenshot");
        assert!(info.bytes > 0 && shot.is_file(), "screenshot materialized");

        backend.client.delete_objects(&[id]).await.expect("delete object");
    }
}

/// A currently-free loopback port, found by binding and releasing. The race
/// window before the editor rebinds it is small and the alternative — the
/// engine's own fallback — is measured broken in v0.3.3.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .unwrap_or(47832)
}
