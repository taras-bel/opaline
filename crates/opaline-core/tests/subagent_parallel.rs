//! O5-12 pins: `parallel_safe` for `task` is decided by the STRUCTURAL
//! write-freedom of the resolved child toolset — never by profile names
//! or prompt promises. The predicate and execute() share one construction
//! path, so these pins exercise the exact logic that builds real children.

use opaline_core::{PermissionEngine, PermissionMode, SubagentTool};
use opaline_providers::Provider;
use opaline_tools::Tool;
use std::sync::Arc;

struct NoopProvider;

#[async_trait::async_trait]
impl Provider for NoopProvider {
    async fn stream_completion(
        &self,
        _req: opaline_providers::CompletionRequest,
    ) -> anyhow::Result<opaline_providers::EventStream> {
        Ok(Box::pin(futures::stream::iter(vec![
            opaline_providers::ProviderEvent::TextDelta("done".into()),
            opaline_providers::ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "noop"
    }
}

fn task_tool(dir: &tempfile::TempDir) -> SubagentTool {
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let parent_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    SubagentTool::new(
        Arc::new(NoopProvider),
        parent_tools,
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model".into(),
        dir.path().to_path_buf(),
        "parent system prompt".into(),
        opaline_core::HookSet::default(),
    )
}

fn parallel_safe(tool: &SubagentTool, args: serde_json::Value) -> bool {
    Tool::parallel_safe(tool, &args)
}

/// The explore profile's allow_tools contains no shell and no write tool —
/// every surviving child tool is audited read-only, so the child CANNOT
/// mutate anything no matter what the model inside it decides. That is
/// exactly as parallel-safe as a read_file batch.
#[test]
fn explore_profile_children_are_parallel_safe() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(parallel_safe(
        &tool,
        serde_json::json!({"prompt": "map the auth flow", "profile": "explore"})
    ));
}

/// The implementer profile carries shell + write_file + edit_file — a
/// writing agent in the shared workspace. Two of those in one poll are
/// the O5-07 race; unsafe.
#[test]
fn implementer_profile_children_are_never_parallel_safe() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(!parallel_safe(
        &tool,
        serde_json::json!({"prompt": "build the feature", "profile": "implementer"})
    ));
}

/// No profile at all means the child inherits the parent's full toolset
/// (minus task) — shell and write tools included. Unsafe.
#[test]
fn unnarrowed_children_are_never_parallel_safe() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(!parallel_safe(&tool, serde_json::json!({"prompt": "do things"})));
}

/// Narrowing WITHOUT a profile can still produce a write-free child:
/// an explicit read-only allowed_tools list intersects down to audited
/// read-only tools. This is the shape a careful model emits when it wants
/// concurrency without the explore preset.
#[test]
fn read_only_narrowing_without_profile_is_parallel_safe() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(parallel_safe(
        &tool,
        serde_json::json!({
            "prompt": "read and report",
            "allowed_tools": ["read_file", "grep", "glob"]
        })
    ));
}

/// One mutating tool anywhere in the resolution poisons the whole set —
/// the chain is only as strong as its weakest tool. shell in the
/// narrowing means arbitrary command execution: unsafe even beside nine
/// read-only names.
#[test]
fn a_single_mutating_tool_in_the_narrowing_poisons_parallel_safety() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(!parallel_safe(
        &tool,
        serde_json::json!({
            "prompt": "read and report",
            "allowed_tools": ["read_file", "grep", "shell"]
        })
    ));
}

/// Profile ceiling AND narrowing compose: an implementer child narrowed
/// down to read-only tools only is write-free by construction — the
/// intersection, not the profile's reputation, decides.
#[test]
fn implementer_narrowed_to_read_only_tools_becomes_parallel_safe() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(parallel_safe(
        &tool,
        serde_json::json!({
            "prompt": "read and report",
            "profile": "implementer",
            "allowed_tools": ["read_file", "list_dir"]
        })
    ));
}

