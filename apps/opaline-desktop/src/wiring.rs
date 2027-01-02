//! Driver lifecycle in the fleet world: one tokio runtime for the app, one
//! workspace host per fleet workspace the user has opened, one driver per
//! host (its active session). Drivers live as long as their host — turning
//! away to another workspace does not kill the turn, which is the entire
//! point of a fleet.
//!
//! Implemented as `impl OpalineApp` blocks — the methods are the app's,
//! this module just keeps them out of the rendering code.

use crate::app::{now_id, OpalineApp};
use crate::bridge::{spawn_forwarder, GuiEvent, GuiPermissionHandler};
use crate::transcript::DisplayItem;
use opaline_core::config::ProviderEntry;
use opaline_core::{AgentRuntime, ConversationControl, PermissionEngine, SessionStore};
use opaline_fleet::scripts::RunTable;
use opaline_fleet::{FleetStore, Workspace, WorkspaceKind, WorkspaceStatus};
use opaline_providers::Usage;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;

/// App-lifetime infrastructure. Hosts come and go with workspaces; the
/// tokio runtime, the fleet registry, and the single event channel are
/// shared. `events` is NEVER swapped — every event carries its workspace
/// and session tags, so a winding-down driver can never impersonate
/// another session's output.
pub struct Wiring {
    pub tokio: tokio::runtime::Runtime,
    pub fleet: FleetStore,
    pub engine: PermissionEngine,
    pub events: std_mpsc::Receiver<GuiEvent>,
    pub events_tx: std_mpsc::Sender<GuiEvent>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    pub workspaces_root: PathBuf,
    /// MCP mounts shared across driver rebuilds — a remote handshake is
    /// seconds of network, and switch_session rebuilds the driver on
    /// every switch, so without the pool each switch froze the UI thread
    /// for the full handshake. One mount per unique spec set per process.
    pub mcp_pool: std::sync::Arc<opaline_tools::mcp_client::McpPool>,
}

/// Everything the app knows about one fleet workspace beyond its registry
/// row: the session database, the live driver, and the activity states the
/// control tower renders. Created lazily on first visit, dropped never —
/// dropping would kill the driver, and background work is the product.
pub struct WorkspaceHost {
    pub workspace_id: String,
    pub store: opaline_storage::Store,
    pub control: Option<ConversationControl>,
    /// The session the driver serves — the workspace's implement tab, so
    /// to speak. Switching sessions within the workspace swaps the driver;
    /// sessions share a filesystem, so parallel agents inside one
    /// workspace are a file-corruption machine, not a feature.
    pub active_session: String,
    pub sessions: Vec<opaline_core::SessionSummary>,
    pub turn_active: bool,
    /// A permission question is parked here while the user looks at
    /// another workspace — the control tower's needs-input state.
    pub needs_input: bool,
    /// Turn completed while nobody was watching.
    pub unread: bool,
    /// Queued inputs of the active session — they live in the driver,
    /// which survives switching away now, so the strip survives with it.
    pub queued: Vec<String>,
    /// Running script processes (the sidebar glow reads this).
    pub run_table: RunTable,
    /// Permission questions parked for sessions of this workspace.
    pub parked_permissions: HashMap<String, Vec<Arc<crate::bridge::PermissionRequest>>>,
    /// O9-15: the session whose driver spawn waits for the retiring
    /// driver's death certificate. Sessions share a filesystem, so a
    /// replacement driver built while the old one is still executing
    /// tools is a file-corruption machine — the spawn is deferred, the
    /// interrupt+drop retires the old driver, and RuntimeEnded (which
    /// rides the same FIFO channel as the events, so every stale event
    /// is necessarily drained before it) is the only spawn trigger.
    pub deferred_session: Option<String>,
    /// The death certificate arrived while the user was in another
    /// workspace: correctness kept (nothing spawned concurrently) but
    /// the driver builds on RETURN, not in whatever workspace happens
    /// to be active then. Awaiting-adoption, distinct from
    /// awaiting-teardown above — conflating them deadlocks.
    pub spawn_on_return: Option<String>,
    /// Sessions that already spent their one MCP-warm retry (O6-02):
    /// the deferred build re-enters switch_session when the pool heats,
    /// and without this guard a fully-dead server set would loop the
    /// deferral forever. One retry per session, then an honest MCP-less
    /// driver with the partial-mount message doing the explaining.
    pub mcp_retry_exhausted: std::collections::HashSet<String>,
    /// The session whose driver build is parked waiting for the warm
    /// pool — set when the deferral fires, cleared when a build for it
    /// actually produces a driver. Adoption escalates ONLY on this
    /// marker: inferring expectation from control=None catches every
    /// test harness that never builds drivers, and the dead-driver case
    /// deliberately rebuilds lazily, not on return.
    pub mcp_pending: Option<String>,
    /// The workspace's opaline.json — run actions and scripts. Loaded at
    /// host open; edits mid-session are reread on workspace re-entry,
    /// which is the honest cadence for a file the agent itself may write.
    pub project_config: opaline_fleet::scripts::OpalineConfig,
    /// Plain-data snapshot of the run table, swept at frame start —
    /// rendering never touches process handles directly.
    pub run_snapshot: Vec<(String, bool, String)>,
    /// Which run action's output the terminal panel shows — the user
    /// picks by clicking; default is the most recently started.
    pub terminal_focus: Option<String>,
    /// Terminal panel visibility — output takes vertical space the chat
    /// usually wants, so it is a deliberate toggle, not a permanent split.
    pub terminal_open: bool,
    /// Edge-trigger memory for attention requests — flashing must happen
    /// on the transition, not on every frame the condition stays true.
    pub attention_asked_input: bool,
    pub attention_asked_unread: bool,
    /// Last known ship state — the inspector's input. Refreshed off-thread.
    pub ship: Option<opaline_fleet::ship::ShipState>,
    /// Millis timestamp of the last refresh — staleness drives re-fetch.
    pub ship_fetched: i64,
    /// A refresh or direct action is in flight — no duplicate spawns.
    pub ship_busy: bool,
}

impl WorkspaceHost {
    fn open(workspace_id: &str, path: &Path) -> anyhow::Result<WorkspaceHost> {
        let store = opaline_storage::Store::open(path)?;
        // Config layering per §2.3: workspace first, repo root second.
        // The repo root is the workspace's parent-of-convenience here —
        // for worktrees the config almost always lives in the checkout
        // itself, so the workspace read is the one that matters.
        let project_config = opaline_fleet::scripts::load(path, path);
        Ok(WorkspaceHost {
            workspace_id: workspace_id.to_string(),
            store,
            control: None,
            active_session: String::new(),
            sessions: Vec::new(),
            turn_active: false,
            needs_input: false,
            unread: false,
            queued: Vec::new(),
            run_table: RunTable::default(),
            parked_permissions: HashMap::new(),
            deferred_session: None,
            spawn_on_return: None,
            mcp_retry_exhausted: Default::default(),
            mcp_pending: None,
            project_config,
            run_snapshot: Vec::new(),
            terminal_focus: None,
            terminal_open: false,
            attention_asked_input: false,
            attention_asked_unread: false,
            ship: None,
            ship_fetched: 0,
            ship_busy: false,
        })
    }
}

impl OpalineApp {
    pub(crate) fn ensure_wiring(&mut self, ui: &mut cpui::Ui<'_>) {
        if self.wiring.is_some() || self.startup_failed {
            return;
        }
        let waker = ui.waker();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker.wake());

