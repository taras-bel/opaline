//! O4-09: deep schema validation and the per-tool refusal budget.
//! Scripted providers are legitimate — the unit under test is OUR
//! validation and accounting automaton, not model behavior.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

// ---------- deep validation unit tests (pure function, no harness) ----------

#[test]
fn nested_object_in_array_is_validated_recursively() {
    let schema = json!({
        "type": "object",
        "properties": {
            "edits": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "line": {"type": "integer", "minimum": 1}
                    },
                    "required": ["path", "line"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["edits"]
    });
    // valid passes clean
    assert!(opaline_core::agent::validate_tool_args(&schema, &json!({"edits": [{"path": "a.rs", "line": 3}]})).is_ok());
    // nested type violation names the path
    let err = opaline_core::agent::validate_tool_args(&schema, &json!({"edits": [{"path": "a.rs", "line": "three"}]})).unwrap_err();
    assert!(err.contains("edits[0].line"), "path-indexed violation: {err}");
    assert!(err.contains("expected integer"), "the expectation is named: {err}");
    // missing nested required
    let err = opaline_core::agent::validate_tool_args(&schema, &json!({"edits": [{"line": 3}]})).unwrap_err();
    assert!(err.contains("missing required field 'path'"), "{err}");
    // additionalProperties false rejects unknown keys deep inside
    let err = opaline_core::agent::validate_tool_args(&schema, &json!({"edits": [{"path": "a", "line": 1, "evil": true}]})).unwrap_err();
    assert!(err.contains("additionalProperties"), "{err}");
    // numeric bounds
    let err = opaline_core::agent::validate_tool_args(&schema, &json!({"edits": [{"path": "a", "line": 0}]})).unwrap_err();
    assert!(err.contains("below minimum"), "{err}");
}

#[test]
fn enum_union_types_and_broken_schema_never_panic() {
    let schema = json!({
        "type": "object",
        "properties": {
            "mode": {"enum": ["fast", "slow"]},
            "count": {"type": ["integer", "null"]},
            "ratio": {"type": "number", "maximum": 1.0}
        }
    });
    assert!(opaline_core::agent::validate_tool_args(&schema, &json!({"mode": "fast", "count": null, "ratio": 0.5})).is_ok());
    let err = opaline_core::agent::validate_tool_args(&schema, &json!({"mode": "ludicrous"})).unwrap_err();
    assert!(err.contains("expected one of"), "{err}");
    // integral float still counts as integer (the shape models emit)
    assert!(opaline_core::agent::validate_tool_args(&schema, &json!({"count": 5.0})).is_ok());
    assert!(opaline_core::agent::validate_tool_args(&schema, &json!({"count": 5.5})).is_err());
    // nulls and broken schemas degrade permissively, never panic
    assert!(opaline_core::agent::validate_tool_args(&json!(null), &json!({"x": 1})).is_ok());
    assert!(opaline_core::agent::validate_tool_args(&json!("not-a-schema"), &json!({"x": 1})).is_ok());
    assert!(opaline_core::agent::validate_tool_args(&schema, &json!({"count": null})).is_ok());
    // deep nesting does not stack-overflow the validator
    let mut deep = json!({"v": 1});
    for _ in 0..40 {
        deep = json!({"v": [deep]});
    }
    let _ = opaline_core::agent::validate_tool_args(&json!({"type": "object"}), &deep); // must not panic
}

// ---------- strike budget integration ----------

struct StrictTool {
    executions: AtomicUsize,
}

#[async_trait::async_trait]
impl Tool for StrictTool {
    fn name(&self) -> &'static str {
        "strict"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "strict".into(),
            description: "strictly validated".into(),
            parameters: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput { content: "executed".into(), evidence: None, is_error: false, images: Vec::new() })
    }
}

/// Every turn the model resends the SAME schema-invalid call — the exact
/// loop the budget exists to kill.
struct BrokenLoopProvider {
    calls: AtomicUsize,
    valid_args: bool,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for BrokenLoopProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let delta = if self.valid_args { r#"{"path":"ok"}"# } else { r#"{"path":42}"# };
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::ToolCallStart { index: 0, id: "b1".into(), name: "strict".into() },
            ProviderEvent::ToolCallArgsDelta { index: 0, delta: delta.into() },
            ProviderEvent::ToolCallEnd { index: 0 },
            ProviderEvent::Done { stop_reason: "tool_use".into() },
        ])))
    }
    fn name(&self) -> &str {
        "broken-loop"
    }
}