/// Refusal-shaped calls are treated as unsafe — irrelevant in practice
/// (execute() refuses them before any work), pinned so the predicate's
/// error path is never accidentally permissive. Unknown profile,
/// hallucinated tool names, and zero-tool intersections all land here.
#[test]
fn refusal_shaped_calls_are_not_parallel_safe() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(!parallel_safe(
        &tool,
        serde_json::json!({"prompt": "x", "profile": "no-such-profile"})
    ));
    assert!(!parallel_safe(
        &tool,
        serde_json::json!({"prompt": "x", "allowed_tools": ["hallucinated_tool"]})
    ));
    // code_gather exists in the parent's set but is outside the
    // implementer ceiling — the intersection is empty and execute()
    // refuses it as a zero-tool child.
    assert!(!parallel_safe(
        &tool,
        serde_json::json!({"prompt": "x", "profile": "implementer", "allowed_tools": ["code_gather"]})
    ));
}

/// The terminal read tools are deliberately NOT in the audited read-only
/// class for v1 (they mutate session attention state), so an explore
/// narrowing that pulls one in is unsafe — the fail-closed default doing
/// its job on an unaudited-for-this-purpose tool.
#[test]
fn unaudited_tools_stay_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let tool = task_tool(&dir);
    assert!(!parallel_safe(
        &tool,
        serde_json::json!({
            "prompt": "x",
            "allowed_tools": ["read_file", "terminal_read"]
        })
    ));
}


// ---------------------------------------------------------------------------
// End-to-end batch pins: the parallel executor is exercised through real
// runtime turns, not unit probes of the predicate.
// ---------------------------------------------------------------------------

use opaline_core::AgentRuntime;
use opaline_core::SessionStore;
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Positive overlap pin. Three explore children share a tokio Barrier(3)
/// inside their first completion request: the barrier can only release
/// when all three children are IN FLIGHT at once. Serial execution blocks
/// inside the first child's execute_one forever — the sibling children
/// never start, the barrier never fills, the test deadline kills it. So
/// completion at all IS the proof of concurrency; no wall-clock reasoning.
struct ExploreBatchProvider {
    parent_calls: AtomicUsize,
    barrier: Arc<tokio::sync::Barrier>,
    child_completions: AtomicUsize,
}

#[async_trait::async_trait]
impl Provider for ExploreBatchProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req
            .system
            .as_deref()
            .map(|s| s.contains("EXPLORATION subagent"))
            .unwrap_or(false);
        if is_child {
            self.barrier.wait().await;
            self.child_completions.fetch_add(1, Ordering::SeqCst);
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta("explore findings: nothing interesting".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            let mut ev = Vec::new();
            for (index, label) in ["alpha", "bravo", "charlie"].iter().enumerate() {
                ev.push(ProviderEvent::ToolCallStart { index, id: format!("t{index}"), name: "task".into() });
                ev.push(ProviderEvent::ToolCallArgsDelta {
                    index,
                    delta: format!(r#"{{"prompt":"investigate area {label}","description":"{label}","profile":"explore"}}"#),
                });
                ev.push(ProviderEvent::ToolCallEnd { index });
            }
            ev.push(ProviderEvent::Done { stop_reason: "tool_use".into() });
            ev
        } else {
            vec![
                ProviderEvent::TextDelta("synthesis of the three reports".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "explore-batch-scripted"
    }
}

async fn drive_one_turn(
    rt: Arc<AgentRuntime>,
    store: &opaline_storage::Store,
    message: &'static str,
    deadline_secs: u64,
) -> bool {
    SessionStore::new(store.clone()).create_session("parent", "w", "m", "full-auto").unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("parent".into(), "sys".into(), events_tx).await;
    control.send(message);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(deadline_secs);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    drop(control);
    done
}

#[tokio::test]
async fn explore_batch_children_run_concurrently_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(ExploreBatchProvider {
        parent_calls: AtomicUsize::new(0),
        barrier: Arc::new(tokio::sync::Barrier::new(3)),
        child_completions: AtomicUsize::new(0),
    });
    let parent_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let mut tools = parent_tools.clone();
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        parent_tools,
        store.clone(),
        engine.clone(),
        handler.clone(),
        "test-model".into(),
        dir.path().to_path_buf(),
        "parent system prompt".into(),
        opaline_core::HookSet::default(),
    )));
    let rt = Arc::new(AgentRuntime::new(
        provider.clone(),
        tools,
        store.clone(),
        engine,
        handler,
        "test-model",
        dir.path().to_path_buf(),
    ));

    let done = drive_one_turn(rt, &store, "map the three areas", 25).await;
    assert!(
        done,
        "the turn completed at all — the barrier(3) can only release with all three explore children \
         in flight simultaneously; serial execution deadlocks inside the first child and hits the deadline"
    );
    assert_eq!(
        provider.child_completions.load(Ordering::SeqCst),
        3,
        "all three explore children completed exactly one turn each"
    );

    // Three distinct child transcripts — concurrency must not reintroduce
    // the O5-07 collision it took a counter+salt to kill.
    let child_sessions: Vec<String> = {
        let conn = store.lock();
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE id LIKE 'parent-sub-%'").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect()
    };
    assert_eq!(child_sessions.len(), 3, "three distinct concurrent child sessions: {child_sessions:?}");
}

