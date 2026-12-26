//! O4-08 regression: when the overflow comes from a giant FRESH tool
//! result sitting in the protected tail, compaction alone cannot shrink
//! the request — the deterministic retreat must elide that result into
//! evidence and finish the turn, with strictly shrinking requests and
//! the full bytes recoverable by evidence_fetch. Scripted provider is
//! legitimate: the unit under test is OUR retreat automaton.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const FLOOD_SIZE: usize = 9000;
/// The provider's hard wall: any request whose serialized messages exceed
/// this is rejected with the exact wording llama.cpp/OpenAI use.
const WALL: usize = 4000;

struct FloodTool;

#[async_trait::async_trait]
impl Tool for FloodTool {
    fn name(&self) -> &'static str {
        "flood"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "flood".into(),
            description: "returns a giant output".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput {
            content: "F".repeat(FLOOD_SIZE),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

struct WallProvider {
    calls: AtomicUsize,
    /// serialized request sizes in order — the progress invariant audit
    sizes: Mutex<Vec<usize>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for WallProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let size: usize = req
            .messages
            .iter()
            .map(|m| serde_json::to_string(&m.parts).map(|s| s.len()).unwrap_or(0))
            .sum();
        self.sizes.lock().unwrap().push(size);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            // first turn: trigger the flood
            return Ok(Box::pin(futures::stream::iter(vec![
                ProviderEvent::ToolCallStart { index: 0, id: "f1".into(), name: "flood".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ])));
        }
        if size > WALL {
            return Err(anyhow::anyhow!(
                "Error 400: This model's maximum context length is 8192 tokens. However, your messages resulted in {} tokens.",
                size / 4
            ));
        }
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta("recovered after elision".into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "wall-scripted"
    }
}

#[tokio::test]
async fn giant_tail_result_is_elided_into_evidence_and_the_turn_survives() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(WallProvider { calls: AtomicUsize::new(0), sizes: Mutex::new(Vec::new()) });
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let rt = Arc::new(
        AgentRuntime::new(
            provider.clone(),
            vec![Arc::new(FloodTool)],
            store.clone(),
            engine,
            handler,
            "test-model",
            dir.path().to_path_buf(),
        )
        // huge configured window: the scheduled trigger never fires, so the
        // ONLY compaction pressure is the provider's own rejection — exactly
        // the path O4-08 hardens
        .with_context_window(usize::MAX / 2),
    );
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("s".into(), "sys".into(), events_tx).await;
    control.send("flood me");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut done = false;
    while !done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            done = true;
        }
    }
    assert!(done, "the turn survives the wall through retreat, not luck");
    drop(control);

    // 1. The provider rejected at least one oversized request, then the
    // retreat shrank below the wall — sizes strictly decrease across
    // post-rejection rounds.
    let sizes = provider.sizes.lock().unwrap().clone();
    assert!(sizes.len() >= 3, "initial + rejected + retried requests: {sizes:?}");
    let wall_idx = sizes.iter().position(|s| *s > WALL).expect("the wall rejected something");
    assert_eq!(sizes.last().unwrap() <= &WALL, true, "the final request fit: {sizes:?}");
    for w in sizes[wall_idx..].windows(2) {
        assert!(w[1] < w[0], "strict progress — every retreat round shrinks the request: {sizes:?}");
    }

    // 2. The elision marker rides the persisted RESTART view (the
    // compaction snapshot) with a real evidence id — the raw store stays
    // the append-only audit by design, so the marker is verified where
    // the model will actually resume from.
    let snapshot_json: String = {
        let conn = store.lock();
        conn.query_row(
            "SELECT messages_json FROM compaction_snapshots WHERE session_id = 's'",
            [],
            |r| r.get(0),
        )
        .expect("a compaction snapshot exists — the restart view is what resumes")
    };
    let snapshot: Vec<serde_json::Value> = serde_json::from_str(&snapshot_json).unwrap();
    let marker = snapshot
        .iter()
        .flat_map(|m| m.get("parts").and_then(|p| p.as_array()).cloned().unwrap_or_default())
        .filter_map(|p| p.get("content").and_then(|c| c.as_str()).map(String::from))
        .find(|c| c.contains("output elided"))
        .expect("the flood result was elided in the restart view, not dropped");
    let id: i64 = marker
        .split("evidence_fetch id ")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .and_then(|n| n.trim().parse().ok())
        .expect("the marker carries a parseable evidence id");
    assert!(marker.contains(&FLOOD_SIZE.to_string()), "the marker honestly reports the original size");

    let evidence = opaline_storage::EvidenceStore::new(store.clone());
    let fetched = evidence
        .fetch(id, 0, FLOOD_SIZE + 1024)
        .expect("evidence fetch succeeds")
        .expect("evidence row exists");
    assert_eq!(fetched.len(), FLOOD_SIZE, "full bytes survived in evidence");
    assert!(fetched.chars().all(|c| c == 'F'), "byte-exact preservation");

    // 3. Wire grammar is intact in the restart view: every tool_use still
    // has exactly its tool_result — the elision replaced content in place,
    // never parts. Rebuild messages from the snapshot for the check.
    let snap_messages: Vec<opaline_providers::Message> = snapshot
        .iter()
        .filter_map(|row| {
            let role = serde_json::from_str::<opaline_providers::Role>(&format!("\"{}\"", row.get("role")?.as_str()?)).ok()?;
            let parts = serde_json::from_value::<Vec<opaline_providers::Part>>(row.get("parts")?.clone()).ok()?;
            Some(opaline_providers::Message { role, parts })
        })
        .collect();
    let normalized = opaline_providers::normalize_for_wire(&snap_messages);
    assert_eq!(normalized.len(), snap_messages.len(), "no message was silently dropped by normalization");
}