        let result = (|| -> anyhow::Result<Wiring> {
            let tokio_rt = tokio::runtime::Runtime::new()?;
            let fleet_dir = self
                .fleet_dir
                .clone()
                .or_else(|| std::env::var("OPALINE_FLEET_DIR").ok().map(PathBuf::from))
                .unwrap_or_else(opaline_fleet::store::default_fleet_dir);
            let fleet = FleetStore::open(&fleet_dir)?;
            let (events_tx, events_rx) = std_mpsc::channel();
            let workspaces_root = fleet_dir.join("workspaces");
            Ok(Wiring {
                tokio: tokio_rt,
                fleet,
                engine: PermissionEngine::new(self.mode),
                events: events_rx,
                events_tx,
                wake,
                workspaces_root,
                mcp_pool: std::sync::Arc::new(opaline_tools::mcp_client::McpPool::default()),
            })
        })();
        match result {
            Ok(wiring) => {
                self.wiring = Some(wiring);
                self.bootstrap_fleet();
            }
            Err(e) => {
                self.startup_failed = true;
                self.items.push(DisplayItem::System { text: format!("startup failed: {e:#}") });
            }
        }
    }

    /// First-run and migration policy. The app the user already runs has
    /// sessions in its launch directory — importing that directory as a
    /// Local workspace is what makes the fleet upgrade continuous instead
    /// of a loss of history. Without any workspace at all, a Chat scratch
    /// is created: the chat must never be dead on first launch.
    fn bootstrap_fleet(&mut self) {
        let workspaces = self
            .wiring
            .as_ref()
            .and_then(|w| w.fleet.workspaces().ok())
            .unwrap_or_default();
        let active: Vec<_> = workspaces.iter().filter(|w| w.status != WorkspaceStatus::Archived).collect();

        if active.is_empty() {
            self.import_launch_dir();
        }
        self.refresh_fleet();
        // Open the most recently created active workspace — pinned and
        // recency order come straight from the registry query.
        let first = self
            .fleet_workspaces
            .iter()
            .find(|w| w.status != WorkspaceStatus::Archived)
            .map(|w| w.id.clone());
        if let Some(id) = first {
            self.switch_workspace(&id);
        }
    }

    /// Register the launch directory as a Local workspace, or a fresh Chat
    /// scratch when the directory is unusable. Sessions already in its
    /// `.opaline` database simply appear — the migration is the identity
    /// function on data.
    fn import_launch_dir(&mut self) {
        let launch = self.launch_dir.clone();
        let git_repo = opaline_fleet::git::is_repo(&launch);
        let Some(wiring) = &self.wiring else { return };
        let name = launch
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_string();

        let repo_id = format!("repo-{}", now_id());
        if let Err(e) = wiring.fleet.add_repo(&repo_id, &name, &launch) {
            self.items.push(DisplayItem::System { text: format!("fleet: repo registration failed: {e:#}") });
            return;
        }
        let kind = if git_repo { WorkspaceKind::Local } else { WorkspaceKind::Chat };
        let branch = if git_repo {
            opaline_fleet::git::default_branch(&launch).unwrap_or_default()
        } else {
            String::new()
        };
        let ws = Workspace {
            id: format!("ws-{}", now_id()),
            repo_id,
            name: name.clone(),
            kind,
            status: WorkspaceStatus::Ready,
            path: launch.canonicalize().unwrap_or(launch.clone()).display().to_string(),
            branch,
            auto_branch: false,
            archived_commit: String::new(),
            lane: opaline_fleet::Lane::InProgress,
            pinned: false,
            unread: false,
            parent_id: String::new(),
            port: wiring.fleet.allocate_port().unwrap_or(4100),
            created_at: opaline_fleet::model::now_millis(),
            archived_at: 0,
        };
        if let Err(e) = wiring.fleet.insert_workspace(&ws) {
            self.items.push(DisplayItem::System { text: format!("fleet: workspace import failed: {e:#}") });
        }
    }

    pub(crate) fn refresh_fleet(&mut self) {
        if let Some(wiring) = &self.wiring {
            self.fleet_workspaces = wiring.fleet.workspaces().unwrap_or_default();
            self.fleet_repos = wiring.fleet.repos().unwrap_or_default();
        }
    }

    /// The host for a workspace, opening it on first use. Failure surfaces
    /// as a system line — a workspace whose store won't open is broken,
    /// not invisible.
    /// MCP specs for a workspace, resolved through the app's machine-state
    /// seam: when the test harness pins mcp_path_override, the user-level
    /// file is THAT path (typically nonexistent — hermetic), not whatever
    /// the host machine really has mounted. Production never sets the
    /// override, so production reads exactly what it always did.
    pub(crate) fn mcp_specs_for(&self, workspace_path: impl AsRef<std::path::Path>) -> Vec<(String, opaline_tools::mcp_client::McpServerSpec)> {
        let user_path = self
            .mcp_path_override
            .clone()
            .or_else(opaline_tools::mcp_client::user_mcp_path);
        opaline_tools::mcp_client::load_mcp_specs_in(
            workspace_path.as_ref(),
            user_path.as_deref(),
        )
    }

    pub(crate) fn host_open(&mut self, workspace: &Workspace) -> anyhow::Result<()> {
        if self.hosts.contains_key(&workspace.id) {
            return Ok(());
        }
        let host = WorkspaceHost::open(&workspace.id, Path::new(&workspace.path))?;
        self.hosts.insert(workspace.id.clone(), host);
        // MCP pre-warm (O6-02 bullet 5): the build itself never blocks
        // anymore — it peeks or defers — so this warm is pure overlap:
        // started at host-open, it covers the seconds the user spends
        // looking at transcripts before clicking a session, turning the
        // statistically-common build into a warm peek with no deferral
        // panel at all. Idempotent through the pool's singleflight: the
        // deferral's own warm task shares one handshake generation with
        // this, never two.
        if let Some(wiring) = &self.wiring {
            let specs = self.mcp_specs_for(&workspace.path);
            if !specs.is_empty() {
                let pool = wiring.mcp_pool.clone();
                let root = std::path::PathBuf::from(&workspace.path);
                wiring.tokio.spawn(async move {
                    let _ = pool.mount_in(specs, Some(&root)).await;
                });
            }
        }
        Ok(())
    }

    /// Re-park a displayed-but-unanswered permission card before any
    /// navigation. THE bug this exists for: `pending_permission = None`
    /// on a navigation path used to drop the request into the void while
    /// the driver blocked on it forever — the session bricked invisibly,
    /// a quieter cousin of the unicode incident. The request returns to
    /// the FRONT of its session's FIFO (asked first, answered first) and
    /// needs-input lights the way back.
    fn repark_unanswered(&mut self) {
        let Some(req) = self.pending_permission.take() else { return };
        let workspace = self.active_workspace.clone();
        let session = self.session_id.clone();
        if workspace.is_empty() || session.is_empty() {
            return;
        }
        if let Some(host) = self.hosts.get_mut(&workspace) {
            host.parked_permissions.entry(session).or_default().insert(0, req);
            host.needs_input = true;
        }
    }

    /// Switch the visible workspace. The previous host keeps its driver —
    /// its turns continue, its events keep arriving tagged, and the
    /// sidebar shows the activity. Only the view changes.
    pub(crate) fn switch_workspace(&mut self, workspace_id: &str) {
        self.repark_unanswered();
        let Some(workspace) = self.fleet_workspaces.iter().find(|w| w.id == workspace_id).cloned() else {
            return;
        };
        if let Err(e) = self.host_open(&workspace) {
            self.items.push(DisplayItem::System { text: format!("workspace open failed: {e:#}") });
            return;
        }
        // Visiting clears the attention states — the user is looking now.
        if let Some(host) = self.hosts.get_mut(workspace_id) {
            host.unread = false;
        }
        if let Some(wiring) = &self.wiring {
            let _ = wiring.fleet.set_unread(workspace_id, false);
        }
        self.active_workspace = workspace_id.to_string();
        self.workspace_path = PathBuf::from(&workspace.path);
        // The annotation layer dies at the border: its coordinates are
        // the truth of one workspace's shot — carried across, they would
        // stamp foreign geometry onto another project's page.
        self.studio_state.annotations.clear();
        self.studio_state.ann_drag = None;
        self.studio_state.smart_hover = None;
        // The live browser dies at the border too — harder than the marks:
        // it renders one workspace's server, and carried across it would
        // show another project the previous project's page. The drop
        // kills chromium; the next design_shot respawns on the new host.
        self.studio_state.live = None;
        self.studio_state.live_url = String::new();
        self.studio_state.browse_down = false;
        // The review panel dies at the border hardest of all: its
        // verdict is one workspace's diff, and its specialists burn
        // inference the user will never read. Aborting the task drops
        // the panel future; its JoinSet ends every specialist (O5-04).
        if let Some(task) = self.studio_state.review_task.take() {
            task.abort();
        }

        // Sessions: resume the host's active session when it has one —
        // the driver and its transcript are exactly where the user left
        // them. Otherwise pick the newest stored session, else create.
        let host_session = self.hosts.get(workspace_id).map(|h| h.active_session.clone());
        match host_session {
            Some(s) if !s.is_empty() => {
                self.adopt_host_session(&s);
            }
            _ => {
                let existing = self
                    .hosts
                    .get(workspace_id)
                    .and_then(|h| SessionStore::new(h.store.clone()).list_sessions().ok())
                    .and_then(|mut list| if list.is_empty() { None } else { Some(list.remove(0)) });
                match existing {
                    Some(summary) => {
                        let id = summary.id;
                        self.switch_session(id);
                    }
                    None => self.new_session(),
                }
            }
        }
    }

    /// The host already has a live session — adopt its view without
    /// rebuilding anything. One exception: a teardown completed while
    /// the user was away leaves spawn_on_return parked — the driver
    /// was never built, and adoption is exactly the return it waits
    /// for. Escalating to switch_session then is correct because the
    /// death certificate already processed: no concurrency is possible.
    fn adopt_host_session(&mut self, session_id: &str) {
        let spawn_target = self
            .hosts
            .get_mut(&self.active_workspace)
            .and_then(|h| h.spawn_on_return.take());
        if let Some(target) = spawn_target {
            self.switch_session(target);
            return;
        }
        // The MCP-deferred session is the one adoption must rebuild:
        // its warm-pool retry may have gone stale while the user was
        // away, and adopting it as-is means driverless forever. Narrow
        // by the explicit marker — never by control=None, which is the
        // resting state of every test harness and of dead drivers that
        // deliberately rebuild lazily.
        let mcp_waiting = self
            .hosts
            .get(&self.active_workspace)
            .map(|h| h.mcp_pending.as_deref() == Some(session_id))
            .unwrap_or(false);
        if mcp_waiting {
            self.switch_session(session_id.to_string());
            return;
        }
        self.session_id = session_id.to_string();
        let host = self.hosts.get(&self.active_workspace);
        self.turn_active = host.map(|h| h.turn_active).unwrap_or(false);
        self.queued = host.map(|h| h.queued.clone()).unwrap_or_default();
        let selection = self.hosts.get(&self.active_workspace).and_then(|h| {
            SessionStore::new(h.store.clone()).selection(session_id).ok().flatten()
        });
        self.selection = selection.filter(|(p, m)| !p.is_empty() && !m.is_empty());
        // Parked permission questions resurface — needs-input ends when
        // the user actually sees the question.
        let parked = self
            .hosts
            .get_mut(&self.active_workspace)
            .and_then(|h| h.parked_permissions.remove(session_id))
            .unwrap_or_default();
        if let Some(first) = parked.first() {
            self.pending_permission = Some(first.clone());
            if let Some(host) = self.hosts.get_mut(&self.active_workspace) {
                host.needs_input = false;
                let remaining: Vec<_> = parked.into_iter().skip(1).collect();
                if !remaining.is_empty() {
                    host.parked_permissions.insert(session_id.to_string(), remaining);
                }
            }
        } else {
            self.pending_permission = None;
        }
        self.rebuild_transcript(session_id);
        self.refresh_sessions();
    }

    pub(crate) fn new_session(&mut self) {
        let id = format!("gui-{}", now_id());
        self.items.clear();
        self.switch_session(id);
    }

    /// Start a driver for `session_id` in the ACTIVE workspace (creating
    /// the row if needed) and rebuild the transcript from storage. The
    /// previous driver of this workspace winds down on its own: sessions
    /// share a filesystem, so two live agents in one workspace would be a
    /// corruption machine — serialization within a workspace is the
    /// deliberate product rule. Other workspaces' drivers are untouched.
    pub(crate) fn switch_session(&mut self, session_id: String) {
        if self.active_workspace.is_empty() {
            return;
        }
        self.repark_unanswered();
        let ws_id = self.active_workspace.clone();
        let workspace_path = self.workspace_path.clone();

        // O9-15: retire the workspace's live driver BEFORE anything is
        // built. The old design dropped the control at assignment time
        // and let the driver "wind down on its own" — mid-turn tool
        // execution continued concurrently with the replacement driver
        // in the same filesystem. Now: interrupt the turn, drop the
        // inbox (closure is noticed at the park point), deny every
        // parked permission (a dead driver's question can never be
        // meaningfully answered — and the denial is what unblocks a
        // driver waiting on the oneshot, so teardown cannot hang), and
        // defer the spawn until the death certificate. The certificate
        // rides the same FIFO channel as the events themselves, so by
        // the time it arrives every stale event has already been
        // drained — no generation tagging needed, the invariant is
        // structural: no TurnFinished of the old driver can reset the
        // new turn's state, and usage can never double-count.
        let mut deferred = false;
        if let Some(host) = self.hosts.get_mut(&ws_id) {
            let retiring = host.control.take();
            if let Some(old) = retiring {
                old.interrupt();
                drop(old);
                for (_, questions) in host.parked_permissions.drain() {
                    for q in questions {
                        q.answer(false);
                    }
                }
                host.deferred_session = Some(session_id.clone());
                deferred = true;
            } else if host.deferred_session.is_some() {
                // Teardown already in flight and the user clicked again —
                // the latest target wins, nothing queues.
                host.deferred_session = Some(session_id.clone());
                deferred = true;
            }
        }
        if deferred {
            self.status_line = "останавливаю предыдущего агента…".into();
        }

        // Session's own selection wins over the app default.
        let persisted = self
            .hosts
            .get(&ws_id)
            .and_then(|h| SessionStore::new(h.store.clone()).selection(&session_id).ok().flatten())
            .filter(|(p, m)| !p.is_empty() && !m.is_empty());
        let selection = persisted.or_else(|| self.config.default_selection().map(|(p, m)| (p.id.clone(), m)));
        let (provider_id, model) = match &selection {
            Some((p, m)) => (p.clone(), m.clone()),
            None => (String::new(), String::new()),
        };


        // Row creation + effort reconciliation, exactly the ordering the
        // M2 live test pinned: INSERT first, write-back after.
        let effort = {
            let Some(host) = self.hosts.get(&ws_id) else { return };
            let sessions = SessionStore::new(host.store.clone());
            // Seeding is decided BEFORE the insert: a row that does not
            // exist yet is the only kind that inherits the config default
            // arrangement. Existing rows keep their truth, empty included.
            let is_fresh = sessions.arrangement_cell(&session_id).ok().flatten().is_none();
            let _ = sessions.create_session_full(
                &session_id,
                &workspace_path.display().to_string(),
                &model,
                &provider_id,
                crate::app::mode_name(self.mode),
            );
            if is_fresh {
                if let Some(default_arrangement) = &self.config.arrangement {
                    let _ = sessions.update_arrangement(&session_id, &default_arrangement.to_column());
                }
            }
            let row_effort = sessions.effort(&session_id).ok().flatten().unwrap_or_default();
            let effort = if row_effort.is_empty() { self.effort.clone() } else { row_effort.clone() };
            if effort != row_effort {
                let _ = sessions.update_effort(&session_id, &effort);
            }
            effort
        };
        self.effort = effort.clone();
        self.effort_in_driver = effort.clone();

        // The orchestration arrangement is a session fact, read after the
        // seeding above so a fresh row already carries it: the cell IS the
        // truth, empty means solo. An existing empty cell is a session
        // that IS solo — including the deliberate switch-back — and must
        // not resurrect the config default.
        let arrangement = self
            .hosts
            .get(&ws_id)
            .and_then(|h| SessionStore::new(h.store.clone()).arrangement_cell(&session_id).ok().flatten())
            .map(|cell| opaline_core::orchestra::Arrangement::from_column(&cell))
            .unwrap_or_default();
        self.arrangement = arrangement.clone();

        // Build the driver. Channels are tagged; the old control dropping
        // closes the old driver's inbox and it winds down on its own.
        let provider_entry = self.config.provider(&provider_id).cloned();
        let solo_ctx = provider_entry.as_ref().and_then(|e| window_bytes_for(e.context_window_bytes(), &e.base_url));
        let mut control = None;
        // MCP cold-mount deferral (O6-02 bullet 5): a cold pool means the
        // mount handshake is network-scale, and paying it inside block_on
        // here freezes the UI thread solid — the first-launch freeze this
        // machinery exists to kill. The deferral builds NOTHING (control
        // stays None, the composer is honestly dead, the transcript is
        // already visible — it is just data), warms the pool in the
        // background, and re-enters this exact path when ToolsReady
        // arrives. One retry per session: a fully-dead server set would
        // otherwise loop the deferral forever, so the second miss builds
        // MCP-less and lets the partial-mount message do the explaining.
        let mut mcp_defer = false;
        // The peeked mount is not just a precheck — it IS the toolset the
        // build consumes. The driver build never calls mount_in at all:
        // either the pool is warm and this Arc cost microseconds, or the
        // build defers / goes MCP-less. A blocking handshake on the UI
        // thread is structurally impossible, not merely unlikely.
        let mut warm_mount: Option<std::sync::Arc<opaline_tools::mcp_client::McpMount>> = None;
        if !deferred {
            if let Some(wiring) = &self.wiring {
                let precheck_specs = self.mcp_specs_for(&workspace_path);
                warm_mount = if precheck_specs.is_empty() {
                    None
                } else {
                    wiring
                        .mcp_pool
                        .peek_in(&precheck_specs, Some(std::path::Path::new(&workspace_path)))
                };
                if !precheck_specs.is_empty() && warm_mount.is_none() {
                    let exhausted = self
                        .hosts
                        .get(&ws_id)
                        .map(|h| h.mcp_retry_exhausted.contains(&session_id))
                        .unwrap_or(false);
                    if !exhausted {
                        if let Some(host) = self.hosts.get_mut(&ws_id) {
                            host.mcp_retry_exhausted.insert(session_id.clone());
                            host.mcp_pending = Some(session_id.clone());
                        }
                        let pool = wiring.mcp_pool.clone();
                        let tx = wiring.events_tx.clone();
                        let wake = wiring.wake.clone();
                        let root = std::path::PathBuf::from(&workspace_path);
                        let ws = ws_id.clone();
                        let sess = session_id.clone();
                        wiring.tokio.spawn(async move {
                            let _ = pool.mount_in(precheck_specs, Some(&root)).await;
                            let _ = tx.send(crate::bridge::GuiEvent::ToolsReady {
                                workspace: ws,
                                session: sess,
                            });
                            wake();
                        });
                        self.status_line = "подключаю инструменты…".into();
                        mcp_defer = true;
                    }
                }
            }
        }
        if !deferred && !mcp_defer {
        if let Some(entry) = provider_entry {
            if let Some(provider) = build_provider(&entry, &self.config) {
                if let Some(wiring) = &self.wiring {
                    let Some(host) = self.hosts.get(&ws_id) else { return };
                    let handler = Arc::new(GuiPermissionHandler {
                        requests: wiring.events_tx.clone(),
                        workspace: ws_id.clone(),
                        session: session_id.clone(),
                        wake: Box::new({
                            let wake = wiring.wake.clone();
                            move || wake()
                        }),
                    });
                    // Memory wiring (§3.5): the vault binds to the REPO,
                    // so every workspace of the project shares what its
                    // sessions learn. Tools plus the vault-first injection
                    // arrive together — one without the other is half a
                    // memory.
                    let ws_row = self.fleet_workspaces.iter().find(|w| w.id == ws_id).cloned();
                    let repo_path = ws_row
                        .as_ref()
                        .and_then(|w| wiring.fleet.repo(&w.repo_id).ok().flatten())
                        .map(|r| std::path::PathBuf::from(r.path));
                    let vault = opaline_tools::memory::vault_for_workspace(
                        std::path::Path::new(&workspace_path),
                        repo_path.as_deref(),
                    );
                    let mut tools = opaline_tools::default_tools();
                    let mut prompt_extra = String::new();
                    if let Some(v) = &vault {
                        tools.extend(opaline_tools::memory::memory_tools(v.clone()));
                        prompt_extra = opaline_tools::memory::vault_prompt_section(v, 2500);
                    }
                    let (skill_tools, skill_catalog) = opaline_tools::skill::skill_wiring(
                        std::path::Path::new(&workspace_path),
                        repo_path.as_deref(),
                    );
                    tools.extend(skill_tools);
                    prompt_extra.push_str(&skill_catalog);
                    tools.push(Arc::new(opaline_tools::todo::TodoWrite::new(host.store.clone())));
                    // MCP wiring — same contract as the CLI: external
                    // tool ecosystems join as namespaced proxies, children
                    // inherit them. The mount is the PEEKED Arc from the
                    // precheck above: never a fresh mount_in call, so this
                    // synchronous closure can never pay a handshake. The
                    // proxies hold Arcs to their connections, so the
                    // servers live exactly as long as the toolset does.
                    let mcp_specs_nonempty = !self.mcp_specs_for(&workspace_path).is_empty();
                    if let Some(mount) = warm_mount {
                        tools.extend(mount.1.iter().cloned());
                        // Partial-mount honesty (O6-02): a server missing
                        // from the toolset must be VISIBLE — silent absence
                        // reads exactly like the tool never existing. The
                        // pool retries with backoff on later mounts, so the
                        // message names the mechanism instead of demanding
                        // manual action.
                        if !mount.2.is_empty() {
                            let total = mount.0.len() + mount.2.len();
                            let names: Vec<String> = mount.2.iter().map(|f| f.server_name.clone()).collect();
                            self.items.push(DisplayItem::System {
                                text: format!(
                                    "MCP: {}/{} серверов подключено — недоступны: {} (повторные попытки с backoff при следующих переключениях)",
                                    mount.0.len(), total, names.join(", ")
                                ),
                            });
                        }
                    } else if mcp_specs_nonempty {
                        // The retry is spent and the pool is still cold —
                        // this build carries no MCP tools at all. Silent
                        // absence would read exactly like the servers not
                        // existing; the message also names the recovery
                        // path, because there IS one: a new session gets
                        // a fresh deferral, and by then the backoff
                        // retries may have healed the pool.
                        self.items.push(DisplayItem::System {
                            text: "MCP-серверы недоступны — сессия работает без внешних инструментов; подключение повторится в новой сессии".into(),
                        });
                    }
                    // Video-studio tools ride the editor's backend pool.
                    // This is the crucial process discipline: agent edits
                    // and GUI edits are two clients of ONE Concat process,
                    // never two Concat processes fighting over one project
                    // lock. The tools open lazily, so a chat-only session
                    // does not pay backend startup until video is touched.
                    let is_video_project = opaline_studio::project::StudioProject::open(std::path::Path::new(&workspace_path))
                        .map(|p| p.manifest.kind == opaline_studio::project::ProjectKind::Video)
                        .unwrap_or(false);
                    if is_video_project {
                        let bridge = crate::video_tools::VideoToolBridge::new(
                            PathBuf::from(&workspace_path),
                            &self.video_editor,
                            wiring.wake.clone(),
                        );
                        tools.extend(crate::video_tools::video_tools(bridge));
                    }
                    // Game3d tools ride the same shared engine pool the GUI
                    // editor uses — one Pulsar backend per workspace, agent
                    // and surface are two clients of it, never two editors
                    // fighting over one scene. The five-tool facade replaces
                    // the 116-tool raw MCP mount the context discipline
                    // forbids.
                    let is_game3d_project = opaline_studio::project::StudioProject::open(std::path::Path::new(&workspace_path))
                        .map(|p| p.manifest.kind == opaline_studio::project::ProjectKind::Game3d)
                        .unwrap_or(false);
                    if is_game3d_project {
                        let bridge = crate::game3d_tools::GameToolBridge::new(
                            PathBuf::from(&workspace_path),
                            self.game3d.tx.clone(),
                            wiring.wake.clone(),
                        );
                        tools.extend(crate::game3d_tools::game_tools(bridge));
                    }
                    // Subagent wiring — same contract as the CLI: the
                    // child inherits the parent's tools minus task itself,
                    // the shared engine and handler (approval asks reach
                    // the user transparently), and the vault-armed prompt.
                    // Studio workspaces speak their studio first: the design
                    // charter and system, or the video timeline model.
                    // The consult-mentor is the SOLO arrangement's second
                    // brain — in a mentor-arranged session the inverse
                    // topology already IS the driver, and carrying both
                    // would be two mentors, no hands.
                    let mentor_arrangement = match &arrangement {
                        opaline_core::orchestra::Arrangement::Mentor { driver, ward } => Some((driver.clone(), ward.clone())),
                        _ => None,
                    };
                    let duo_arrangement = match &arrangement {
                        opaline_core::orchestra::Arrangement::Duo { a, b } => Some((a.clone(), b.clone())),
                        _ => None,
                    };
                    // The consult-mentor is the SOLO arrangement's second
                    // brain — mentor sessions ARE the inverse topology and
                    // duo sessions already carry two full brains.
                    let mentor = if mentor_arrangement.is_none() && duo_arrangement.is_none() {
                        opaline_core::mentor::build_mentor(&self.config.mentor, &self.config)
                    } else {
                        None
                    };
                    if let Some(m) = &mentor {
                        prompt_extra.push_str(&opaline_core::mentor::mentor_prompt_section(&m.label));
                    }
                    let studio = crate::studio_view::studio_prompt_for(std::path::Path::new(&workspace_path))
                        .map(|p| format!("{p}\n\n---\n\n"))
                        .unwrap_or_default();
                    // Outbound exfiltration guard (O6-07) — same discipline as the CLI:
                    // environment-declared credentials, per-session canary in the prompt.
                    let exfil_ctx = opaline_core::exfil::exfil_context_from_environment();
                    if let Some(canary) = exfil_ctx.canary.clone() {
                        prompt_extra = format!("{}
{}", opaline_core::exfil::canary_prompt_line(&canary), prompt_extra);
                    }
                    let egress_trusted = opaline_core::config::egress_trusted_destinations_from_user_config();
                    let mut full_prompt = format!("{studio}{}{}", opaline_core::prompt::system_prompt(self.mode), prompt_extra);
                    if let Some(m) = mentor {
                        tools.push(Arc::new(opaline_core::mentor::ConsultMentorTool::new(m)));
                    }
                    let handler_dyn: Arc<dyn opaline_core::PermissionHandler> = handler;
                    let hooks = opaline_core::HookSet::load(&workspace_path);
                    let trusted_out = opaline_core::config::trusted_output_servers_from_user_config();
                        let parallel_fanout = opaline_core::config::max_parallel_children_from_user_config();
                    let mut driver_provider = provider.clone();
                    let mut driver_model = model.clone();
                    let mut driver_ctx = solo_ctx;
                    if duo_arrangement.is_some() {
                        // Duo assembles per-side inside its own fork below —
                        // neither the mentor's read-only shell nor the solo
                        // subagent belongs in the shared base.
                    } else if let Some((driver_ref, ward_ref)) = mentor_arrangement {
                        // Mentor arrangement: the strong model drives with
                        // read-only inspection + delegate, the ward executes
                        // on its own provider. Same factory as the CLI —
                        // one topology, two front-ends. Unresolvable refs
                        // degrade the session to solo rather than bricking
                        // it: a provider removed from config must not make
                        // the session unopenable.
                        let pair = self.config.provider(&driver_ref.provider).cloned().and_then(|e| build_provider(&e, &self.config).map(|p| (p, e)))
                            .zip(self.config.provider(&ward_ref.provider).cloned().and_then(|e| build_provider(&e, &self.config).map(|p| (p, e))));
                        if let Some(((mentor_p, mentor_entry), (ward_p, ward_entry))) = pair {
                            let mentor_ctx = window_bytes_for(mentor_entry.context_window_bytes(), &mentor_entry.base_url);
                            let (mentor_tools, mentor_prompt) = opaline_core::delegate::assemble_mentor_driver(
                                &tools,
                                mentor_p.clone(),
                                &driver_ref.model,
                                mentor_ctx,
                                ward_p,
                                &ward_ref.model,
                                &ward_ref.provider,
                                host.store.clone(),
                                wiring.engine.clone(),
                                handler_dyn.clone(),
                                workspace_path.clone(),
                                &full_prompt,
                                hooks.clone(),
                                window_bytes_for(ward_entry.context_window_bytes(), &ward_entry.base_url),
                            );
                            tools = mentor_tools;
                            full_prompt = mentor_prompt;
                            driver_provider = mentor_p;
                            driver_model = driver_ref.model.clone();
                            driver_ctx = window_bytes_for(mentor_entry.context_window_bytes(), &mentor_entry.base_url);
                        }
                    } else {
                        let child_tools = tools.clone();
                        tools.push(Arc::new(opaline_core::SubagentTool::new(
                            provider.clone(),
                            child_tools,
                            host.store.clone(),
                            wiring.engine.clone(),
                            handler_dyn.clone(),
                            model.clone(),
                            workspace_path.clone(),
                            full_prompt.clone(),
                            hooks.clone(),
                        ).with_context_window_opt(solo_ctx).with_delegation_budget(opaline_core::config::subagent_budget_from_user_config())));
                    }
                    let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
                    spawn_forwarder(
                        wiring.tokio.handle(),
                        events_rx,
                        wiring.events_tx.clone(),
                        ws_id.clone(),
                        session_id.clone(),
                        wiring.wake.clone(),
                    );
                    let session_for_driver = session_id.clone();
                    // full_prompt is already computed above — the subagent
                    // factory needed it before runtime construction.
                    let events_for_monitor = events_tx.clone();

                    // The spawn fork: duo is two runtimes under one
                    // orchestrator, everything else is the single driver.
                    // Unresolvable duo refs fall THROUGH to the solo build —
                    // a provider removed from config must never brick the
                    // session, it degrades to the topology that works.
                    let duo_build = duo_arrangement.and_then(|(a_ref, b_ref)| {
                        let ea = self.config.provider(&a_ref.provider).cloned();
                        let eb = self.config.provider(&b_ref.provider).cloned();
                        let pa = ea.as_ref().and_then(|e| build_provider(e, &self.config));
                        let pb = eb.as_ref().and_then(|e| build_provider(e, &self.config));
                        let ctx_a = ea.and_then(|e| window_bytes_for(e.context_window_bytes(), &e.base_url));
                        let ctx_b = eb.and_then(|e| window_bytes_for(e.context_window_bytes(), &e.base_url));
                        pa.zip(pb).map(|pair| (a_ref, b_ref, pair, ctx_a, ctx_b))
                    });
                    let (ctrl, driver_handle) = if let Some((a_ref, b_ref, (provider_a, provider_b), ctx_a, ctx_b)) = duo_build {
                        // Per-side assembly: the base toolset cloned for
                        // each, plus propose_done — the consensus flare is
                        // the only duo-specific instrument. Both runtimes
                        // carry their author tag so the shared transcript
                        // attributes honestly, and compaction is OFF: the
                        // shared transcript is one truth, projection
                        // truncation is the orchestrator's job.
                        let duo_section_a = opaline_core::duo::duo_prompt_section(&a_ref.model, &b_ref.model);
                        let duo_section_b = opaline_core::duo::duo_prompt_section(&b_ref.model, &a_ref.model);
                        let prompt_a = format!("{full_prompt}{duo_section_a}");
                        let prompt_b = format!("{full_prompt}{duo_section_b}");
                        let mk_side = |provider: Arc<dyn opaline_providers::Provider>,
                                       model: &str,
                                       author: &'static str,
                                       context_bytes: Option<usize>| {
                            let mut side_tools = tools.clone();
                            side_tools.push(Arc::new(opaline_core::duo::ProposeDoneTool));
                            let runtime = AgentRuntime::new(
                                provider,
                                side_tools,
                                host.store.clone(),
                                wiring.engine.clone(),
                                handler_dyn.clone(),
                                model,
                                workspace_path.clone(),
                            )
                            .with_author(author)
                            .with_auto_compact(false)
                            .with_effort(if effort.is_empty() { None } else { Some(effort.clone()) })
                            .with_hooks(hooks.clone())
                            .with_trusted_output_servers(trusted_out.clone())
                            .with_exfil_context(exfil_ctx.clone())
                            .with_egress_trusted_destinations(egress_trusted.clone())
                            .with_parallel_fanout_opt(parallel_fanout)
                            .with_context_window_opt(context_bytes);
                            opaline_core::duo::DuoSide { runtime: std::sync::Arc::new(runtime), author, label: model.to_string() }
                        };
                        let side_a = mk_side(provider_a, &a_ref.model, "a", ctx_a);
                        let side_b = mk_side(provider_b, &b_ref.model, "b", ctx_b);
                        let max_moves = 60usize; // concurrent: both sides spend from one purse
                        let orchestrator = opaline_core::duo::DuoOrchestrator::new(side_a, side_b, host.store.clone(), max_moves);
                        let sess = session_for_driver.clone();
                        let ev = events_tx.clone();
                        wiring.tokio.block_on(async move { orchestrator.run(sess, prompt_a, prompt_b, ev) })
                    } else {
                        let runtime = Arc::new(
                            AgentRuntime::new(
                                driver_provider,
                                tools,
                                host.store.clone(),
                                wiring.engine.clone(),
                                handler_dyn,
                                driver_model,
                                workspace_path.clone(),
                            )
                            .with_effort(if effort.is_empty() { None } else { Some(effort.clone()) })
                            .with_hooks(hooks)
                            .with_trusted_output_servers(trusted_out.clone())
                            .with_exfil_context(exfil_ctx.clone())
                            .with_egress_trusted_destinations(egress_trusted.clone())
                            .with_parallel_fanout_opt(parallel_fanout)
                            .with_context_window_opt(driver_ctx),
                        );
                        wiring.tokio.block_on(async move { runtime.run(session_for_driver, full_prompt, events_tx).await })
                    };
                    // The final safety net. Panics inside the driver are
                    // already caught at the turn boundary and the supervisor
                    // boundary, and both report through the events channel —
                    // but the supervisor's own glue is the residual risk, and
                    // a JoinHandle nobody awaits is exactly how the unicode
                    // incident stayed invisible. This monitor converts even
                    // that death into a transcript-visible event.
                    wiring.tokio.spawn(async move {
                        if let Err(join) = driver_handle.await {
                            if join.is_panic() {
                                let _ = events_for_monitor.send(opaline_core::RuntimeEvent::Error(format!(
                                    "driver supervisor itself panicked — the session cannot continue, start a new one: {join}"
                                )));
                            }
                        }
                    });
                    control = Some(ctrl);
                }
            }
        }

        }

        if let Some(host) = self.hosts.get_mut(&ws_id) {
            if control.is_some() && host.mcp_pending.as_deref() == Some(session_id.as_str()) {
                host.mcp_pending = None;
                // The deferral's status line is a promise; the build
                // completing is the promise kept — leaving "connecting"
                // up after the driver exists would be a stale lie.
                if self.status_line == "подключаю инструменты…" {
                    self.status_line = "готов".into();
                }
            }
            host.control = control;
            host.active_session = session_id.clone();
            host.turn_active = false;
            host.queued.clear();
        }

        self.session_id = session_id.clone();
        self.selection = selection;
        self.pending_permission = None;
        self.turn_active = false;
        self.usage = Usage::default();
        self.queued.clear();
        // Parked questions for this session resurface immediately.
        let parked = self
            .hosts
            .get_mut(&ws_id)
            .and_then(|h| h.parked_permissions.remove(&session_id))
            .unwrap_or_default();
        if let Some(first) = parked.first() {
            self.pending_permission = Some(first.clone());
        }
        self.rebuild_transcript(&session_id);
        self.refresh_sessions();
    }

    /// The user picked a different provider/model for the current session:
    /// persist it on the row and rebuild the driver. History survives — it
    /// lives in the database, not in the driver.
    pub(crate) fn apply_selection(&mut self, provider_id: String, model: String) {
        if self.session_id.is_empty() || self.active_workspace.is_empty() {
            return;
        }
        let ws_id = self.active_workspace.clone();
        if let Some(host) = self.hosts.get(&ws_id) {
            let sessions = SessionStore::new(host.store.clone());
            let _ = sessions.update_selection(&self.session_id, &provider_id, &model);
        }
        self.selection = Some((provider_id, model));
        let session = self.session_id.clone();
        self.switch_session(session);
    }

    /// Arrangement change: written to the session row (the truth) and
    /// the config (the default for future new sessions), then the driver
    /// rebuilds — the topology is baked into the assembly, not per-call.
    pub(crate) fn apply_arrangement(&mut self, arrangement: opaline_core::orchestra::Arrangement) {
        if self.session_id.is_empty() || self.active_workspace.is_empty() {
            return;
        }
        let ws_id = self.active_workspace.clone();
        if let Some(host) = self.hosts.get(&ws_id) {
            let sessions = SessionStore::new(host.store.clone());
            let _ = sessions.update_arrangement(&self.session_id, &arrangement.to_column());
        }
        // The mode switcher's memory: solo clears the default (absence IS
        // solo), anything else seeds the next new session.
        self.config.arrangement = match &arrangement {
            opaline_core::orchestra::Arrangement::Solo => None,
            other => Some(other.clone()),
        };
        let _ = self.config.save();
        self.arrangement = arrangement;
        let session = self.session_id.clone();
        self.switch_session(session);
    }

    /// Effort change: the driver rebuilds because the wire parameter is
    /// baked into the runtime, not per-call.
    pub(crate) fn apply_effort(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        let session = self.session_id.clone();
        self.switch_session(session);
    }

    /// Rebuilding the transcript from persisted messages is what makes
    /// session switching and crash recovery the same code path.
    fn rebuild_transcript(&mut self, session_id: &str) {
        self.items.clear();
        let ws_id = self.active_workspace.clone();
        let Some(host) = self.hosts.get(&ws_id) else { return };
        let sessions = SessionStore::new(host.store.clone());
        let messages = sessions.load_messages_authored(session_id).unwrap_or_default();
        if messages.is_empty() {
            self.items.push(DisplayItem::System { text: format!("сессия {session_id} — пусто, начните диалог") });
            return;
        }
        // Resolve the raw authorship cells into display labels HERE, at
        // ingestion: "a"/"b" are chairs, the user reads model names. The
        // arrangement in the session row is the mapping's source.
        let arrangement = opaline_core::orchestra::Arrangement::from_column(
            &sessions.arrangement_cell(session_id).ok().flatten().unwrap_or_default(),
        );
        let label_of = |author: &str| -> String {
            match (&arrangement, author) {
                (opaline_core::orchestra::Arrangement::Duo { a, .. }, "a") => a.model.clone(),
                (opaline_core::orchestra::Arrangement::Duo { b, .. }, "b") => b.model.clone(),
                _ => String::new(),
            }
        };
        for (message, author) in &messages {
            crate::transcript::append_historical_authored(&mut self.items, message, &label_of(author));
        }
        // Mentor-mode transcripts: pair every delegate row with its ward
        // segment — the nested block is the only window into the hands.
        let ward_messages = sessions.load_messages(&format!("{session_id}-ward")).unwrap_or_default();
        if !ward_messages.is_empty() {
            crate::transcript::stitch_delegations(&mut self.items, &ward_messages);
        }
        self.items.push(DisplayItem::System { text: "— история восстановлена из базы —".into() });
        // The task list is current state, not history — it re-reads from
        // the store and belongs at the very tail of the transcript.
        self.refresh_todos_item();
        self.scroll_needed = true;
    }

    pub(crate) fn refresh_sessions(&mut self) {
        let ws_id = self.active_workspace.clone();
        if let Some(host) = self.hosts.get_mut(&ws_id) {
            host.sessions = SessionStore::new(host.store.clone()).list_sessions().unwrap_or_default();
            self.sessions = host.sessions.clone();
            if !self.session_id.is_empty() {
                self.spill_stats = opaline_storage::evidence::EvidenceStore::new(host.store.clone())
                    .stats(&self.session_id)
                    .unwrap_or((0, 0));
            }
        }
    }

    /// The control of the active workspace's driver — where the input card
    /// sends. Background workspaces' controls live in their hosts and
    /// answer to nobody's typing.
    pub(crate) fn active_control(&self) -> Option<&ConversationControl> {
        self.hosts.get(&self.active_workspace).and_then(|h| h.control.as_ref())
    }

    /// Create a fleet workspace from the dialog's choices: worktree off a
    /// registered repo, or a chat scratch. Creation is instant per the doc;
    /// provisioning finishes in the background and the row flips to ready.
    pub(crate) fn create_workspace(&mut self, repo_id: &str, name: &str, kind: WorkspaceKind, parent_id: &str) {
        let Some(wiring) = &self.wiring else { return };
        if name.trim().is_empty() {
            self.status_line = "имя workspace пустое".into();
            return;
        }
        // Stacked creation resolves the parent row once, here — the
        // lifecycle validates the same-repo invariant itself.
        let parent = if parent_id.is_empty() {
            None
        } else {
            match wiring.fleet.workspace(parent_id) {
                Ok(Some(p)) => Some(p),
                _ => {
                    self.status_line = "родительский слой не найден".into();
                    return;
                }
            }
        };
        match kind {
            WorkspaceKind::Worktree => {
                let created = match opaline_fleet::lifecycle::create_worktree_workspace(
                    &wiring.fleet,
                    repo_id,
                    name.trim(),
                    &wiring.workspaces_root,
                    parent.as_ref(),
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        self.status_line = format!("не удалось создать: {e:#}");
                        return;
                    }
                };
                let fleet = wiring.fleet.clone();
                let ws_id = created.workspace.id.clone();
                // Provisioning is real git work — background it; the row
                // says `creating` honestly until the flip. A plain thread,
                // not a tokio task: the work is synchronous git CLI calls
                // with nothing to await.
                std::thread::spawn(move || {
                    let _ = opaline_fleet::lifecycle::provision_blocking(&fleet, &ws_id);
                });
                self.refresh_fleet();
                let id = created.workspace.id;
                self.switch_workspace_pending(&id);
            }
            WorkspaceKind::Chat | WorkspaceKind::Local => {
                let root = wiring.workspaces_root.clone();
                let scratch = if kind == WorkspaceKind::Chat {
                    // Same slug discipline as worktree paths (fleet
                    // lifecycle): a name is path DATA, not a path — any
                    // separator or dot in user input collapses to '-'
                    // so `../../x` can never walk out of the chat root.
                    let safe: String = name
                        .trim()
                        .chars()
                        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
                        .collect();
                    let safe = if safe.trim_matches('-').is_empty() { "chat".to_string() } else { safe };
                    let dir = root.join("chat").join(safe);
                    let _ = std::fs::create_dir_all(&dir);
                    dir
                } else {
                    self.launch_dir.clone()
                };
                // Chat workspaces still group under a repo row — the model
                // is uniform; the row is the directory itself.
                let repo_rid = format!("repo-{}", now_id());
                let _ = wiring.fleet.add_repo(&repo_rid, name.trim(), &scratch);
                let ws = Workspace {
                    id: format!("ws-{}", now_id()),
                    repo_id: repo_rid,
                    name: name.trim().to_string(),
                    kind,
                    status: WorkspaceStatus::Ready,
                    path: scratch.display().to_string(),
                    branch: String::new(),
                    auto_branch: false,
                    archived_commit: String::new(),
                    lane: opaline_fleet::Lane::InProgress,
                    pinned: false,
                    unread: false,
                    parent_id: String::new(),
                    port: wiring.fleet.allocate_port().unwrap_or(4100),
                    created_at: opaline_fleet::model::now_millis(),
                    archived_at: 0,
                };
                if let Err(e) = wiring.fleet.insert_workspace(&ws) {
                    self.status_line = format!("не удалось создать: {e:#}");
                    return;
                }
                self.refresh_fleet();
                self.switch_workspace_pending(&ws.id);
            }
        }
    }

    /// Register an existing directory as a chat workspace (studio projects
    /// are exactly this) and return its id.
    pub(crate) fn insert_chat_workspace(&mut self, name: &str, dir: &Path) -> Option<String> {
        let wiring = self.wiring.as_ref()?;
        let repo_rid = format!("repo-{}", now_id());
        let _ = wiring.fleet.add_repo(&repo_rid, name.trim(), dir);
        let ws = Workspace {
            id: format!("ws-{}", now_id()),
            repo_id: repo_rid,
            name: name.trim().to_string(),
            kind: WorkspaceKind::Chat,
            status: WorkspaceStatus::Ready,
            path: dir.display().to_string(),
            branch: String::new(),
            auto_branch: false,
            archived_commit: String::new(),
            lane: opaline_fleet::Lane::InProgress,
            pinned: false,
            unread: false,
            parent_id: String::new(),
            port: wiring.fleet.allocate_port().unwrap_or(4100),
            created_at: opaline_fleet::model::now_millis(),
            archived_at: 0,
        };
        if let Err(e) = wiring.fleet.insert_workspace(&ws) {
            self.status_line = format!("не удалось создать: {e:#}");
            return None;
        }
        self.refresh_fleet();
        Some(ws.id)
    }

    pub(crate) fn switch_workspace_now(&mut self, workspace_id: &str) {
        self.switch_workspace_pending(workspace_id);
    }

    /// Switch after creation: the row may still say `creating` — opening
    /// the host waits for readiness in the background of the user's
    /// attention rather than blocking the click.
    fn switch_workspace_pending(&mut self, workspace_id: &str) {
        // Give synchronous tests and fast machines the immediate path:
        // worktree provisioning is often done in milliseconds.
        for _ in 0..100 {
            let ready = self
                .fleet_workspaces
                .iter()
                .find(|w| w.id == workspace_id)
                .map(|w| w.status)
                == Some(WorkspaceStatus::Ready);
            if ready {
                break;
            }
            self.refresh_fleet();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.refresh_fleet();
        self.switch_workspace(workspace_id);
    }
}