/// Negative control: a batch mixing explore and implementer children must
/// NOT take the parallel path — one writing child poisons the batch. The
/// inflight-peak invariant is structural: the sequential executor awaits
/// each execute_one to completion before starting the next, so peak==1 is
/// not a timing observation but the only possible outcome of serialization.
/// That the parallel path provably overlaps is established by the barrier
/// pin above — peak==1 here therefore means the parallel path was not taken.
struct MixedBatchProvider {
    parent_calls: AtomicUsize,
    child_inflight: AtomicUsize,
    child_peak: AtomicUsize,
}

#[async_trait::async_trait]
impl Provider for MixedBatchProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req
            .system
            .as_deref()
            .map(|s| s.contains("subagent") || s.contains("SUBAGENT"))
            .unwrap_or(false);
        if is_child {
            let now = self.child_inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.child_peak.fetch_max(now, Ordering::SeqCst);
            // interleaving pressure: IF a sibling were wrongly concurrent,
            // these yields are exactly where it would overlap.
            for _ in 0..30 {
                tokio::task::yield_now().await;
            }
            self.child_inflight.fetch_sub(1, Ordering::SeqCst);
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta("report".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            let mut ev = Vec::new();
            let batch = [
                ("explore", "investigate alpha"),
                ("implementer", "write the feature"),
                ("explore", "investigate bravo"),
            ];
            for (index, (profile, prompt)) in batch.iter().enumerate() {
                ev.push(ProviderEvent::ToolCallStart { index, id: format!("t{index}"), name: "task".into() });
                ev.push(ProviderEvent::ToolCallArgsDelta {
                    index,
                    delta: format!(r#"{{"prompt":"{prompt}","description":"d{index}","profile":"{profile}"}}"#),
                });
                ev.push(ProviderEvent::ToolCallEnd { index });
            }
            ev.push(ProviderEvent::Done { stop_reason: "tool_use".into() });
            ev
        } else {
            vec![
                ProviderEvent::TextDelta("final".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "mixed-batch-scripted"
    }
}

#[tokio::test]
async fn mixed_batch_with_a_writing_child_serializes_honestly() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(MixedBatchProvider {
        parent_calls: AtomicUsize::new(0),
        child_inflight: AtomicUsize::new(0),
        child_peak: AtomicUsize::new(0),
    });
    let parent_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let mut tools = parent_tools.clone();
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        parent_tools,
        store.clone(),
        engine.clone(),
        handler.clone(),
        "test-model".into(),
        dir.path().to_path_buf(),
        "parent system prompt".into(),
        opaline_core::HookSet::default(),
    )));
    let rt = Arc::new(AgentRuntime::new(
        provider.clone(),
        tools,
        store.clone(),
        engine,
        handler,
        "test-model",
        dir.path().to_path_buf(),
    ));

    let done = drive_one_turn(rt, &store, "explore two areas and implement", 25).await;
    assert!(done, "the mixed batch completes through serialization");
    assert_eq!(
        provider.child_peak.load(Ordering::SeqCst),
        1,
        "one writing child poisoned the batch — all three children serialized, zero overlap"
    );
}

