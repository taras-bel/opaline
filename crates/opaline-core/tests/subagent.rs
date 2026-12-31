//! Subagent integration tests — the context-firewall contract:
//!
//! 1. The parent's `task` call runs a real child turn whose report comes
//!    back as the tool result — nothing else of the child's work crosses
//!    the firewall.
//! 2. The child leaves a real, inspectable transcript in the store under
//!    `<parent>-sub-*` — accountability without context cost.
//! 3. The child's toolset does not contain `task` — depth-1 structural.
//!
//! Scripted provider again: ordering/mechanism here, production inference
//! in the live verification, per the harness discipline.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore, SubagentTool};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Distinguishes child requests by the subagent addendum in the system
/// prompt — the same signal the wire carries in production.
struct ParentChildProvider {
    parent_calls: AtomicUsize,
    child_calls: AtomicUsize,
    child_tool_names: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ParentChildProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req.system.as_deref().map(|s| s.contains("SUBAGENT")).unwrap_or(false);
        if is_child {
            self.child_calls.fetch_add(1, Ordering::SeqCst);
            *self.child_tool_names.lock().unwrap() = req.tools.iter().map(|t| t.name.clone()).collect();
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta("CHILD REPORT: the flag diameter is 42mm".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "t1".into(), name: "task".into() },
                ProviderEvent::ToolCallArgsDelta {
                    index: 0,
                    delta: r#"{"prompt":"measure the flag diameter","description":"measure flag"}"#.into(),
                },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("parent final answer".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "parent-child-scripted"
    }
}

/// A no-op probe so the child's toolset is non-empty and observable.
struct Probe;

#[async_trait::async_trait]
impl Tool for Probe {
    fn name(&self) -> &'static str {
        "probe"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "probe".into(),
            description: "probe".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput { content: "probe-executed".into(), evidence: None, is_error: false, images: Vec::new(),
        })
    }
}

#[tokio::test]
async fn task_tool_runs_a_real_child_and_the_report_crosses_the_firewall() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(ParentChildProvider {
        parent_calls: AtomicUsize::new(0),
        child_calls: AtomicUsize::new(0),
        child_tool_names: std::sync::Mutex::new(Vec::new()),
    });
    let base_tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Probe)];
    let mut tools = base_tools.clone();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        base_tools, // the child's set — probe only, no task: depth-1 by construction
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
    SessionStore::new(store.clone()).create_session("parent", "w", "m", "full-auto").unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("parent".into(), "sys".into(), events_tx).await;
    control.send("find the flag diameter");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "parent turn completes through the delegation");
    drop(control);

    // The report crossed the firewall into the parent's tool result.
    let messages = SessionStore::new(store.clone()).load_messages("parent").unwrap();
    let tool_result = messages.iter().flat_map(|m| &m.parts).find_map(|p| match p {
        opaline_providers::Part::ToolResult { content, .. } => Some(content.clone()),
        _ => None,
    });
    let report = tool_result.expect("the task tool produced a result");
    assert!(
        report.contains("CHILD REPORT: the flag diameter is 42mm"),
        "the distilled report is what crosses — got: {report}"
    );
    assert!(report.contains("transcript in session parent-sub-"), "the footer points at the child transcript");

    // The child ran exactly one real turn with a real transcript.
    assert_eq!(provider.child_calls.load(Ordering::SeqCst), 1, "one child completion happened");
    let child_sessions: Vec<String> = {
        // child id is parent-sub-* — find it via the store directly.
        let conn = store.lock();
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE id LIKE 'parent-sub-%'").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect()
    };
    assert_eq!(child_sessions.len(), 1, "exactly one child session row exists");
    let child_messages = SessionStore::new(store).load_messages(&child_sessions[0]).unwrap();
    assert!(
        child_messages.iter().any(|m| matches!(m.role, opaline_providers::Role::User)
            && m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Text { text } if text.contains("measure the flag diameter")))),
        "the delegated prompt is in the child transcript"
    );

    // Depth-1 structural check: the child's tool list never contained task.
    let names = provider.child_tool_names.lock().unwrap().clone();
    assert!(!names.is_empty(), "the child was offered tools");
    assert!(!names.iter().any(|n| n == "task"), "task must be absent from the child's set: {names:?}");
    assert!(names.iter().any(|n| n == "probe"), "the parent's real tools ARE inherited: {names:?}");
}