impl OpalineApp {
    /// The contract environment a workspace's scripts run with (§2.3).
    pub(crate) fn script_env_for(&self, workspace_id: &str) -> std::collections::HashMap<String, String> {
        let Some(workspace) = self.fleet_workspaces.iter().find(|w| w.id == workspace_id) else {
            return Default::default();
        };
        let repo = self.fleet_repos.iter().find(|r| r.id == workspace.repo_id);
        opaline_fleet::scripts::script_env(
            std::path::Path::new(&workspace.path),
            &workspace.name,
            repo.map(|r| std::path::Path::new(&r.path)).unwrap_or_else(|| std::path::Path::new(&workspace.path)),
            repo.map(|r| r.default_branch.as_str()).unwrap_or("main"),
            workspace.port,
        )
    }

    /// Start a run action in a workspace — process reality lives in the
    /// host's RunTable, the sidebar glow reads it from there.
    pub(crate) fn run_action_start(&mut self, workspace_id: &str, action_name: &str) {
        let env = self.script_env_for(workspace_id);
        let Some(host) = self.hosts.get_mut(workspace_id) else { return };
        let Some(action) = host
            .project_config
            .scripts
            .run
            .iter()
            .find(|a| a.name == action_name)
            .cloned()
        else {
            return;
        };
        let path = self
            .fleet_workspaces
            .iter()
            .find(|w| w.id == workspace_id)
            .map(|w| std::path::PathBuf::from(&w.path));
        let Some(path) = path else { return };
        match host.run_table.start(&action, &path, env) {
            Ok(_instance_key) => {
                host.terminal_focus = Some(action_name.to_string());
                host.terminal_open = true;
            }
            Err(e) => {
                if workspace_id == self.active_workspace {
                    self.items.push(crate::transcript::DisplayItem::System {
                        text: format!("run: {e:#}"),
                    });
                    self.scroll_needed = true;
                }
            }
        }
    }

