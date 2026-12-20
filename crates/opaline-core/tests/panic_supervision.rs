//! Panic supervision in the agent loop — the regression lock for the
//! unicode incident, where a panicking turn killed the driver silently
//! and bricked the session. The contract under test:
//!
//! 1. A panicking tool ends only ITS turn, marked error — the driver lives.
//! 2. The transcript carries a visible record (user-role bracketed note —
//!    the shape that survives every provider adapter).
//! 3. The next user input is processed normally afterwards.
//! 4. The panic payload survives into the record — "byte index" detail is
//!    what makes the difference between a debuggable death and a mystery.
//!
//! The provider is scripted (ordering half); production inference behavior
//! is verified in the desktop live tests, per the harness discipline.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// First completion calls the panic tool; every later one answers plain
/// text — so call count proves whether the driver kept driving after the
/// crash.
struct PanicScriptedProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for PanicScriptedProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "call-1".into(), name: "panicker".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("still alive".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "panic-scripted"
    }
}

/// A tool whose execute panics the way the unicode truncation did —
/// with a byte-index message, because payload fidelity is part of the
/// contract.
struct Panicker;

#[async_trait::async_trait]
impl Tool for Panicker {
    fn name(&self) -> &'static str {
        "panicker"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "panicker".into(),
            description: "panics on purpose".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        panic!("byte index 2048 is not a char boundary; it is inside `я`");
    }
}

#[tokio::test]
async fn panicking_tool_kills_only_its_turn_and_the_driver_survives() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(PanicScriptedProvider { calls: AtomicUsize::new(0) });
    let rt = Arc::new(AgentRuntime::new(
        provider.clone(),
        vec![Arc::new(Panicker)],
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    ));
    SessionStore::new(store.clone())
        .create_session("s1", &dir.path().display().to_string(), "test-model", "full-auto")
        .unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("s1".into(), "system".into(), events_tx).await;

    control.send("crash into me");
    // Wait for the error event that proves the panic surfaced.
    let mut saw_error = false;
    let mut error_text = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !saw_error && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::Error(e))) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            saw_error = true;
            error_text = e;
        }
    }
    assert!(saw_error, "the panic must surface as an error event — silence is the regression");
    assert!(
        error_text.contains("byte index"),
        "the panic payload must survive into the report — got: {error_text}"
    );

    // The driver survived: a second input runs a full new turn to done.
    control.send("are you still there");
    let mut second_turn_done = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !second_turn_done && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { seq: 2, .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            second_turn_done = true;
        }
    }
    assert!(second_turn_done, "the driver must process input after the panic — survival is the point");
    assert!(
        provider.calls.load(Ordering::SeqCst) >= 2,
        "the provider was called again after the crash — the loop is alive"
    );

    // The transcript carries the visible record: user-role bracketed note
    // mentioning the crash, retrievable after a reload (the GUI's view of
    // a reopened session is exactly this query).
    let messages = SessionStore::new(store).load_messages("s1").unwrap();
    let record = messages.iter().any(|m| {
        matches!(m.role, opaline_providers::Role::User)
            && m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Text { text }
                if text.contains("[opaline runtime") && text.contains("byte index")))
    });
    assert!(record, "the transcript must carry the panic record with payload detail — messages: {messages:?}");
    drop(control);
}
