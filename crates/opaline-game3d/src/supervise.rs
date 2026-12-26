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
    /// editor (kill_on_drop). The Mutex lets synchronous teardown
    /// (`kill_blocking` from OpalineApp::drop) reach it: at that point the
    /// tokio runtime is already going down and kill_on_drop's async kill
    /// never runs — measured as two orphaned 500MB editors.
    child: std::sync::Mutex<tokio::process::Child>,
}

impl PulsarBackend {
    pub fn pid(&self) -> Option<u32> {
        self.child.lock().ok().and_then(|child| child.id())
    }

    /// Kill the editor from synchronous teardown. `start_kill` is runtime
    /// independent: it hands the OS a TerminateProcess, nothing async.
    pub fn kill_blocking(&self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.start_kill();
        }
    }
}

#[derive(Clone, Default)]
pub struct PulsarBackendPool {
    backends: Arc<tokio::sync::Mutex<std::collections::HashMap<PathBuf, Arc<PulsarBackend>>>>,
    /// Sync-side teardown registry: every spawned backend lands here, so
    /// synchronous shutdown never needs the async lock - whose
    /// `blocking_lock` panics inside an async context (measured mid-test).
    /// Dead entries are harmless: open()'s liveness probe respawns over
    /// them.
    teardown: Arc<std::sync::Mutex<Vec<Arc<PulsarBackend>>>>,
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
        if let Ok(mut list) = self.teardown.lock() {
            list.push(backend.clone());
        }
        backends.insert(key, backend.clone());
        Ok(backend)
    }

    /// Drop every editor — opaline shutdown. kill_on_drop does the rest.
    pub async fn shutdown(&self) {
        self.backends.lock().await.clear();
    }

    /// Drop every editor from synchronous teardown (OpalineApp::drop), the
    /// same shutdown ordering discipline ConcatBackendPool follows: the app
    /// runtime dies first otherwise, kill_on_drop's async kill never runs,
    /// and every open workspace keeps a 500MB editor alive as an orphan.
    pub fn shutdown_blocking(&self) {
        let pending = self.teardown.lock().map(|mut list| list.drain(..).collect::<Vec<_>>());
        if let Ok(backends) = pending {
            for backend in backends {
                backend.kill_blocking();
            }
        }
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
    // An editor boot is a heavy GPU operation (render pipelines warm up,
    // the kick frame renders a real frame): it holds the arbiter's slot so
    // a vork render never shares the card with a booting engine. The guard
    // releases when the boot settles — the long-lived editor itself does
    // not hold it.
    let _gpu = crate::gpu::heavy_gpu_task().await;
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
        // The patched engine (branch opaline/headless-backend) runs as a
        // true off-screen backend: every window born invisible, no focus
        // steal, no compatibility notice. Unpatched engines ignore the
        // unknown flag and the banish fallback below still applies.
        .arg("--headless")
        .env("PULSAR_MCP", "1")
        .env("PULSAR_HEADLESS", "1")
        // A clean cargo env for the editor's own builds: opaline's test and
        // dev invocations carry CARGO_TARGET_DIR (often a RELATIVE path),
        // which the editor inherits and cargo resolves against the GAME
        // workspace — the PIE build then "succeeds" into a directory the
        // loader never checks (measured: pulsar.dll built into
        // <project>/target-live/release while PIE waited at target/release).
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        // Measured: with the default port already taken by another editor,
        // the second server's documented free-port fallback does not happen
        // in v0.3.3 — no endpoint is ever published. The patch fixes the
        // engine side (bind falls back to a system-picked port); the
        // explicit port here stays so the endpoint the supervisor reads is
        // deterministic even on unpatched engines.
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
    go_headless(pid, &endpoint, &client).await;
    Ok(PulsarBackend { client, project_path, child: std::sync::Mutex::new(child) })
}