    pub(crate) fn run_action_stop(&mut self, workspace_id: &str, action_name: &str) {
        if let Some(host) = self.hosts.get_mut(workspace_id) {
            // The UI row is name-keyed: Stop means the script, all of
            // its parallel instances included.
            host.run_table.stop_named(action_name);
        }
    }

    /// Ask for a ship-state refresh of the given workspace when stale.
    /// The actual work — git subprocesses, forge HTTP — runs on tokio
    /// tasks; the frame loop only ever reads the cached row.
    pub(crate) fn maybe_refresh_ship(&mut self, workspace_id: &str, force: bool) {
        let now = opaline_fleet::model::now_millis();
        let stale = self
            .hosts
            .get(workspace_id)
            .map(|h| now - h.ship_fetched > 4000)
            .unwrap_or(false);
        if !force && !stale {
            return;
        }
        let Some(host) = self.hosts.get_mut(workspace_id) else { return };
        if host.ship_busy {
            return;
        }
        host.ship_busy = true;
        let Some(workspace) = self.fleet_workspaces.iter().find(|w| w.id == workspace_id).cloned() else {
            return;
        };
        if workspace.kind == opaline_fleet::WorkspaceKind::Chat {
            // Shipping is meaningless without git — say so once, cheaply.
            if let Some(host) = self.hosts.get_mut(workspace_id) {
                host.ship = Some(opaline_fleet::ship::ShipState::default());
                host.ship_busy = false;
                host.ship_fetched = now;
            }
            return;
        }
        let Some(wiring) = &self.wiring else { return };
        let repo = wiring.fleet.repo(&workspace.repo_id).ok().flatten();
        // The stack-aware comparison ref, computed on the caller's thread:
        // a child layer diffs against its parent's branch — never origin's
        // stale copy, never the repo default (§2.5's one rule).
        let base = opaline_fleet::stack::comparison_ref(&wiring.fleet, &workspace)
            .unwrap_or_else(|_| repo.as_ref().map(|r| r.default_branch.clone()).unwrap_or_else(|| "main".into()));
        let sink = wiring.events_tx.clone();
        let wake = wiring.wake.clone();
        let path = std::path::PathBuf::from(&workspace.path);
        let ws_id = workspace_id.to_string();
        wiring.tokio.spawn(async move {
            let path2 = path.clone();
            let mut state = tokio::task::spawn_blocking(move || {
                opaline_fleet::ship::inspect_local(&path2, &base)
            })
            .await
            .unwrap_or_default();
            state.shippable = true;
            // PR half — network, best-effort, absence degrades honestly.
            if let Some(repo) = &repo {
                if let Some(forge) = opaline_fleet::forge::forge_for(repo) {
                    let branch = workspace.branch.clone();
                    if let Ok(Some(pr)) = forge.find_pr(&branch).await {
                        state.pr = Some(pr);
                    }
                }
            }
            let _ = sink.send(crate::bridge::GuiEvent::Ship {
                workspace: ws_id,
                state: Box::new(state),
            });
            wake();
        });
    }

