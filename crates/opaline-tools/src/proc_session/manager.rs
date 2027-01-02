//! The process-session registry (O8-08). One `ProcessSessionManager` per
//! agent runtime — deliberately NOT a process-global singleton, because
//! sessions belong to a workspace lifecycle: when the runtime dies, every
//! process it started must die with it, and a global registry is exactly
//! how orphaned dev servers holding `target/debug` locks happen.
//!
//! Ownership and isolation rules, all structural:
//! - keys are `(owner_session_id, handle)`; every operation re-checks the
//!   caller's session id, and a foreign handle is indistinguishable from
//!   a nonexistent one (the O2-06 fetch isolation principle);
//! - handles are `proc_<8 hex>` from a per-manager random salt plus an
//!   atomic counter — never a guessable bare ordinal;
//! - every child is assigned to the process-wide kill job (Windows) /
//!   process group (unix) at spawn, and close/shutdown paths kill the
//!   whole TREE, because grandchildren are the orphan vector;
//! - exited sessions keep their scrollback — "exited is not the end"
//!   (the hv invariant): the exit code and the final output are exactly
//!   what a model debugging a dead server needs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use super::ring::RingBuffer;

/// Hard ceilings regardless of configuration — the configurability is for
/// tightening, never for building a forever-process.
pub const MAX_WALL_CEILING: Duration = Duration::from_secs(4 * 3600);
pub const DEFAULT_WALL_PIPE: Duration = Duration::from_secs(2 * 3600);
pub const DEFAULT_WALL_PTY: Duration = Duration::from_secs(30 * 60);
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub const DEFAULT_RING_CAP: usize = 256 * 1024;
/// After `terminal_close`, the record stays readable this long for one
/// final look at the scrollback — then it is gone and the handle is
/// honestly unknown again.
pub const CLOSED_RETENTION: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy)]
pub struct ManagerConfig {
    pub ring_cap_bytes: usize,
    pub default_wall_pipe: Duration,
    pub default_wall_pty: Duration,
    pub default_idle_timeout: Duration,
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            ring_cap_bytes: DEFAULT_RING_CAP,
            default_wall_pipe: DEFAULT_WALL_PIPE,
            default_wall_pty: DEFAULT_WALL_PTY,
            default_idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

/// `terminal.*` in `~/.opaline/config.json` — the spec's configurability
/// hook. Parsing is forgiving per-key but the ceilings are not: a wall
/// clock above the hard ceiling clamps down, never up.
pub fn manager_config_from_user() -> ManagerConfig {
    let mut cfg = ManagerConfig::default();
    let Some(text) = std::fs::read_to_string(
        crate::sandbox_policy::config_dir().join("config.json"),
    ).ok() else {
        return cfg;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return cfg;
    };
    let Some(term) = json.get("terminal") else {
        return cfg;
    };
    if let Some(kb) = term.get("ring_cap_kb").and_then(serde_json::Value::as_u64) {
        cfg.ring_cap_bytes = (kb as usize * 1024).clamp(4096, 4 * 1024 * 1024);
    }
    if let Some(secs) = term.get("max_wall_secs").and_then(serde_json::Value::as_u64) {
        let wall = Duration::from_secs(secs.max(60)).min(MAX_WALL_CEILING);
        cfg.default_wall_pipe = wall;
        cfg.default_wall_pty = wall.min(Duration::from_secs(3600));
    }
    if let Some(secs) = term.get("idle_timeout_secs").and_then(serde_json::Value::as_u64) {
        cfg.default_idle_timeout = Duration::from_secs(secs.max(60)).min(MAX_WALL_CEILING);
    }
    cfg
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// `shell` with `background: true` — plain pipes, no terminal. A
    /// compiler behind a pipe knows it is not a TTY and stays parseable.
    PipeBackground,
    /// `terminal_open` — a real pseudo-terminal for interactive programs.
    PtyInteractive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Running,
    Exited(i32),
    /// Killed via terminal_close or session shutdown while still running.
    Killed,
    /// Wall-clock ceiling hit — the watchdog ended it.
    TimedOut,
    /// The model stopped reading; a forgotten dev server does not get to
    /// live forever in a cloud session.
    IdleTimeout,
}

impl SessionState {
    pub fn label(self) -> &'static str {
        match self {
            SessionState::Running => "running",
            SessionState::Exited(_) => "exited",
            SessionState::Killed => "killed",
            SessionState::TimedOut => "timed-out",
            SessionState::IdleTimeout => "idle-closed",
        }
    }
}

