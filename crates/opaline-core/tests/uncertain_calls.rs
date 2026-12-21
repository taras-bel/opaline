//! Interruption reconciliation — NOCA's uncertain_call_id, their best
//! safety idea: an interrupted mutating call may or may not have taken
//! effect, and the transcript must say so, because the model's next move
//! depends on the truth of the workspace, not on a convenient assumption.
//!
//! Two contracts under test, both in one interrupted batch:
//! 1. The in-flight mutating call gets the uncertainty annotation.
//! 2. The never-started call gets an honest orphan result — pairing
//!    intact, so the NEXT completion doesn't 400 on the wire, and the
//!    model can tell never-ran from ran.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, Part, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct BatchProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for BatchProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            // ONE batch, two calls: the first mutating, the second never
            // to start — the interruption scenario in its minimal shape.
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "w1".into(), name: "writer".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::ToolCallStart { index: 1, id: "w2".into(), name: "writer".into() },
                ProviderEvent::ToolCallArgsDelta { index: 1, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 1 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("resumed".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "batch-scripted"
    }
}

/// A mutating tool that signals when it starts and then waits — the test
/// fires the real interrupt into that window, deterministically.
struct Writer {
    started: tokio::sync::mpsc::UnboundedSender<()>,
    proceed: Arc<tokio::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>>,
}

#[async_trait::async_trait]
impl Tool for Writer {
    fn name(&self) -> &'static str {
        "writer"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "writer".into(),
            description: "writes things".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let _ = self.started.send(());
        // Wait for the test to fire the interrupt — the tool future will
        // be dropped mid-execution by the runtime's watcher, exactly like
        // a shell command killed in flight.
        let mut rx = self.proceed.lock().await.take();
        if let Some(rx) = rx.as_mut() {
            let _ = rx.recv().await;
        }
        Ok(ToolOutput {
            content: "written".into(),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_batch_marks_uncertain_and_orphans_honestly() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (proceed_tx, proceed_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let writer = Arc::new(Writer {
        started: started_tx,
        proceed: Arc::new(tokio::sync::Mutex::new(Some(proceed_rx))),
    });
    let rt = AgentRuntime::new(
        Arc::new(BatchProvider { calls: AtomicUsize::new(0) }),
        vec![writer],
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    );
    let rt = Arc::new(rt);

    opaline_core::SessionStore::new(store.clone())
        .create_session("int-session", "w", "m", "full-auto")
        .unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("int-session".into(), "system".into(), events_tx).await;
    control.send("go");

    // The writer is in flight — fire the interrupt into the window.
    tokio::time::timeout(std::time::Duration::from_secs(5), started_rx.recv())
        .await
        .expect("the writer started")
        .unwrap();
    control.interrupt();
    // Let the dropped tool future finish for cleanliness.
    let _ = proceed_tx.send(());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if std::time::Instant::now() > deadline {
            panic!("turn never finished");
        }
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { stop_reason, .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            assert_eq!(stop_reason, "interrupted", "the turn reports the interruption honestly");
            break;
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;

    let sessions = opaline_core::SessionStore::new(store);
    let messages = sessions.load_messages("int-session").unwrap();

    let results: Vec<(String, String)> = messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::ToolResult { call_id, content, .. } => Some((call_id.clone(), content.clone())),
            _ => None,
        })
        .collect();

    // Pairing: BOTH calls have results — the wire contract survives the
    // interruption, or the next completion 400s on strict providers.
    let w1 = results.iter().find(|(id, _)| id == "w1").map(|(_, c)| c.clone());
    let w2 = results.iter().find(|(id, _)| id == "w2").map(|(_, c)| c.clone());
    let w1 = w1.expect("the in-flight call has a result — pairing intact");
    let w2 = w2.expect("the orphaned call has a result — pairing intact");

    assert!(
        w1.contains("MAY OR MAY NOT have taken effect"),
        "the uncertainty annotation rides the interrupted mutating call:\n{w1}"
    );
    assert!(
        w1.contains("interrupted"),
        "the underlying interruption report survives:\n{w1}"
    );
    assert!(
        w2.contains("never executed"),
        "the orphan says exactly what happened — nothing it would have done has happened:\n{w2}"
    );
}