/// Opaline owns the UI; the editor exists only to serve MCP. The patched
/// engine announces `"headless"` in its endpoint capabilities: its windows
/// are born off-screen already, and banishing would only fight the engine's
/// own placement. Unpatched engines announce nothing — the banish fallback
/// keeps them working (measured 2026-12-25: off-screen windows render on
/// demand, screenshots work, the user sees nothing).
///
/// Either way the boot ends with a KICK FRAME: winit delivers the level
/// panel's `begin_default_level_load` on its first rendered frame, and an
/// undamaged off-screen window draws nothing by itself — without a forced
/// frame `current_scene` stays unbound and the engine honestly refuses
/// save_scene with "This level has no file yet". One small screenshot is
/// the boot flap that starts the default level's hydration.
async fn go_headless(pid: u32, endpoint: &endpoint::McpEndpoint, client: &PulsarClient) {
    if endpoint.is_headless() {
        eprintln!("[opaline-game3d] engine runs headless-capable; window banishing skipped");
    } else {
        hide_editor_windows(pid).await;
    }
    let kick = std::env::temp_dir().join(format!("opaline-editor-kick-{}.png", pid));
    match client.screenshot(&kick, 320, 180).await {
        Ok(_) => {
            std::fs::remove_file(&kick).ok();
        }
        Err(e) => eprintln!("[opaline-game3d] kick frame failed (save_scene may race boot): {e:#}"),
    }
    // keep_rendering=false stays out until its screenshot interaction is
    // measured — a static scene may not draw a fresh frame for the shot.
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

/// The headless contract's gauge: every OS-visible window the pid owns sits
/// fully off-screen. The windows stay "visible" to the OS ON PURPOSE —
/// hidden/minimized windows stop rendering (measured) — but nothing of the
/// engine may appear on the user's screen. A window the user could see is a
/// broken contract, not a wart.
#[cfg(windows)]
pub fn every_visible_window_offscreen(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};
    struct Probe {
        pid: u32,
        all_offscreen: bool,
        seen: usize,
    }
    unsafe extern "system" fn probe(hwnd: HWND, lp: isize) -> i32 {
        let state = unsafe { &mut *(lp as *mut Probe) };
        let mut owner_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut owner_pid);
            if owner_pid != state.pid || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd, &mut rect) != 0 {
                // Framework infrastructure windows are not user-facing UI:
                // winit's own "Winit Thread Event Target" measures 16×16 at
                // the origin (measured). A window smaller than this in both
                // axes cannot show a user anything — machinery, skipped.
                let tiny = rect.right - rect.left < 64 && rect.bottom - rect.top < 64;
                if tiny {
                    return 1;
                }
                state.seen += 1;
                // Entirely off-screen: the classic -32000 corner. Any part
                // on a real display breaks the contract.
                let on_screen = rect.right > -30000 || rect.bottom > -30000;
                if on_screen {
                    state.all_offscreen = false;
                    let mut buf = [0u16; 128];
                    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), 128) };
                    let title = String::from_utf16_lossy(&buf[..(len as usize).min(128)]);
                    let mut cls = [0u16; 128];
                    let clen = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), 128) };
                    let class = String::from_utf16_lossy(&cls[..(clen as usize).min(128)]);
                    eprintln!(
                        "[headless-gauge] on-screen window: {:?} class={:?} rect=({},{},{},{})",
                        title, class, rect.left, rect.top, rect.right, rect.bottom
                    );
                }
            }
        }
        1
    }
    let mut state = Probe { pid, all_offscreen: true, seen: 0 };
    unsafe { EnumWindows(Some(probe), &mut state as *mut Probe as isize) };
    // Zero windows also passes: nothing to see is nothing on screen.
    state.all_offscreen
}

#[cfg(not(windows))]
pub fn every_visible_window_offscreen(_pid: u32) -> bool {
    true
}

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

    // The default level is the ENGINE's business: it installs its embedded
    // starter (`begin_default_level_load` writes it on the first panel
    // frame and hydrates it). Writing our own file here shipped a stale
    // shape — HEAD rejected it with "missing field `metadata`", the level
    // never bound, and save_scene honestly refused. Measured in
    // engine.log: "Embedded default.level found (210718 bytes)".
    std::fs::create_dir_all(project_path.join("scene")).ok();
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
    ///
    /// The headless contract is pinned here too: after spawning with
    /// `--headless`, a patched engine owns ZERO visible windows (the
    /// off-screen birth), publishes its per-pid endpoint file, and the
    /// scene chain works exactly as in windowed mode.
    #[tokio::test]
    async fn live_editor_spawn_scene_roundtrip() {
        if resolve::resolve_pulsar().is_none() {
            eprintln!("Pulsar not installed; live editor smoke skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let backend = spawn_backend(dir.path()).await.expect("spawn editor backend");
        assert!(backend.project_path.join("Pulsar.toml").is_file());
        let pid = backend.pid().expect("editor pid");

        // The headless contract: nothing ON SCREEN (the windows stay
        // OS-visible on purpose — hidden ones stop rendering), per-pid
        // endpoint on disk.
        let endpoint = endpoint::endpoint_for_pid(pid).expect("endpoint still discoverable");
        if endpoint.is_headless() {
            assert!(
                every_visible_window_offscreen(pid),
                "a headless-capable engine must keep every visible window off-screen"
            );
            eprintln!("patched engine: headless contract confirmed (all windows off-screen)");
        } else {
            eprintln!("unpatched engine: banish fallback exercised, capability checks skipped");
        }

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

        backend.client.delete_objects(&[&id]).await.expect("delete object");

        // No orphans: the pool outlives the test as a process global, and
        // kill_on_drop cannot run once the test runtime is gone (measured:
        // two 500MB editors survived this exact test).
        shared_pool().shutdown_blocking();
    }

    /// Two workspaces, two editors, one machine: the per-pid endpoint file
    /// and the port fallback must let both live side by side — the exact
    /// scenario the shared endpoint.json and the broken port fallback made
    /// impossible on v0.3.3.
    #[tokio::test]
    async fn live_two_workspaces_host_two_editors_concurrently() {
        if resolve::resolve_pulsar().is_none() {
            eprintln!("Pulsar not installed; live concurrency smoke skipped");
            return;
        }
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let pool = shared_pool();
        let (a, b) = tokio::join!(pool.open(first.path()), pool.open(second.path()));
        let a = a.expect("first editor");
        let b = b.expect("second editor");
        let (pa, pb) = (a.pid().expect("pid a"), b.pid().expect("pid b"));
        assert_ne!(pa, pb, "two workspaces cannot share one editor process");
        let ea = endpoint::endpoint_for_pid(pa).expect("endpoint a");
        let eb = endpoint::endpoint_for_pid(pb).expect("endpoint b");
        assert_ne!(ea.url, eb.url, "each editor serves its own endpoint");
        // The objects each side spawns stay in their own scene files.
        let id = a.client.spawn_object("side_a").await.expect("spawn in a");
        let objects_a = a.client.list_objects().await.expect("list a");
        assert!(objects_a.iter().any(|o| o.id == id));
        shared_pool().shutdown_blocking();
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
