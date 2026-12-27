//! O4-08 drive-loop regressions: a context-exhaustion error must END the
//! turn honestly — exactly one TurnFinished("error"), no injected
//! acknowledge-and-continue note, no infinite re-ask loop. Before the
//! fix the drive loop never emitted TurnFinished on error AND injected
//! the continue-note, so the next turn overflowed identically forever —
//! the exact infinite overflow cycle the spec forbids, one level up.
//! Scripted providers are legitimate: the unit under test is OUR driver.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Every establishment rejects with the verbatim llama.cpp overflow —
/// the impossible-window scenario: nothing can ever fit.
struct AlwaysOverflow {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for AlwaysOverflow {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let size: usize = req
            .messages
            .iter()
            .map(|m| serde_json::to_string(&m.parts).map(|s| s.len()).unwrap_or(0))
            .sum();
        Err(anyhow::anyhow!(
            "request ({} tokens) exceeds the available context size (2048 tokens)",
            size / 4 + 3000
        ))
    }
    fn name(&self) -> &str {
        "always-overflow"
    }
}

fn runtime(provider: Arc<dyn opaline_providers::Provider>, dir: &std::path::Path) -> Arc<AgentRuntime> {
    let store = opaline_storage::Store::open(dir).unwrap();
    Arc::new(AgentRuntime::new(
        provider,
        vec![],
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.to_path_buf(),
    ))
}

#[tokio::test]
async fn context_exhaustion_ends_the_turn_without_an_infinite_reask_loop() {
    let tmp = tempfile::tempdir().unwrap();
    let provider = Arc::new(AlwaysOverflow { calls: AtomicUsize::new(0) });
    let rt = runtime(provider.clone(), tmp.path());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("exhaust".into(), "system".into(), tx).await;
    control.send("hello");

    let mut finished: Option<String> = None;
    let mut finish_count = 0usize;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { stop_reason, .. })) => {
                finish_count += 1;
                finished = Some(stop_reason);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }
    // The errored turn MUST emit TurnFinished — before the fix nothing
    // did, and every waiter (test, UI, duo accounting) hung forever.
    assert_eq!(finished.as_deref(), Some("error"), "exactly one honest error finish: {finished:?}");
    assert_eq!(finish_count, 1);

    // Let the driver sit idle a moment, then count establishment calls:
    // one initial attempt plus at most three retreat rounds — anything
    // beyond that is the re-ask loop burning inference on a rejection
    // that can never heal.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let calls = provider.calls.load(Ordering::SeqCst);
    assert!(calls <= 4, "bounded attempts (1 + 3 retreat rounds), got {calls} — the re-ask loop is back");

    // No acknowledge-and-continue note in the transcript: the human
    // decides what to do with an exhausted context, not the loop.
    let store = opaline_storage::Store::open(tmp.path()).unwrap();
    let sessions = opaline_core::SessionStore::new(store);
    let notes = sessions
        .load_messages("exhaust")
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.parts.iter().any(|p| matches!(p, opaline_providers::Part::Text { text } if text.contains("died before completing"))))
        .count();
    assert_eq!(notes, 0, "no self-injected continuation notes on deterministic exhaustion");

    drop(control);
    drop(handle);
}
