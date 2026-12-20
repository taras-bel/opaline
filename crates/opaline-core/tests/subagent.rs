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