fn harness(provider: Arc<dyn opaline_providers::Provider>, tool: Arc<StrictTool>, dir: &std::path::Path) -> Arc<AgentRuntime> {
    let store = opaline_storage::Store::open(dir).unwrap();
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    Arc::new(AgentRuntime::new(
        provider,
        vec![tool],
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.to_path_buf(),
    ))
}

async fn drive(rt: Arc<AgentRuntime>) -> Vec<String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("s".into(), "sys".into(), tx).await;
    control.send("go");
    drop(control);
    let mut errors = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::Error(m))) => errors.push(m),
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) => done = true,
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    drop(handle);
    errors
}

#[tokio::test]
async fn three_consecutive_schema_refusals_stop_the_turn_deterministically() {
    let dir = tempfile::tempdir().unwrap();
    let tool = Arc::new(StrictTool { executions: AtomicUsize::new(0) });
    let provider = Arc::new(BrokenLoopProvider { calls: AtomicUsize::new(0), valid_args: false });
    let rt = harness(provider.clone(), tool.clone(), dir.path());
    let errors = drive(rt).await;

    assert_eq!(tool.executions.load(Ordering::SeqCst), 0, "a schema-invalid call NEVER executes");
    assert!(
        errors.iter().any(|m| m.contains("tool-schema-retry-exhausted: strict")),
        "the turn stops with the exact deterministic status: {errors:?}"
    );
    // The loop stopped — without the budget the provider would have been
    // polled until the leash. Three strikes, one final completion at most
    // a handful, never dozens.
    let calls = provider.calls.load(Ordering::SeqCst);
    assert!(calls <= 5, "the loop dies at the third strike, not the leash: {calls} completion calls");

    // every tool_call got its paired tool_result — no orphans even in death
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let messages = SessionStore::new(store).load_messages("s").unwrap();
    let results = messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter(|p| matches!(p, opaline_providers::Part::ToolResult { .. }))
        .count();
    let calls_in_history = messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter(|p| matches!(p, opaline_providers::Part::ToolCall { .. }))
        .count();
    assert_eq!(results, calls_in_history, "1:1 pairing survives the hard stop");
    assert!(calls_in_history >= 3, "at least the three striking attempts are recorded");
}

/// The interleave contract: broken A, then a SUCCESSFUL strict call, then
/// broken A again — the success resets THIS tool's counter, so the turn
/// must NOT die at what would have been the third strike without the reset.
struct InterleaveProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for InterleaveProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        // broken, broken, VALID, broken — without the reset the third
        // broken lands at strike 3 post-reset=1, so the turn survives here
        let (delta, done) = match call {
            0 => (r#"{"path":42}"#, false),
            1 => (r#"{"path":42}"#, false),
            2 => (r#"{"path":"valid"}"#, false),
            3 => (r#"{"path":42}"#, false),
            _ => {
                return Ok(Box::pin(futures::stream::iter(vec![
                    ProviderEvent::TextDelta("finished normally".into()),
                    ProviderEvent::Done { stop_reason: "end_turn".into() },
                ])))
            }
        };
        let _ = done;
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::ToolCallStart { index: 0, id: format!("i{call}"), name: "strict".into() },
            ProviderEvent::ToolCallArgsDelta { index: 0, delta: delta.into() },
            ProviderEvent::ToolCallEnd { index: 0 },
            ProviderEvent::Done { stop_reason: "tool_use".into() },
        ])))
    }
    fn name(&self) -> &str {
        "interleave"
    }
}

#[tokio::test]
async fn a_successful_call_resets_only_its_own_counter() {
    let dir = tempfile::tempdir().unwrap();
    let tool = Arc::new(StrictTool { executions: AtomicUsize::new(0) });
    let provider = Arc::new(InterleaveProvider { calls: AtomicUsize::new(0) });
    let rt = harness(provider.clone(), tool.clone(), dir.path());
    let errors = drive(rt).await;

    assert!(
        !errors.iter().any(|m| m.contains("tool-schema-retry-exhausted")),
        "the reset must save the turn — strikes were 2,0-after-reset,1: never 3 consecutive: {errors:?}"
    );
    assert_eq!(tool.executions.load(Ordering::SeqCst), 1, "exactly the valid call executed");
    assert!(provider.calls.load(Ordering::SeqCst) >= 5, "the turn continued past the third broken call");
}