// ---------------------------------------------------------------------------
// O5-12 slice 4: the configurable fanout cap is real machinery, not a
// dead config key.
// ---------------------------------------------------------------------------

struct CappedBatchProvider {
    parent_calls: AtomicUsize,
    child_inflight: AtomicUsize,
    child_peak: AtomicUsize,
    child_completions: AtomicUsize,
}

#[async_trait::async_trait]
impl Provider for CappedBatchProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req
            .system
            .as_deref()
            .map(|s| s.contains("EXPLORATION subagent"))
            .unwrap_or(false);
        if is_child {
            let now = self.child_inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.child_peak.fetch_max(now, Ordering::SeqCst);
            for _ in 0..40 {
                tokio::task::yield_now().await;
            }
            self.child_inflight.fetch_sub(1, Ordering::SeqCst);
            self.child_completions.fetch_add(1, Ordering::SeqCst);
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta("findings".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            let mut ev = Vec::new();
            for index in 0..4usize {
                ev.push(ProviderEvent::ToolCallStart { index, id: format!("t{index}"), name: "task".into() });
                ev.push(ProviderEvent::ToolCallArgsDelta {
                    index,
                    delta: format!(r#"{{"prompt":"investigate area {index}","description":"d{index}","profile":"explore"}}"#),
                });
                ev.push(ProviderEvent::ToolCallEnd { index });
            }
            ev.push(ProviderEvent::Done { stop_reason: "tool_use".into() });
            ev
        } else {
            vec![
                ProviderEvent::TextDelta("synthesis".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "capped-batch-scripted"
    }
}

/// Four explore children with the cap screwed down to 2: at most two may
/// be in flight at any instant, parallelism must still reach the cap (the
/// yield loop gives the second slot forty interleaving windows to fill),
/// and all four complete through the refill loop. peak==2 exactly is the
/// honest shape: less means the cap is needlessly serial, more means the
/// cap is a lie.
#[tokio::test]
async fn fanout_cap_bounds_concurrency_and_the_refill_loop_drains() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(CappedBatchProvider {
        parent_calls: AtomicUsize::new(0),
        child_inflight: AtomicUsize::new(0),
        child_peak: AtomicUsize::new(0),
        child_completions: AtomicUsize::new(0),
    });
    let parent_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let mut tools = parent_tools.clone();
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        parent_tools,
        store.clone(),
        engine.clone(),
        handler.clone(),
        "test-model".into(),
        dir.path().to_path_buf(),
        "parent system prompt".into(),
        opaline_core::HookSet::default(),
    )));
    let rt = Arc::new(
        AgentRuntime::new(
            provider.clone(),
            tools,
            store.clone(),
            engine,
            handler,
            "test-model",
            dir.path().to_path_buf(),
        )
        .with_parallel_fanout(2),
    );

    let done = drive_one_turn(rt, &store, "map four areas", 25).await;
    assert!(done, "the capped batch drains through the refill loop");
    assert_eq!(
        provider.child_peak.load(Ordering::SeqCst),
        2,
        "exactly at the cap: never above it, and parallelism still real below it"
    );
    assert_eq!(
        provider.child_completions.load(Ordering::SeqCst),
        4,
        "all four children completed — the cap queues, never drops"
    );
}