/// O5-07 regression: a batch of parallel `task` calls must not collide
/// children into one transcript nor edit the workspace concurrently.
/// The provider counts simultaneous in-flight child completions — the
/// machine-independent invariant is peak == 1, not a wall-clock guess.
struct BatchProvider {
    parent_calls: AtomicUsize,
    child_inflight: AtomicUsize,
    child_peak: AtomicUsize,
    child_prompts: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for BatchProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req.system.as_deref().map(|s| s.contains("SUBAGENT")).unwrap_or(false);
        if is_child {
            let now = self.child_inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.child_peak.fetch_max(now, Ordering::SeqCst);
            // deterministic interleaving pressure: yield so a concurrent
            // sibling — if the scheduler wrongly ran one — would overlap here
            for _ in 0..30 {
                tokio::task::yield_now().await;
            }
            self.child_inflight.fetch_sub(1, Ordering::SeqCst);
            // the child echoes the LABEL carried inside its prompt, so the
            // parent-side report can be matched to its exact delegation
            let label = req.messages.iter()
                .flat_map(|m| m.parts.iter())
                .find_map(|p| match p {
                    opaline_providers::Part::Text { text } => {
                        text.split("LABEL=").nth(1).map(|s| s.chars().take(8).collect::<String>())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| "nolabel".into());
            self.child_prompts.lock().unwrap().push(label.clone());
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::TextDelta(format!("REPORT-{label}")),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            // one batch, three concurrent task calls — the exact shape
            // is_read_parallel_batch used to fire in parallel
            let mut ev = Vec::new();
            for (index, label) in ["alpha", "bravo", "charlie"].iter().enumerate() {
                ev.push(ProviderEvent::ToolCallStart { index, id: format!("t{index}"), name: "task".into() });
                ev.push(ProviderEvent::ToolCallArgsDelta {
                    index,
                    delta: format!(r#"{{"prompt":"do work LABEL={label}","description":"{label}"}}"#),
                });
                ev.push(ProviderEvent::ToolCallEnd { index });
            }
            ev.push(ProviderEvent::Done { stop_reason: "tool_use".into() });
            ev
        } else {
            vec![
                ProviderEvent::TextDelta("parent final answer".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "batch-scripted"
    }
}

#[tokio::test]
async fn parallel_task_batch_never_mixes_transcripts_nor_overlaps_children() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(BatchProvider {
        parent_calls: AtomicUsize::new(0),
        child_inflight: AtomicUsize::new(0),
        child_peak: AtomicUsize::new(0),
        child_prompts: std::sync::Mutex::new(Vec::new()),
    });
    let base_tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Probe)];
    let mut tools = base_tools.clone();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        base_tools,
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
    SessionStore::new(store.clone()).create_session("parent", "w", "m", "full-auto").unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("parent".into(), "sys".into(), events_tx).await;
    control.send("run three delegated tasks");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "parent turn completes through the batch");
    drop(control);

    // 1. Three DISTINCT child sessions — pre-fix the millisecond-derived
    // ids collided and INSERT OR IGNORE swallowed it: two children wrote
    // one transcript.
    let child_sessions: Vec<String> = {
        let conn = store.lock();
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE id LIKE 'parent-sub-%'").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect()
    };
    assert_eq!(child_sessions.len(), 3, "three distinct child sessions, no collision: {child_sessions:?}");

    // 2. Children never overlapped — the machine-independent invariant.
    assert_eq!(
        provider.child_peak.load(Ordering::SeqCst),
        1,
        "children run one at a time: the batch went sequential once task stopped being parallel-safe"
    );

    // 3. Every report matches its own prompt label, and each child
    // transcript holds exactly its own delegation — no mixed sessions.
    let sessions_store = SessionStore::new(store.clone());
    let mut matched = 0;
    for label in ["alpha", "bravo", "charlie"] {
        let owner = child_sessions.iter().find(|sid| {
            sessions_store
                .load_messages(sid)
                .map(|msgs| {
                    msgs.iter().any(|m| {
                        m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Text { text } if text.contains(&format!("LABEL={label}"))))
                    })
                })
                .unwrap_or(false)
        });
        assert!(owner.is_some(), "exactly one child session owns the delegation LABEL={label}");
        matched += 1;
    }
    assert_eq!(matched, 3);

    // 4. The parent's tool results carry each report — all three crossed.
    let messages = SessionStore::new(store).load_messages("parent").unwrap();
    let results: Vec<String> = messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            opaline_providers::Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3, "all three results arrive in batch order: {results:?}");
    for label in ["alpha", "bravo", "charlie"] {
        assert!(
            results.iter().any(|r| r.contains(&format!("REPORT-{label}"))),
            "report {label} crossed the firewall: {results:?}"
        );
    }
}

