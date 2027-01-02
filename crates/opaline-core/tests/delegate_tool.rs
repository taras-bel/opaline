//! DelegateTool mechanism test — the mentor-mode contract:
//!
//! 1. The delegation runs a real ward turn whose report returns as the
//!    tool result — same firewall shape as the subagent.
//! 2. The ward session id is FIXED (`<session>-ward`): two delegations
//!    share one continuous transcript — the memory the topology exists
//!    for, proven at the tool level here.
//! 3. The ward carries execution tools (write-capable), unlike the
//!    subagent's exploration-flavored child.
//!
//! Scripted providers: mechanism here, production inference live.

use opaline_core::{AgentRuntime, DelegateTool, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Ward-side provider: answers every completion with a fixed report and
/// records how many user messages each request carried — the resume
/// evidence.
struct WardProvider {
    calls: AtomicUsize,
    user_counts: std::sync::Mutex<Vec<usize>>,
    tool_names: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for WardProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let users = req
            .messages
            .iter()
            .filter(|m| matches!(m.role, opaline_providers::Role::User))
            .count();
        self.user_counts.lock().unwrap().push(users);
        if self.tool_names.lock().unwrap().is_empty() {
            *self.tool_names.lock().unwrap() = req.tools.iter().map(|t| t.name.clone()).collect();
        }
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta("WARD REPORT: built the frame, verified by reading it back".into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "ward-scripted"
    }
}

/// A write-class probe: the ward's toolset must carry execution tools —
/// this one existing in the ward's specs IS the assertion.
struct WriteProbe;

#[async_trait::async_trait]
impl Tool for WriteProbe {
    fn name(&self) -> &str {
        "write_probe"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_probe".into(),
            description: "probe".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput { content: "written".into(), evidence: None, is_error: false, images: Vec::new() })
    }
}

#[tokio::test]
async fn two_delegations_share_one_ward_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(WardProvider {
        calls: AtomicUsize::new(0),
        user_counts: std::sync::Mutex::new(Vec::new()),
        tool_names: std::sync::Mutex::new(Vec::new()),
    });
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let ward_tools: Vec<Arc<dyn Tool>> = vec![Arc::new(WriteProbe)];
    let delegate = DelegateTool::new(
        provider.clone(),
        ward_tools,
        store.clone(),
        engine,
        handler,
        "ward-model".into(),
        "ward-provider".into(),
        dir.path().to_path_buf(),
        "mentor system".into(),
        opaline_core::HookSet::default(),
    );

    // Two delegations from the same parent-session context, as the
    // mentor's two consecutive tool calls would be. The parent session
    // row exists because the evidence FK inside tool outputs expects it.
    SessionStore::new(store.clone()).create_session("mentor-session", "w", "m", "full-auto").unwrap();
    let mut ctx = ToolContext {
        cwd: dir.path().to_path_buf(),
        session_id: "mentor-session".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(store.clone()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    };
    let out1 = delegate
        .execute(serde_json::json!({"instruction": "build the frame", "description": "frame"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out1.is_error, "first delegation succeeds: {}", out1.content);
    assert!(out1.content.contains("WARD REPORT"), "the report crosses: {}", out1.content);

    let out2 = delegate
        .execute(serde_json::json!({"instruction": "paint it blue", "description": "paint"}), &mut ctx)
        .await
        .unwrap();
    assert!(!out2.is_error, "second delegation succeeds: {}", out2.content);

    // The fixed session id: exactly one ward row, named after the parent.
    let sessions = SessionStore::new(store.clone());
    let messages = sessions.load_messages("mentor-session-ward").expect("the ward transcript exists");
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| match m.role {
            opaline_providers::Role::User => "user",
            opaline_providers::Role::Assistant => "assistant",
            _ => "other",
        })
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "user", "assistant"], "one continuous transcript across delegations");

    // The second request carried both instructions — resume at the tool level.
    let counts = provider.user_counts.lock().unwrap();
    assert_eq!(counts.len(), 2);
    assert_eq!(counts[0], 1, "first delegation starts empty");
    assert_eq!(counts[1], 2, "second delegation remembers the first");

    // The ward's specs carried the write-capable probe — execution tools,
    // not the mentor's read-only surface.
    let names = provider.tool_names.lock().unwrap();
    assert!(names.iter().any(|n| n == "write_probe"), "ward carries execution tools: {names:?}");
}