/// The config half: the reader parses exactly the documented key shape
/// and rejects malformed values into absence — a typo must never become
/// a silently weaker or silently stronger cap.
#[test]
fn max_parallel_children_config_parsing_is_exact() {
    assert_eq!(
        opaline_core::config::parse_max_parallel_children(&serde_json::json!({
            "agents": { "max_parallel_children": 6 }
        })),
        Some(6)
    );
    // absent section / absent key / zero / negative / wrong type / stringly
    for bad in [
        serde_json::json!({}),
        serde_json::json!({"agents": {}}),
        serde_json::json!({"agents": { "max_parallel_children": 0 }}),
        serde_json::json!({"agents": { "max_parallel_children": -3 }}),
        serde_json::json!({"agents": { "max_parallel_children": "six" }}),
        serde_json::json!({"agents": { "max_parallel_children": 2.5 }}),
    ] {
        assert_eq!(
            opaline_core::config::parse_max_parallel_children(&bad),
            None,
            "malformed {bad} must degrade to absence, never to a cap"
        );
    }
}

/// The builder clamp is behavioral: a hand-edited zero must behave as
/// fanout=1 — serial but functional, never a silent deadlock machine.
/// Two explore children with fanout 0 complete with peak exactly 1.
#[tokio::test]
async fn fanout_zero_clamps_to_one_and_still_completes() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(CappedBatchProvider {
        parent_calls: AtomicUsize::new(0),
        child_inflight: AtomicUsize::new(0),
        child_peak: AtomicUsize::new(0),
        child_completions: AtomicUsize::new(0),
    });
    let parent_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let mut tools = parent_tools.clone();
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        parent_tools,
        store.clone(),
        engine.clone(),
        handler.clone(),
        "test-model".into(),
        dir.path().to_path_buf(),
        "parent system prompt".into(),
        opaline_core::HookSet::default(),
    )));
    let rt = Arc::new(
        AgentRuntime::new(
            provider.clone(),
            tools,
            store.clone(),
            engine,
            handler,
            "test-model",
            dir.path().to_path_buf(),
        )
        .with_parallel_fanout(0),
    );
    // drive a 2-child batch by reusing the 4-child provider — only the
    // first completion's batch shape matters; the cap behavior is identical
    let done = drive_one_turn(rt, &store, "map areas", 25).await;
    assert!(done, "fanout 0 clamps to a working serial executor");
    assert_eq!(
        provider.child_peak.load(Ordering::SeqCst),
        1,
        "zero clamped to one: strictly serial, never zero-progress"
    );
    assert!(provider.child_completions.load(Ordering::SeqCst) >= 2);
}

// ---------------------------------------------------------------------------
// O5-12 slice 5: the doctrine reaches the model exactly when the mechanism
// exists, and the mentor mode fans out structurally.
// ---------------------------------------------------------------------------

/// Captures the system prompt of the first completion — the injection is
/// observable only on the wire.
struct SystemProbeProvider {
    systems: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Provider for SystemProbeProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.systems.lock().unwrap().push(req.system.clone().unwrap_or_default());
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta("done".into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "system-probe"
    }
}

async fn first_system_prompt(tools: Vec<Arc<dyn Tool>>, dir: &tempfile::TempDir) -> String {
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(SystemProbeProvider { systems: std::sync::Mutex::new(Vec::new()) });
    let rt = Arc::new(AgentRuntime::new(
        provider.clone(),
        tools,
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    ));
    let done = drive_one_turn(rt, &store, "hello", 15).await;
    assert!(done, "the probe turn completes");
    provider
        .systems
        .lock()
        .unwrap()
        .first()
        .cloned()
        .expect("one completion happened")
}

/// The doctrine is machinery-injected when the toolset can act on it —
/// a wiring WITH task carries the delegation paragraph on the wire.
#[tokio::test]
async fn delegation_doctrine_is_injected_when_task_is_present() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let parent_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let mut tools = parent_tools.clone();
    tools.push(Arc::new(SubagentTool::new(
        Arc::new(NoopProvider),
        parent_tools,
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model".into(),
        dir.path().to_path_buf(),
        "parent system prompt".into(),
        opaline_core::HookSet::default(),
    )));
    let system = first_system_prompt(tools, &dir).await;
    assert!(
        system.contains("Delegation is a first-class working mode"),
        "a task-carrying session must be taught the mass-delegation rhythm"
    );
}