pub struct SessionEntry {
    pub handle: String,
    pub owner_session_id: String,
    /// Display form of the command — for shell-built pipe sessions this
    /// is the original command line; for PTY the tokenized argv joined.
    pub display_command: String,
    pub cwd: PathBuf,
    pub kind: SessionKind,
    pub pid: u32,
    pub state: Mutex<SessionState>,
    pub ring: Mutex<RingBuffer>,
    pub created_at: std::time::SystemTime,
    pub started: Instant,
    /// Last time the model read this session — idle accounting is against
    /// ATTENTION, not output volume: a chatty server the model watches is
    /// alive, a silent one it forgot is not.
    pub last_read: Mutex<Instant>,
    pub max_wall: Duration,
    pub idle_timeout: Duration,
    pub exited_at: Mutex<Option<Instant>>,
    /// `terminal_close` was issued: no new input, retention clock runs.
    pub closed: AtomicBool,
    pub closed_at: Mutex<Option<Instant>>,
    /// PTY input side — present only for interactive sessions. Pipe
    /// sessions have their stdin at NUL structurally.
    pub pty_writer: Mutex<Option<Box<dyn std::io::Write + Send>>>,
    /// The PTY master end — held purely so the terminal outlives the
    /// spawn; dropping it here (close/shutdown) is what closes the
    /// terminal underneath an interactive child. Always None for pipes.
    pub pty_master: Mutex<Option<Box<dyn portable_pty::MasterPty + Send>>>,
}

impl SessionEntry {
    fn lock<'a, T>(m: &'a Mutex<T>) -> MutexGuard<'a, T> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The crate-internal guard accessor — reader/waiter threads in the
    /// pty module need the same poison-tolerant locking without
    /// duplicating the justification for it.
    pub(crate) fn lock_pub<'a, T>(m: &'a Mutex<T>) -> MutexGuard<'a, T> {
        Self::lock(m)
    }

    pub fn state_now(&self) -> SessionState {
        *Self::lock(&self.state)
    }

    /// State transitions are monotone in honesty: once a terminal state
    /// with a reason exists, a late waiter resolving does not overwrite
    /// the reason with a bare exit status. `Exited` only wins from
    /// `Running`; nothing overwrites Killed/TimedOut/IdleTimeout.
    pub fn transition_exited(&self, code: i32) {
        let mut st = Self::lock(&self.state);
        if *st == SessionState::Running {
            *st = SessionState::Exited(code);
            *Self::lock(&self.exited_at) = Some(Instant::now());
        }
    }

    pub fn mark_terminated(&self, reason: SessionState) {
        debug_assert!(reason != SessionState::Running && !matches!(reason, SessionState::Exited(_)));
        let mut st = Self::lock(&self.state);
        match *st {
            SessionState::Running => {
                *st = reason;
                *Self::lock(&self.exited_at) = Some(Instant::now());
            }
            // Already terminal — the first honest reason stands.
            _ => {}
        }
    }
}

/// What `read` returns — raw window metadata plus the rendered body. The
/// header line format is the spec's own: one line of exact positions so
/// the model never has to guess what it is looking at.
#[derive(Debug)]
pub struct ReadResult {
    pub header: String,
    pub body: Vec<u8>,
    pub start: u64,
    pub end: u64,
    pub total: u64,
    pub dropped: u64,
    pub missed_from_offset: bool,
    pub state: SessionState,
}

pub struct ProcessSessionManager {
    sessions: Mutex<HashMap<(String, String), Arc<SessionEntry>>>,
    config: ManagerConfig,
    counter: AtomicU64,
    salt: u32,
    /// The watchdog is a single lightweight tokio task for the whole
    /// manager — never one thread per session. It holds only a Weak back
    /// to the manager so it cannot keep the registry alive past the
    /// runtime, and exits on its own within a tick of the last reference
    /// dying.
    watchdog_started: AtomicBool,
}

