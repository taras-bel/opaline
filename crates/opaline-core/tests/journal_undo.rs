//! Journal rewind end-to-end: the agent writes a file through the real
//! write_file tool inside a real driven turn, the journal captures the
//! mutation with its after-hash stamp, and undo removes the file — the
//! exact "агент пишет файл, undo, файл уходит" the plan demands, plus the
//! conflict face when the human touched the file in between.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, ProviderEvent};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct WriteThenDone {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for WriteThenDone {
    async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = if call == 0 {
            vec![
                ProviderEvent::ToolCallStart { index: 0, id: "w1".into(), name: "write_file".into() },
                ProviderEvent::ToolCallArgsDelta {
                    index: 0,
                    delta: r#"{"path":"agent-output.txt","content":"bytes the agent wrote"}"#.into(),
                },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ]
        } else {
            vec![
                ProviderEvent::TextDelta("written".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "undo-scripted"
    }
}

async fn run_write_turn(dir: &std::path::Path) -> opaline_storage::Store {
    let store = opaline_storage::Store::open(dir).unwrap();
    let rt = Arc::new(AgentRuntime::new(
        Arc::new(WriteThenDone { calls: AtomicUsize::new(0) }),
        opaline_tools::default_tools(),
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.to_path_buf(),
    ));
    opaline_core::SessionStore::new(store.clone())
        .create_session("undo-test", "w", "m", "full-auto")
        .unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("undo-test".into(), "system".into(), events_tx).await;
    control.send("go");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if std::time::Instant::now() > deadline {
            panic!("turn never finished");
        }
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_millis(500), events_rx.recv()).await
        {
            break;
        }
    }
    // The headless-send exit discipline: drop the control or the driver
    // idles for input forever with the work already done.
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
    store
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_writes_file_undo_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = run_write_turn(dir.path()).await;
    assert!(
        dir.path().join("agent-output.txt").exists(),
        "the scripted turn must physically write the file — the test is meaningless otherwise"
    );

    // The journal must hold the mutation WITH its after-hash stamp —
    // unstamped rows are unrewindable by design.
    let journal = opaline_core::Journal::new(store.clone());
    let entries = journal.entries("undo-test").unwrap();
    assert!(!entries.is_empty(), "the write was journaled");
    let stamped: Option<String> = store.lock().query_row(
        "SELECT after_hash FROM edits WHERE path = 'agent-output.txt'",
        [],
        |r| r.get(0),
    ).ok().flatten();
    assert!(stamped.is_some(), "the runtime stamps the after-hash post-write");

    let outcome = journal.rewind_to_before_turn("undo-test", entries[0].turn_seq, dir.path()).unwrap();
    assert!(outcome.conflicts.is_empty(), "untouched file rewinds clean: {:?}", outcome.conflicts);
    assert!(!dir.path().join("agent-output.txt").exists(), "undo removes the agent-written file");
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_reports_conflict_when_human_touched_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = run_write_turn(dir.path()).await;
    assert!(dir.path().join("agent-output.txt").exists());

    // The human edits the file after the agent's turn.
    std::fs::write(dir.path().join("agent-output.txt"), b"human revision").unwrap();

    let journal = opaline_core::Journal::new(store.clone());
    let entries = journal.entries("undo-test").unwrap();
    let outcome = journal.rewind_to_before_turn("undo-test", entries[0].turn_seq, dir.path()).unwrap();
    assert!(outcome.restored.is_empty(), "a human-touched file is never silently reverted");
    assert_eq!(outcome.conflicts.len(), 1);
    assert_eq!(
        std::fs::read(dir.path().join("agent-output.txt")).unwrap(),
        b"human revision",
        "the human's bytes survive the refused rewind"
    );
}
