//! Retry-After wiring through the agent loop (O4-07): establishment-level
//! 429/5xx sleep the server-asked wait and retry inside the same turn;
//! 4xx fail immediately without burning attempts. Scripted providers are
//! legitimate — the unit under test is OUR retry automaton. Wait times are
//! zero seconds so wall-clock stays in milliseconds; the honored-wait path
//! is pinned by the event wording, not by sleeping the suite away.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::retry::HttpStatusError;
use opaline_providers::{CompletionRequest, EventStream, Message, ProviderEvent};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Fails establishment `fails` times with the scripted status/wait, then
/// answers one tiny stream. Counts every attempt.
struct FlakyProvider {
    status: u16,
    retry_after: Option<std::time::Duration>,
    fails: usize,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for FlakyProvider {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n < self.fails {
            return Err(HttpStatusError {
                status: self.status,
                retry_after: self.retry_after,
                body: "scripted failure".into(),
            }
            .into());
        }
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta("recovered".into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }
    fn name(&self) -> &str {
        "flaky"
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

async fn drive(rt: Arc<AgentRuntime>, session: &str, input: &str) -> Vec<opaline_core::RuntimeEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run(session.into(), "system".into(), tx).await;
    control.send(input);
    drop(control);
    let mut out = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await {
            Ok(Some(ev)) => {
                let done = matches!(ev, opaline_core::RuntimeEvent::TurnFinished { .. });
                out.push(ev);
                if done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    drop(handle);
    out
}

#[tokio::test]
async fn rate_limit_establishment_retries_inside_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FlakyProvider {
        status: 429,
        retry_after: Some(std::time::Duration::ZERO),
        fails: 2,
        calls: AtomicUsize::new(0),
    });
    let rt = runtime(provider.clone(), dir.path());
    let events = drive(rt, "s1", "hi").await;

    assert_eq!(provider.calls.load(Ordering::SeqCst), 3, "two rejections then the successful retry");
    let notes: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            opaline_core::RuntimeEvent::Error(m) => Some(m.clone()),
            _ => None,
        })
        .collect();
    assert!(
        notes.iter().any(|m| m.contains("429") && m.contains("server-asked")),
        "the wait note names the status and the server-asked provenance: {notes:?}"
    );
    let finished = events.iter().any(|e| matches!(e, opaline_core::RuntimeEvent::TurnFinished { .. }));
    assert!(finished, "the turn completes after recovery, never dies on the first 429");
}

#[tokio::test]
async fn auth_failure_never_retries() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FlakyProvider {
        status: 401,
        retry_after: None,
        fails: usize::MAX,
        calls: AtomicUsize::new(0),
    });
    let rt = runtime(provider.clone(), dir.path());
    let events = drive(rt, "s2", "hi").await;

    assert_eq!(provider.calls.load(Ordering::SeqCst), 1, "a dead key is not re-proven — one attempt, honest failure");
    let errors: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            opaline_core::RuntimeEvent::Error(m) => Some(m.clone()),
            _ => None,
        })
        .collect();
    assert!(errors.iter().any(|m| m.contains("401")), "the original 401 surfaces: {errors:?}");
    assert!(
        !errors.iter().any(|m| m.contains("before retry")),
        "no retry note for a 4xx: {errors:?}"
    );
}

#[tokio::test]
async fn exhausted_retries_fail_loudly_instead_of_looping() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FlakyProvider {
        status: 503,
        retry_after: Some(std::time::Duration::ZERO),
        fails: usize::MAX,
        calls: AtomicUsize::new(0),
    });
    let rt = runtime(provider.clone(), dir.path());
    let _events = drive(rt, "s3", "hi").await;

    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        3,
        "initial attempt plus exactly two bounded retries — an endpoint that never answers fails in human time"
    );
}