impl ProcessSessionManager {
    pub fn new(config: ManagerConfig) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(HashMap::new()),
            config,
            counter: AtomicU64::new(0),
            // Unpredictability here is isolation, not cryptography: a
            // handle another session cannot guess in passing. Time+pid
            // mixing is plenty against accidental or casual collision.
            salt: {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0);
                nanos ^ std::process::id().rotate_left(16) ^ 0x9e37_79b9
            },
            watchdog_started: AtomicBool::new(false),
        })
    }

    fn lock<'a, T>(m: &'a Mutex<T>) -> MutexGuard<'a, T> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// One-off contexts — path-validation drivers, unit tests — that
    /// never drive terminal tools. A detached registry is correct there
    /// precisely because nothing can ever look inside it; anywhere a
    /// terminal session must outlive one tool call, the SHARED runtime
    /// registry is the only right answer.
    pub fn detached() -> std::sync::Arc<Self> {
        Self::new(ManagerConfig::default())
    }

    fn next_handle(&self) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed) as u32;
        format!("proc_{:08x}", self.salt.wrapping_add(n.wrapping_mul(0x9e37_79b9)))
    }

    /// Crate-internal access for the input path — same isolation rules.
    pub(crate) fn lookup_pub(&self, owner_session_id: &str, handle: &str) -> Option<Arc<SessionEntry>> {
        self.lookup(owner_session_id, handle)
    }

    /// Owner-checked lookup — the one primitive every public operation
    /// goes through. Foreign and nonexistent are the same answer.
    fn lookup(&self, owner_session_id: &str, handle: &str) -> Option<Arc<SessionEntry>> {
        Self::lock(&self.sessions)
            .get(&(owner_session_id.to_string(), handle.to_string()))
            .cloned()
    }

    fn insert(&self, entry: Arc<SessionEntry>) {
        Self::lock(&self.sessions).insert(
            (entry.owner_session_id.clone(), entry.handle.clone()),
            entry,
        );
    }

    pub fn config(&self) -> ManagerConfig {
        self.config
    }

    /// The watchdog — started lazily on the first spawn, inside whatever
    /// tokio runtime the tool call is already executing in. One-second
    /// ticks are cheap enough that the scan is trivially simple.
    fn ensure_watchdog(self: &Arc<Self>) {
        if self.watchdog_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                let Some(manager) = weak.upgrade() else {
                    return;
                };
                manager.watchdog_scan();
            }
        });
    }

    fn watchdog_scan(&self) {
        let entries: Vec<Arc<SessionEntry>> =
            Self::lock(&self.sessions).values().cloned().collect();
        let mut reaped = Vec::new();
        for entry in &entries {
            match entry.state_now() {
                SessionState::Running => {
                    let wall_expired = entry.started.elapsed() > entry.max_wall;
                    let idle_expired =
                        SessionEntry::lock(&entry.last_read).elapsed() > entry.idle_timeout;
                    if wall_expired || idle_expired {
                        let reason = if wall_expired {
                            SessionState::TimedOut
                        } else {
                            SessionState::IdleTimeout
                        };
                        entry.mark_terminated(reason);
                        kill_entry_tree(entry);
                    }
                }
                _ => {
                    // Retention reap: closed records outlive their
                    // usefulness after CLOSED_RETENTION; exited-but-open
                    // records stay until session shutdown — their
                    // scrollback is exactly what debugging needs and the
                    // ring caps the memory cost structurally.
                    if entry.closed.load(Ordering::SeqCst) {
                        let expired = SessionEntry::lock(&entry.closed_at)
                            .map(|t| t.elapsed() > CLOSED_RETENTION)
                            .unwrap_or(false);
                        if expired {
                            reaped.push((entry.owner_session_id.clone(), entry.handle.clone()));
                        }
                    }
                }
            }
        }
        if !reaped.is_empty() {
            let mut sessions = Self::lock(&self.sessions);
            for key in reaped {
                sessions.remove(&key);
            }
        }
    }

    /// Register a freshly spawned child as a pipe-background session and
    /// start the reader/waiter machinery. The command arrives fully
    /// built by the caller (shell.rs owns shell selection) — the manager
    /// owns everything after the spawn decision: stdin is forced to null
    /// HERE rather than trusted to the caller, because a pipe-background
    /// process waiting on keyboard input is a hang nobody can see.
    pub fn spawn_pipe(
        self: &Arc<Self>,
        owner_session_id: &str,
        display_command: String,
        mut command: tokio::process::Command,
        cwd: PathBuf,
        max_wall: Option<Duration>,
    ) -> std::io::Result<Arc<SessionEntry>> {
        command.stdin(std::process::Stdio::null());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        command.kill_on_drop(true);
        // On unix the process-group discipline is opt-in per spawn — the
        // negative-pid kill in the close path reaches the tree only when
        // the child heads its own group.
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn()?;
        let pid = child.id().unwrap_or(0);
        crate::process_tree::assign_to_kill_job(pid);

        let entry = Arc::new(SessionEntry {
            handle: self.next_handle(),
            owner_session_id: owner_session_id.to_string(),
            display_command,
            cwd,
            kind: SessionKind::PipeBackground,
            pid,
            state: Mutex::new(SessionState::Running),
            ring: Mutex::new(RingBuffer::new(self.config.ring_cap_bytes)),
            created_at: std::time::SystemTime::now(),
            started: Instant::now(),
            last_read: Mutex::new(Instant::now()),
            max_wall: max_wall.unwrap_or(self.config.default_wall_pipe).min(MAX_WALL_CEILING),
            idle_timeout: self.config.default_idle_timeout,
            exited_at: Mutex::new(None),
            closed: AtomicBool::new(false),
            closed_at: Mutex::new(None),
            pty_writer: Mutex::new(None),
            pty_master: Mutex::new(None),
        });

        if let Some(stdout) = child.stdout.take() {
            spawn_pipe_reader(stdout, entry.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_pipe_reader(stderr, entry.clone());
        }
        spawn_waiter(child, entry.clone());

        self.insert(entry.clone());
        self.ensure_watchdog();
        Ok(entry)
    }

    /// Register a PTY session whose pieces were spawned through
    /// portable-pty (slice 4 lives in `pty.rs` — the manager only needs
    /// the pieces to be kind-agnostic here).
    pub fn register_pty(
        self: &Arc<Self>,
        owner_session_id: &str,
        display_command: String,
        cwd: PathBuf,
        pid: u32,
        writer: Box<dyn std::io::Write + Send>,
        max_wall: Option<Duration>,
        idle_timeout: Option<Duration>,
    ) -> Arc<SessionEntry> {
        let entry = Arc::new(SessionEntry {
            handle: self.next_handle(),
            owner_session_id: owner_session_id.to_string(),
            display_command,
            cwd,
            kind: SessionKind::PtyInteractive,
            pid,
            state: Mutex::new(SessionState::Running),
            ring: Mutex::new(RingBuffer::new(self.config.ring_cap_bytes)),
            created_at: std::time::SystemTime::now(),
            started: Instant::now(),
            last_read: Mutex::new(Instant::now()),
            max_wall: max_wall.unwrap_or(self.config.default_wall_pty).min(MAX_WALL_CEILING),
            idle_timeout: idle_timeout.unwrap_or(self.config.default_idle_timeout),
            exited_at: Mutex::new(None),
            closed: AtomicBool::new(false),
            closed_at: Mutex::new(None),
            pty_writer: Mutex::new(Some(writer)),
            pty_master: Mutex::new(None),
        });
        self.insert(entry.clone());
        self.ensure_watchdog();
        entry
    }

    /// Read with owner isolation. `from_offset` absent means the tail —
    /// the "what is at the end of the log" default that is right for
    /// polling; present means an absolute position for forward paging.
    pub fn read(
        &self,
        owner_session_id: &str,
        handle: &str,
        from_offset: Option<u64>,
        max_bytes: u32,
        strip_ansi: bool,
    ) -> Option<ReadResult> {
        let entry = self.lookup(owner_session_id, handle)?;
        // Reading IS the attention signal the idle clock measures.
        *SessionEntry::lock(&entry.last_read) = Instant::now();

        let max_bytes = max_bytes.clamp(1, 32768) as usize;
        let (window, lookback, total, dropped) = {
            let ring = SessionEntry::lock(&entry.ring);
            let total = ring.total_written();
            let (start, end) = match from_offset {
                None => {
                    let end = total;
                    let start = end.saturating_sub(max_bytes as u64).max(ring.earliest_offset());
                    (start, end)
                }
                Some(o) => (o, o.saturating_add(max_bytes as u64)),
            };
            let window = ring.read_range(start, end);
            let lookback = ring.lookback(window.start, 64);
            (window, lookback, total, ring.dropped_bytes())
        };

        let state = entry.state_now();
        let body = if strip_ansi {
            super::ansi::strip_ansi_window(&window.bytes, &lookback)
        } else {
            window.bytes.clone()
        };
        let state_label = match state {
            SessionState::Exited(code) => format!("exited(code={code})"),
            other => other.label().to_string(),
        };
        let missed_note = if window.missed_from_offset {
            format!(
                " | requested offset {} evicted by retention, showing from {}",
                from_offset.unwrap_or(0),
                window.start
            )
        } else {
            String::new()
        };
        let header = format!(
            "[{} bytes {}..{} of {} | dropped={} | {}]{}",
            entry.handle, window.start, window.end, total, dropped, state_label, missed_note
        );
        Some(ReadResult {
            header,
            body,
            start: window.start,
            end: window.end,
            total,
            dropped,
            missed_from_offset: window.missed_from_offset,
            state,
        })
    }

    /// List only the caller's own sessions — cross-session visibility is
    /// information disclosure even when it is not control.
    pub fn list(&self, owner_session_id: &str) -> Vec<Arc<SessionEntry>> {
        Self::lock(&self.sessions)
            .values()
            .filter(|e| e.owner_session_id == owner_session_id)
            .cloned()
            .collect()
    }

    /// terminal_close: kill the tree if still running, close the input
    /// side, mark the record for its final-read retention. Returns false
    /// for unknown/foreign handles — indistinguishable, by design.
    pub fn close(&self, owner_session_id: &str, handle: &str) -> bool {
        let Some(entry) = self.lookup(owner_session_id, handle) else {
            return false;
        };
        if entry.state_now() == SessionState::Running {
            entry.mark_terminated(SessionState::Killed);
            kill_entry_tree(&entry);
        }
        // Closing the writer is how interactive programs that read stdin
        // learn it is over — and dropping the box is immediate.
        *SessionEntry::lock(&entry.pty_writer) = None;
        entry.closed.store(true, Ordering::SeqCst);
        if SessionEntry::lock(&entry.closed_at).is_none() {
            *SessionEntry::lock(&entry.closed_at) = Some(Instant::now());
        }
        true
    }

    /// Lifecycle boundary: everything this session owned dies. Called
    /// when the workspace tab closes, the session ends, the runtime
    /// shuts down — the anti-orphan discipline the spec exists for.
    pub fn shutdown_session(&self, owner_session_id: &str) {
        let entries: Vec<Arc<SessionEntry>> = Self::lock(&self.sessions)
            .values()
            .filter(|e| e.owner_session_id == owner_session_id)
            .cloned()
            .collect();
        for entry in entries {
            if entry.state_now() == SessionState::Running {
                entry.mark_terminated(SessionState::Killed);
                kill_entry_tree(&entry);
            }
            entry.closed.store(true, Ordering::SeqCst);
        }
    }

    /// Live-process count for one owner — the meter line's raw material.
    pub fn running_count(&self, owner_session_id: &str) -> usize {
        self.list(owner_session_id)
            .iter()
            .filter(|e| e.state_now() == SessionState::Running)
            .count()
    }
}