/// And never a lie: a task-less wiring (freehand's one-shell shape, a
/// delegating child) carries no doctrine for a mechanism it does not have.
#[tokio::test]
async fn delegation_doctrine_is_absent_without_task() {
    let dir = tempfile::tempdir().unwrap();
    let tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let system = first_system_prompt(tools, &dir).await;
    assert!(
        !system.contains("Delegation is a first-class working mode"),
        "default_tools alone has no task — the doctrine must not appear"
    );
}

/// Mentor mode: the driver assembly itself must hand the thinking chair a
/// task tool whose EVERY child is a read-only scout by construction. The
/// strongest pin is the unnarrowed one — no profile, no allowed_tools:
/// even then the resolution is write-free, because the ceiling was built
/// from the mentor's inspection surface filtered by can_mutate.
#[test]
fn mentor_driver_carries_a_scout_only_task_tool() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let base_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let (mentor_tools, _prompt) = opaline_core::delegate::assemble_mentor_driver(
        &base_tools,
        Arc::new(NoopProvider),
        "mentor-model",
        None,
        Arc::new(NoopProvider),
        "ward-model",
        "ward-provider",
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        dir.path().to_path_buf(),
        "base prompt".into(),
        opaline_core::HookSet::default(),
        None,
    );
    let task = mentor_tools
        .iter()
        .find(|t| t.name() == "task")
        .expect("the mentor driver must carry task — fan-out is the thinking chair's instrument");
    // Unnarrowed: even a bare prompt resolves write-free in mentor mode.
    assert!(
        Tool::parallel_safe(task.as_ref(), &serde_json::json!({"prompt": "scout the auth flow"})),
        "every mentor child is a scout structurally — even the unnarrowed one"
    );
    // The ward never receives task: depth-1 topology of mentor mode is
    // that execution does not delegate further. DelegateTool presence is
    // the inverse direction — pinned here as the pair.
    assert!(
        mentor_tools.iter().any(|t| t.name() == "delegate"),
        "the mentor keeps its ward channel"
    );
}

/// The honest version of the implementer-in-mentor pin: what matters is
/// that implementer-named write tools are absent from the ceiling, so a
/// write-capable mentor child is impossible no matter the profile games.
/// Probed directly through the parallel_safe predicate across the matrix.
#[test]
fn mentor_task_children_can_never_write_regardless_of_profile() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let base_tools: Vec<Arc<dyn Tool>> = opaline_tools::default_tools();
    let (mentor_tools, _prompt) = opaline_core::delegate::assemble_mentor_driver(
        &base_tools,
        Arc::new(NoopProvider),
        "mentor-model",
        None,
        Arc::new(NoopProvider),
        "ward-model",
        "ward-provider",
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        dir.path().to_path_buf(),
        "base prompt".into(),
        opaline_core::HookSet::default(),
        None,
    );
    let task = mentor_tools.iter().find(|t| t.name() == "task").unwrap();
    // Every conceivable narrowing shape either resolves write-free (safe)
    // or refuses (not safe because nothing to run) — the one impossible
    // outcome is a write-capable resolution. shell/write_file/edit_file
    // are not tools the mentor holds, so naming them is a validation
    // refusal, itself unsafe-but-inert; the positive proof is the
    // unnarrowed+explore shapes being safe, pinned in the other test.
    for args in [
        serde_json::json!({"prompt": "x", "allowed_tools": ["shell"]}),
        serde_json::json!({"prompt": "x", "allowed_tools": ["write_file"]}),
        serde_json::json!({"prompt": "x", "allowed_tools": ["edit_file"]}),
    ] {
        assert!(
            !Tool::parallel_safe(task.as_ref(), &args),
            "write-tool narrowing in mentor mode must refuse (the mentor holds no such tool): {args}"
        );
    }
}