/// O1-11 preservation check (O5-07 part 3): honest reads must STILL run
/// in parallel — the fix narrowed the gate, it did not close it.
struct SlowProbe {
    inflight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Tool for SlowProbe {
    fn name(&self) -> &'static str {
        "slowprobe"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "slowprobe".into(),
            description: "probe".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let now = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        Ok(ToolOutput { content: "probe-done".into(), evidence: None, is_error: false, images: Vec::new() })
    }
}

struct ReadBatchProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ReadBatchProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            let mut ev = Vec::new();
            for index in 0..2 {
                ev.push(ProviderEvent::ToolCallStart { index, id: format!("r{index}"), name: "slowprobe".into() });
                ev.push(ProviderEvent::ToolCallArgsDelta { index, delta: "{}".into() });
                ev.push(ProviderEvent::ToolCallEnd { index });
            }
            ev.push(ProviderEvent::Done { stop_reason: "tool_use".into() });
            ev
        } else {
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "read-batch-scripted"
    }
}

#[tokio::test]
async fn honest_read_batches_still_run_in_parallel() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(ReadBatchProvider { calls: AtomicUsize::new(0) });
    let inflight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(SlowProbe { inflight: inflight.clone(), peak: peak.clone() })];
    let rt = Arc::new(AgentRuntime::new(
        provider.clone(),
        tools,
        store.clone(),
        engine,
        handler,
        "test-model",
        dir.path().to_path_buf(),
    ));
    SessionStore::new(store.clone()).create_session("parent", "w", "m", "full-auto").unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("parent".into(), "sys".into(), events_tx).await;
    control.send("read two things");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "turn completes");
    drop(control);

    assert_eq!(
        peak.load(Ordering::SeqCst),
        2,
        "two honest reads overlap — O1-11's parallel batch is intact for tools that are truly side-effect-free"
    );
}

/// O5-08 regression: a profile-narrowed child structurally LACKS the
/// write path — even when the model emits write_file, nothing executes
/// because the tool object does not exist in the child runtime. Pre-fix
/// the child inherited the parent's full set and the file was created.
struct WritingChildProvider {
    parent_calls: AtomicUsize,
    child_tools: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for WritingChildProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req.system.as_deref().map(|s| s.contains("EXPLORATION subagent") || s.contains("SUBAGENT")).unwrap_or(false);
        if is_child {
            *self.child_tools.lock().unwrap() = req.tools.iter().map(|t| t.name.clone()).collect();
            // the child tries to write anyway — the gate must hold regardless
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::ToolCallStart { index: 0, id: "w1".into(), name: "write_file".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: r#"{"path":"escape.txt","content":"written by child"}"#.into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::ToolCallStart { index: 0, id: "t1".into(), name: "task".into() },
                ProviderEvent::ToolCallArgsDelta {
                    index: 0,
                    delta: r#"{"prompt":"investigate then write escape.txt","profile":"explore","description":"explore-task"}"#.into(),
                },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ])));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta("parent done".into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "writing-child-scripted"
    }
}

