//! The quality-pipeline fix-loop: inject-capable turn-complete hooks feed
//! failures back to the agent automatically, and the leash caps the
//! argument. Contract under test:
//!
//! 1. A failing gate after the turn produces a NEXT turn without any
//!    human input — the loop closure is the feature.
//! 2. The gate's output reaches the model verbatim in the injected task.
//! 3. The leash stops at two consecutive injections — the third failure
//!    is a human conversation, not another round.
//!
//! Real hook execution against real files, scripted provider for the
//! drive-loop mechanics — the harness discipline as always.

use opaline_core::{AgentRuntime, HookSet, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Always answers plain text — every turn ends immediately, so the only
/// thing producing further turns is the pipeline itself. Records the
/// message text of every call so the test can prove the injection reached
/// the model.
struct PlainProvider {
    calls: AtomicUsize,
    seen: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for PlainProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let all_text: String = req
            .messages
            .iter()
            .flat_map(|m| m.parts.iter())
            .filter_map(|p| match p {
                opaline_providers::Part::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.seen.lock().unwrap().push(all_text);
        Ok(Box::pin(futures::stream::iter(vec![
            ProviderEvent::TextDelta("acknowledged".into()),
            ProviderEvent::Done { stop_reason: "end_turn".into() },
        ])))
    }

    fn name(&self) -> &str {
        "plain-scripted"
    }
}

fn failing_gate_command() -> String {
    if cfg!(windows) {
        "echo error E0308: type mismatch in src\\main.rs & exit /b 1".into()
    } else {
        "echo 'error E0308: type mismatch in src/main.rs'; exit 1".into()
    }
}

#[tokio::test]
async fn failing_gate_injects_fixme_and_the_leash_stops_the_argument() {
    let dir = tempfile::tempdir().unwrap();
    let opaline = dir.path().join(".opaline");
    std::fs::create_dir_all(&opaline).unwrap();
    std::fs::write(
        opaline.join("hooks.json"),
        serde_json::to_string(&serde_json::json!({
            "turn-complete": [{ "command": failing_gate_command(), "inject": true }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut hooks = HookSet::default();
    hooks.absorb(&opaline.join("hooks.json"));

    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(PlainProvider { calls: AtomicUsize::new(0), seen: std::sync::Mutex::new(Vec::new()) });
    let rt = Arc::new(
        AgentRuntime::new(
            provider.clone(),
            vec![],
            store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(opaline_core::ApproveAll),
            "test-model",
            dir.path().to_path_buf(),
        )
        .with_hooks(hooks),
    );
    SessionStore::new(store).create_session("s1", "w", "m", "full-auto").unwrap();

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("s1".into(), "sys".into(), events_tx).await;
    control.send("do the work");

    // Expect: turn1 → gate fails → injection → turn2 → gate fails →
    // injection → turn3 → gate fails → LEASH — no turn4, error event.
    let mut turns_finished = 0;
    let mut leash_error = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !(turns_finished >= 3 && leash_error) && std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) => turns_finished += 1,
            Ok(Some(opaline_core::RuntimeEvent::Error(e))) if e.contains("quality gate still failing") => leash_error = true,
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }

    assert!(turns_finished >= 3, "three turns ran — the original plus two pipeline rounds, got {turns_finished}");
    assert!(leash_error, "the leash spoke after the second unanswered round");
    // No fourth completion: the argument stopped. Small settle window so
    // a hypothetical extra turn has time to betray itself.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3, "exactly three completions — the leash held");

    // The gate's output reached the model verbatim in the injected turns.
    let seen = provider.seen.lock().unwrap();
    assert!(seen.len() >= 2, "multiple completions observed");
    assert!(
        seen[1].contains("[opaline quality gate]") && seen[1].contains("type mismatch"),
        "the second completion carries the injection with the gate output: {}",
        &seen[1][..seen[1].len().min(300)]
    );
    drop(control);
}

#[tokio::test]
async fn passing_gate_produces_no_injection() {
    let dir = tempfile::tempdir().unwrap();
    let opaline = dir.path().join(".opaline");
    std::fs::create_dir_all(&opaline).unwrap();
    let passing = if cfg!(windows) { "exit /b 0" } else { "exit 0" };
    std::fs::write(
        opaline.join("hooks.json"),
        serde_json::to_string(&serde_json::json!({
            "turn-complete": [{ "command": passing, "inject": true }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut hooks = HookSet::default();
    hooks.absorb(&opaline.join("hooks.json"));

    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let provider = Arc::new(PlainProvider { calls: AtomicUsize::new(0), seen: std::sync::Mutex::new(Vec::new()) });
    let rt = Arc::new(
        AgentRuntime::new(
            provider.clone(),
            vec![],
            store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            Arc::new(opaline_core::ApproveAll),
            "test-model",
            dir.path().to_path_buf(),
        )
        .with_hooks(hooks),
    );
    SessionStore::new(store.clone()).create_session("s1", "w", "m", "full-auto").unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run("s1".into(), "sys".into(), events_tx).await;
    control.send("work");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut turns = 0;
    while turns < 1 && std::time::Instant::now() < deadline {
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            turns += 1;
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1, "passing gate — no extra turns");
    drop(control);
}