    /// Execute the inspector's suggested action. Agent-dispatched actions
    /// become queue-mode inputs of the workspace session — visible,
    /// steerable, serialized with the user's own work. Direct actions run
    /// on background tasks and report through the event channel.
    pub(crate) fn ship_dispatch(&mut self, workspace_id: &str, action: opaline_fleet::ship::ShipAction) {
        use opaline_fleet::ship::ShipAction as A;
        let Some(workspace) = self.fleet_workspaces.iter().find(|w| w.id == workspace_id).cloned() else {
            return;
        };
        let branch = workspace.branch.clone();
        // Stack-aware base for the prompt templates — a child's PR targets
        // the parent's branch, or the stack silently publishes wrong.
        let base = self
            .wiring
            .as_ref()
            .and_then(|w| opaline_fleet::stack::base_branch_for(&w.fleet, &workspace).ok())
            .unwrap_or_else(|| "main".into());

        if action.agent_dispatched() {
            let prompt = match action {
                A::CommitPush => opaline_fleet::ship::commit_push_prompt(&branch),
                A::CreatePr => opaline_fleet::ship::create_pr_prompt(&base, &branch),
                A::ResolveConflicts => opaline_fleet::ship::resolve_conflicts_prompt(&base),
                A::FixCi => {
                    let url = self
                        .hosts
                        .get(workspace_id)
                        .and_then(|h| h.ship.as_ref())
                        .and_then(|s| s.pr.as_ref())
                        .map(|p| p.url.clone())
                        .unwrap_or_default();
                    opaline_fleet::ship::fix_ci_prompt(&url)
                }
                _ => unreachable!("covered above"),
            };
            // The dispatch is only meaningful when the user can see it —
            // switching to the workspace IS the doc's "visible as any
            // session". Queue mode: never hijack a running turn.
            if workspace_id != self.active_workspace {
                self.switch_workspace(workspace_id);
            }
            if let Some(control) = self.active_control().cloned() {
                let _ = control.inbox.send(opaline_core::UserInput {
                    text: prompt,
                    images: vec![],
                    mode: opaline_core::InputMode::Queue,
                });
                self.items.push(crate::transcript::DisplayItem::System {
                    text: format!("ship: {} — отправлено в сессию", action.label()),
                });
                self.scroll_needed = true;
            } else {
                self.items.push(crate::transcript::DisplayItem::System {
                    text: "ship: нет драйвера — настройте провайдера".into(),
                });
            }
            return;
        }

        // Direct actions.
        match action {
            A::PullLatest => {
                let Some(wiring) = &self.wiring else { return };
                // The stack-aware comparison ref — the local parent branch
                // for children. Prepending origin/ here was correct only
                // for roots and silently broke every stacked pull.
                let merge_ref = opaline_fleet::stack::comparison_ref(&wiring.fleet, &workspace)
                    .unwrap_or_else(|_| format!("origin/{base}"));
                let sink = wiring.events_tx.clone();
                let wake = wiring.wake.clone();
                let path = std::path::PathBuf::from(&workspace.path);
                let ws_id = workspace_id.to_string();
                wiring.tokio.spawn(async move {
                    let outcome = tokio::task::spawn_blocking(move || {
                        opaline_fleet::ship::pull_latest(&path, &merge_ref)
                            .map_err(|e| format!("{e:#}"))
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("task: {e}")));
                    let _ = sink.send(crate::bridge::GuiEvent::ShipActionDone {
                        workspace: ws_id,
                        outcome,
                    });
                    wake();
                });
            }
            A::Merge => {
                let Some(wiring) = &self.wiring else { return };
                let repo = self.fleet_repos.iter().find(|r| r.id == workspace.repo_id).cloned();
                let Some(repo) = repo else { return };
                let pr = self
                    .hosts
                    .get(workspace_id)
                    .and_then(|h| h.ship.as_ref())
                    .and_then(|s| s.pr.as_ref())
                    .cloned();
                let Some(pr) = pr else { return };
                let fleet = wiring.fleet.clone();
                let sink = wiring.events_tx.clone();
                let wake = wiring.wake.clone();
                let ws_id = workspace_id.to_string();
                let ws_inner = workspace.clone();
                wiring.tokio.spawn(async move {
                    let outcome = match opaline_fleet::forge::forge_for(&repo) {
                        Some(forge) => {
                            // The retry loop the CLI carries: GitHub computes
                            // mergeability asynchronously, a fresh push makes
                            // the first attempt hit a stale negative.
                            let mut result = Err("unreachable".to_string());
                            for attempt in 0..5 {
                                match forge.merge_pr(pr.number, "").await {
                                    Ok(()) => {
                                        result = Ok(());
                                        break;
                                    }
                                    Err(e) => {
                                        result = Err(format!("{e:#}"));
                                        if attempt < 4 {
                                            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                                        }
                                    }
                                }
                            }
                            if result.is_ok() {
                                // The full merge semantics the CLI owns:
                                // stack collapse for the children, then
                                // auto-archive — the GUI is not a lesser
                                // merge path, it is the same one.
                                let _ = opaline_fleet::stack::retarget_children_after_merge(
                                    &fleet, &ws_inner, &pr.base_branch, forge.as_ref(),
                                )
                                .await;
                                let _ = opaline_fleet::lifecycle::archive_after_merge_if_enabled(&fleet, &ws_inner.id);
                            }
                            result
                        }
                        None => Err("no forge/token for this repo".into()),
                    };
                    let _ = sink.send(crate::bridge::GuiEvent::ShipActionDone {
                        workspace: ws_id,
                        outcome,
                    });
                    wake();
                });
            }
            A::OpenPr => {
                if let Some(url) = self
                    .hosts
                    .get(workspace_id)
                    .and_then(|h| h.ship.as_ref())
                    .and_then(|s| s.pr.as_ref())
                    .map(|p| p.url.clone())
                {
                    open_in_browser(&url);
                }
            }
            _ => {}
        }
    }
}