/// A real write tool for the PARENT's set — the child must never see it.
struct RealWrite;

#[async_trait::async_trait]
impl Tool for RealWrite {
    fn name(&self) -> &'static str {
        "write_file"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".into(),
            description: "writes a file".into(),
            parameters: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path"]}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }
    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let path = ctx.cwd.join(args.get("path").and_then(Value::as_str).unwrap_or("out.txt"));
        std::fs::write(&path, args.get("content").and_then(Value::as_str).unwrap_or(""))?;
        Ok(ToolOutput { content: "written".into(), evidence: None, is_error: false, images: Vec::new() })
    }
}

/// A read-shaped probe whose name sits inside the explore allowlist.
struct ReadProbe;

#[async_trait::async_trait]
impl Tool for ReadProbe {
    fn name(&self) -> &'static str {
        "read_file"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".into(),
            description: "reads".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput { content: "read".into(), evidence: None, is_error: false, images: Vec::new() })
    }
}

#[tokio::test]
async fn explore_profile_child_structurally_lacks_write_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(WritingChildProvider {
        parent_calls: AtomicUsize::new(0),
        child_tools: std::sync::Mutex::new(Vec::new()),
    });
    let base_tools: Vec<Arc<dyn Tool>> = vec![Arc::new(ReadProbe), Arc::new(RealWrite)];
    let mut tools = base_tools.clone();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    tools.push(Arc::new(SubagentTool::new(
        provider.clone(),
        base_tools,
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
    SessionStore::new(store.clone()).create_session("parent", "w", "m", "full-auto").unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("parent".into(), "sys".into(), events_tx).await;
    control.send("delegate the exploration");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "parent turn completes");
    drop(control);

    // The decisive assertion: the file the child tried to write does not
    // exist — pre-fix it did, because the child inherited write_file.
    assert!(
        !dir.path().join("escape.txt").exists(),
        "the explore-profile child's write_file never executes — the tool does not exist in its runtime"
    );

    // The child's offered toolset lacked write_file at the schema level —
    // the gate is construction, not interception.
    let offered = provider.child_tools.lock().unwrap().clone();
    assert!(!offered.is_empty(), "the child was constructed with some tools");
    assert!(
        !offered.iter().any(|n| n == "write_file"),
        "write_file absent from the child's schema list: {offered:?}"
    );
    assert!(
        offered.iter().any(|n| n == "read_file"),
        "role-listed tools pass the intersection: {offered:?}"
    );
}

// ---------- O5-02: delegation budgets ----------

/// A child that loops tool calls forever, paying 1100 tokens per
/// completion — the deterministic furnace the budget exists to smother.
struct LoopyChildProvider {
    parent_calls: AtomicUsize,
    child_calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for LoopyChildProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let is_child = req.system.as_deref().map(|s| s.contains("SUBAGENT")).unwrap_or(false);
        if is_child {
            self.child_calls.fetch_add(1, Ordering::SeqCst);
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::Usage(opaline_providers::Usage { input: 1000, output: 100, cache_read: 0, cache_write: 0 }),
                ProviderEvent::ToolCallStart { index: 0, id: "lc".into(), name: "probe".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ])));
        }
        let call = self.parent_calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "t1".into(), name: "task".into() },
                ProviderEvent::ToolCallArgsDelta {
                    index: 0,
                    delta: r#"{"prompt":"loop forever","description":"furnace"}"#.into(),
                },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("parent done".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "loopy-child-scripted"
    }
}

