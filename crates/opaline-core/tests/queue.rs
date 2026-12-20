//! Queue semantics in the agent loop: steer input joins the running turn at
//! the tool boundary, queue input is held untouched and forms the next turn
//! in arrival order. The provider here is scripted — a test double for the
//! drive-loop state machine, not a verification of provider behavior; the
//! end-to-end verification against production inference lives in the
//! desktop live tests. This is the deterministic ordering half.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore, UserInput};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Answers with a tool call on the first request, plain text on every later
/// one. Call count is observable so the test can assert how many turns the
/// loop actually ran.
struct ScriptedProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ScriptedProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "call-1".into(), name: "latch".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "scripted"
    }
}

/// A tool that reports it started, then waits for the test to release it —
/// the deterministic window during which queue input is sent mid-turn.
/// Fully async: blocking a runtime thread would deadlock the drive loop
/// this test exists to observe.
struct Latch {
    started: tokio::sync::mpsc::UnboundedSender<()>,
    release: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<()>>,
}

#[async_trait::async_trait]
impl Tool for Latch {
    fn name(&self) -> &'static str {
        "latch"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "latch".into(),
            description: "test latch".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let _ = self.started.send(());
        let mut rx = self.release.lock().await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await;
        Ok(ToolOutput { content: "latched".into(), evidence: None, is_error: false, images: Vec::new(),
        })
    }
}

fn runtime(
    provider: Arc<ScriptedProvider>,
    latch: Arc<Latch>,
    workspace: &std::path::Path,
) -> (Arc<AgentRuntime>, opaline_storage::Store) {
    let store = opaline_storage::Store::open(workspace).unwrap();
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let rt = AgentRuntime::new(
        provider,
        vec![latch],
        store.clone(),
        engine,
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        workspace.to_path_buf(),
    );
    (Arc::new(rt), store)
}

#[tokio::test]
async fn queued_input_waits_for_the_turn_and_runs_in_arrival_order() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(ScriptedProvider { calls: AtomicUsize::new(0) });
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = tokio::sync::mpsc::unbounded_channel();
    let latch = Arc::new(Latch { started: started_tx, release: tokio::sync::Mutex::new(release_rx) });
    let (rt, store) = runtime(provider.clone(), latch, dir.path());
    // The driver writes turns and messages under foreign keys — the session
    // row must exist, exactly as the apps create it before running.
    SessionStore::new(store.clone())
        .create_session("s1", &dir.path().display().to_string(), "test-model", "full-auto")
        .unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt
        .run("s1".into(), "system".into(), events_tx)
        .await;

    // First input starts the turn; the scripted provider calls the latch.
    control.send("first task");
    tokio::time::timeout(std::time::Duration::from_secs(5), started_rx.recv())
        .await
        .expect("latch tool started — the turn is provably mid-flight");

    // Mid-turn: two queue inputs in a known order.
    control.send_queued("queued one");
    control.send_queued("queued two");
    // Let the queue inputs land in the inbox before releasing the tool.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    release_tx.send(()).ok();

    // Collect events until two turns finished or the budget runs out.
    let mut queued_events = Vec::new();
    let mut turns_finished = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while turns_finished < 2 && std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(2), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::InputQueued { text })) => queued_events.push(text),
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) => turns_finished += 1,
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }
    drop(control);

    assert_eq!(turns_finished, 2, "both turns ran — the queue drove the second one");
    assert_eq!(queued_events.len(), 2, "both queue inputs were announced: {queued_events:?}");

    // The second turn's user message carries both queued texts in arrival
    // order — first queued, first run.
    let sessions = SessionStore::new(store);
    let messages = sessions.load_messages("s1").unwrap();
    let user_texts: Vec<&str> = messages
        .iter()
        .filter(|m| matches!(m.role, opaline_providers::Role::User))
        .filter_map(|m| {
            m.parts.iter().find_map(|p| match p {
                opaline_providers::Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
        .collect();
    let second = user_texts.iter().find(|t| t.contains("queued")).copied().unwrap_or("");
    let one = second.find("queued one");
    let two = second.find("queued two");
    assert!(one.is_some() && two.is_some(), "both queued texts in the second input: {second}");
    assert!(one.unwrap() < two.unwrap(), "arrival order preserved: {second}");

    // First turn input stays untouched by the queue — no cross-contamination.
    assert!(user_texts.iter().any(|t| t.contains("first task") && !t.contains("queued")));
    let _ = handle.await;
}

#[tokio::test]
async fn interrupt_discards_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(ScriptedProvider { calls: AtomicUsize::new(0) });
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = tokio::sync::mpsc::unbounded_channel();
    let latch = Arc::new(Latch { started: started_tx, release: tokio::sync::Mutex::new(release_rx) });
    let (rt, store) = runtime(provider.clone(), latch, dir.path());
    SessionStore::new(store.clone())
        .create_session("s2", &dir.path().display().to_string(), "test-model", "full-auto")
        .unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("s2".into(), "system".into(), events_tx).await;

    control.send("first task");
    tokio::time::timeout(std::time::Duration::from_secs(5), started_rx.recv())
        .await
        .expect("latch started");
    control.send_queued("should never run");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // Interrupt mid-turn, then release the tool so the turn can notice.
    control.interrupt();
    release_tx.send(()).ok();

    let mut interrupted = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !interrupted && std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(2), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::Interrupted)) => interrupted = true,
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    assert!(interrupted, "interrupt landed");

    // Give the loop a moment — then prove nothing further ran: exactly one
    // provider call happened, and no message mentions the queued text.
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1, "no second turn after interrupt");
    let sessions = SessionStore::new(store);
    let messages = sessions.load_messages("s2").unwrap();
    let any_queued = messages.iter().any(|m| {
        m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Text { text } if text.contains("should never run")))
    });
    assert!(!any_queued, "interrupt discards the queue — stale instructions never execute");
    drop(control);
    let _ = handle.await;
}