/// The driver-construction context window: explicit user configuration
/// always wins; otherwise ask the server itself — llama.cpp-compatible
/// servers publish their real slot context at GET /props, and compacting
/// against the truth beats the 32k default guess that small local servers
/// overflow straight through. Blocking and tiny by design: connection
/// refusal is instant, the two-second budget only ever fires on a
/// blackholed server, and session start already pays this cost class for
/// the MCP mount. Any failure shape is simply None — the runtime default
/// is the fallback, never the crash.
fn window_bytes_for(configured: Option<usize>, base_url: &str) -> Option<usize> {
    if configured.is_some() {
        return configured;
    }
    let parsed = ureq::http::Uri::try_from(base_url).ok()?;
    let host = parsed.host()?;
    let origin = format!(
        "{}://{}{}",
        parsed.scheme_str().unwrap_or("http"),
        host,
        parsed.port_u16().map(|p| format!(":{p}")).unwrap_or_default()
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(2)))
        .build()
        .into();
    let body: serde_json::Value = agent
        .get(&format!("{origin}/props"))
        .call()
        .ok()?
        .into_body()
        .read_json()
        .ok()?;
    let n_ctx = body
        .get("default_generation_settings")
        .and_then(|d| d.get("n_ctx"))
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)?;
    Some((n_ctx as usize) * 4)
}