/// The last-reference discipline: runtime dropped, every tree dies. The
/// kill-job backstop covers the crash case; this covers the orderly one
/// — a dev server must not survive the agent that started it merely
/// because shutdown was polite.
impl Drop for ProcessSessionManager {
    fn drop(&mut self) {
        let sessions = std::mem::take(self.sessions.get_mut().unwrap_or_else(|p| p.into_inner()));
        for entry in sessions.values() {
            if entry.state_now() == SessionState::Running {
                entry.mark_terminated(SessionState::Killed);
                kill_entry_tree(entry);
            }
        }
    }
}

/// Kill the whole tree of one entry — shared by close, watchdog and
/// shutdown paths so no path can accidentally invent a weaker version.
pub fn kill_entry_tree(entry: &SessionEntry) {
    crate::process_tree::kill_process_tree(entry.pid);
}

/// Pipe readers are tokio tasks: `AsyncRead` on the child pipes, chunks
/// appended to the ring under the mutex. They never parse, never block
/// on anything but the pipe itself, and die naturally at EOF.
fn spawn_pipe_reader(mut stream: impl tokio::io::AsyncRead + Unpin + Send + 'static, entry: Arc<SessionEntry>) {
    use tokio::io::AsyncReadExt;
    tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    SessionEntry::lock(&entry.ring).push(&buf[..n]);
                }
            }
        }
    });
}

/// The waiter owns the child handle — the one place `wait` is ever
/// called, so there is never a fight over `&mut Child`. External tree
/// kills resolve the wait naturally; the recorded exit code of a killed
/// process is noise, which is exactly why `transition_exited` cannot
/// overwrite a terminal reason that already landed.
fn spawn_waiter(mut child: tokio::process::Child, entry: Arc<SessionEntry>) {
    tokio::spawn(async move {
        match child.wait().await {
            Ok(status) => {
                entry.transition_exited(status.code().unwrap_or(-1));
            }
            Err(_) => {
                entry.transition_exited(-1);
            }
        }
    });
}