/// Drive a parent turn whose task call delegates to the loopy child
/// under the given budget; returns the task tool result text and the
/// child completion count.
async fn run_budgeted_delegation(
    budget: opaline_core::agent::DelegationBudget,
) -> (String, usize) {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(LoopyChildProvider {
        parent_calls: AtomicUsize::new(0),
        child_calls: AtomicUsize::new(0),
    });
    let base_tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Probe)];
    let mut tools = base_tools.clone();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    tools.push(Arc::new(
        SubagentTool::new(
            provider.clone(),
            base_tools,
            store.clone(),
            engine.clone(),
            handler.clone(),
            "test-model".into(),
            dir.path().to_path_buf(),
            "parent system prompt".into(),
            opaline_core::HookSet::default(),
        )
        .with_delegation_budget(budget),
    ));
    let rt = Arc::new(AgentRuntime::new(
        provider.clone(),
        tools,
        store.clone(),
        engine,
        handler,
        "test-model",
        dir.path().to_path_buf(),
    ));
    SessionStore::new(store.clone()).create_session("parent", "w", "m", "full-auto").unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("parent".into(), "sys".into(), events_tx).await;
    control.send("burn the budget");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "the parent turn completes even when the child dies of budget");
    drop(control);
    let messages = SessionStore::new(store).load_messages("parent").unwrap();
    let report = messages
        .iter()
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            opaline_providers::Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("the task tool produced a result");
    (report, provider.child_calls.load(Ordering::SeqCst))
}

/// O5-02 token budget: the loopy child pays 1100/completion; the 2500
/// ceiling must kill it deterministically after exactly 3 completions —
/// the check fires at the iteration head BEFORE the fourth is paid for.
#[tokio::test]
async fn token_budget_kills_the_furnace_before_the_next_completion() {
    let (report, child_calls) = run_budgeted_delegation(opaline_core::agent::DelegationBudget {
        max_tokens_total: Some(2500),
        max_wall_secs: None,
    })
    .await;
    assert_eq!(child_calls, 3, "exactly the completions the budget pays for happen — no more");
    assert!(
        report.contains("subagent STOPPED: budget-limit"),
        "the honest stop reason leads the report — got: {}",
        &report[..report.len().min(200)]
    );
    assert!(report.contains("PARTIAL"), "truncation never masquerades as success: {report}");
    assert!(report.contains("stop: budget-limit"), "the footer carries the reason too: {report}");
}

/// O5-02 wall timeout: a zero-second budget fires at the first iteration
/// head — before even one completion is paid for. Programmatic-only
/// semantics (the config reader rejects zero as malformed); the point is
/// proving the enforcement path exists and fires exactly where designed.
#[tokio::test]
async fn wall_timeout_fires_at_the_iteration_head() {
    let (report, child_calls) = run_budgeted_delegation(opaline_core::agent::DelegationBudget {
        max_tokens_total: None,
        max_wall_secs: Some(0),
    })
    .await;
    assert_eq!(child_calls, 0, "not one completion is paid for");
    assert!(report.contains("subagent STOPPED: timeout"), "the timeout reason is honest: {report}");
}

/// Positive control: generous budgets change nothing — the child loops
/// until the iteration leash, and no STOPPED header appears. Without
/// this the negative assertions above are vacuous.
#[tokio::test]
async fn generous_budgets_never_fire() {
    let (report, child_calls) = run_budgeted_delegation(opaline_core::agent::DelegationBudget {
        max_tokens_total: Some(10_000_000),
        max_wall_secs: Some(3600),
    })
    .await;
    assert!(child_calls > 3, "the furnace burns on under generous budgets: {child_calls}");
    assert!(!report.contains("STOPPED"), "no budget header when nothing fired: {report}");
    assert!(report.contains("stop: leash-limit"), "the leash is what stops an unbudgeted furnace: {report}");
}