pub(crate) fn open_in_browser(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// Build the live provider for a config entry through the registry's wire
/// names. Returns None when the entry lacks what its wire needs.
/// Build one provider entry, applying its own text_tools fallback.
fn build_one(entry: &ProviderEntry) -> Option<Arc<dyn opaline_providers::Provider>> {
    let p = opaline_providers::registry::build(
        crate::settings::kind_wire_name(entry.kind),
        &entry.base_url,
        entry.api_key.as_deref(),
    )?;
    Some(if entry.text_tools {
        opaline_providers::text_tools::TextToolsFallback::wrap(p)
    } else {
        p
    })
}

/// Build the session provider: the entry itself, plus its failover chain
/// when one is configured (O4-04). The primary link inherits the session's
/// model — it belongs to this provider; every fallback link carries its
/// own configured model because ids are provider-specific. Resolution is
/// defensive by contract: a cycle or a dangling id degrades to fewer
/// links with a visible warning, never bricks the primary.
pub(crate) fn build_provider(entry: &ProviderEntry, config: &opaline_core::config::OpalineConfig) -> Option<Arc<dyn opaline_providers::Provider>> {
    let primary = build_one(entry)?;
    if entry.fallbacks.is_empty() {
        return Some(primary);
    }
    let mut links = vec![opaline_providers::Link {
        provider: Box::new(OpArc(primary)) as Box<dyn opaline_providers::Provider>,
        model: String::new(), // inherit the session's model
    }];
    // Cycle guard: the visited set carries provider ids, and the primary
    // itself is already visited — a fallback pointing back at it must not
    // loop the chain.
    let mut visited: Vec<&str> = vec![entry.id.as_str()];
    for fb in &entry.fallbacks {
        if visited.contains(&fb.provider.as_str()) {
            eprintln!("[failover] cycle through '{}' skipped — chains never loop", fb.provider);
            continue;
        }
        visited.push(fb.provider.as_str());
        let Some(fb_entry) = config.provider(&fb.provider) else {
            eprintln!("[failover] fallback provider '{}' not in config — link skipped", fb.provider);
            continue;
        };
        let Some(p) = build_one(fb_entry) else {
            eprintln!("[failover] fallback provider '{}' failed to build — link skipped", fb.provider);
            continue;
        };
        links.push(opaline_providers::Link {
            provider: Box::new(OpArc(p)) as Box<dyn opaline_providers::Provider>,
            model: fb.model.clone(),
        });
    }
    if links.len() == 1 {
        // Every fallback degraded away — the honest remainder is the
        // primary alone, not a one-link chain pretending to be more.
        let only = links.pop().expect("one link").provider;
        return Some(Arc::new(BoxOnly(only)));
    }
    let failover = opaline_providers::Failover::new(links).ok()?;
    Some(Arc::new(failover))
}

/// Adapter: Failover links own Box<dyn Provider>, the factory produces
/// Arc — the box delegates rather than rebuilding.
struct OpArc(Arc<dyn opaline_providers::Provider>);

#[async_trait::async_trait]
impl opaline_providers::Provider for OpArc {
    async fn stream_completion(&self, req: opaline_providers::CompletionRequest) -> anyhow::Result<opaline_providers::EventStream> {
        self.0.stream_completion(req).await
    }
    fn name(&self) -> &str {
        self.0.name()
    }
}

/// Adapter back: a single remaining box rewrapped as Arc for the uniform
/// return type.
struct BoxOnly(Box<dyn opaline_providers::Provider>);

#[async_trait::async_trait]
impl opaline_providers::Provider for BoxOnly {
    async fn stream_completion(&self, req: opaline_providers::CompletionRequest) -> anyhow::Result<opaline_providers::EventStream> {
        self.0.stream_completion(req).await
    }
    fn name(&self) -> &str {
        self.0.name()
    }
}
