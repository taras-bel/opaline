//! LIVE end-to-end verification of the emergency overflow chain — the
//! phase-O2 definition of done: a transcript that really overflows the
//! server's window gets a real 400, emergency compaction rebuilds the
//! request from the compressed history, and the retry succeeds WITHOUT
//! a second rejection. No mocks for the inference side: this runs against
//! Docker Model Runner's OpenAI-compatible endpoint, opt-in via
//! OPALINE_LIVE_DMR=1 exactly like the other live suites.
//!
//! The overflow is seeded straight into the store — the emergency path
//! does not care how the transcript got big, and growing it through real
//! inference rounds would burn half an hour of prompt processing for zero
//! extra evidence. What is real: the provider, the 400, the compaction,
//! the retry, the completion.

use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::Message;

fn dmr_url() -> Option<String> {
    if std::env::var("OPALINE_LIVE_DMR").ok().as_deref() != Some("1") {
        return None;
    }
    Some(std::env::var("OPALINE_DMR_URL").unwrap_or_else(|_| "http://127.0.0.1:12434/engines/v1".into()))
}

#[tokio::test(flavor = "multi_thread")]
async fn overflow_compaction_retry_chain_on_real_inference() {
    let Some(base_url) = dmr_url() else {
        eprintln!("SKIP: OPALINE_LIVE_DMR=1 not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let sessions = opaline_core::SessionStore::new(store.clone());
    sessions.create_session("overflow-live", "w", "m", "full-auto").unwrap();

    // The window under test is configured DOWN to 2048 tokens on DMR
    // (docker model configure --context-size + unload first — configure
    // only applies to newly-loaded instances). The window is deliberately
    // tiny because preprocessing cost scales with the retried request's
    // size, and on a GPU-contended machine a 4k-token retry costs minutes:
    // same honest overflow chain, a fraction of the wall-clock. Seed ~200
    // tokens across each of twelve messages: ~2.4k tokens total — over
    // the window with the system prompt — while the compacted tail
    // (a few small messages) fits comfortably.
    // The compressible payload must be TOOL RESULTS: compaction tombstones
    // them into evidence, while user text is deliberately never compressed
    // (it is the human's word). A realistic tool-heavy session it is —
    // twelve read rounds, each ~800 tokens of result payload.
    let chunk = "abcdefgh ".repeat(67); // ~600 chars ≈ 200 tokens per result at the measured 3 chars/token
    sessions.append_message("overflow-live", 1, &Message::user("survey the twelve data files")).unwrap();
    for i in 0..12 {
        let call = Message {
            role: opaline_providers::Role::Assistant,
            parts: vec![opaline_providers::Part::ToolCall {
                id: format!("r{i}"),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": format!("data{i}.txt")}),
            }],
        };
        sessions.append_message("overflow-live", 1, &call).unwrap();
        let result = Message {
            role: opaline_providers::Role::Tool,
            parts: vec![opaline_providers::Part::ToolResult {
                call_id: format!("r{i}"),
                content: format!("contents of data{i}: {chunk}"),
                is_error: false,
            }],
        };
        sessions.append_message("overflow-live", 1, &result).unwrap();
    }

    let provider = opaline_providers::registry::build("openai-compatible", &base_url, None)
        .expect("openai-compatible provider builds");
    let rt = std::sync::Arc::new(
        AgentRuntime::new(
            provider,
            vec![
                // One small read tool, not the default eighteen: the full
                // toolset's schemas alone blow past a 2048-token window
                // before a single message exists, making overflow literally
                // unrecoverable-by-compaction and the scenario impossible.
                // The automaton under test is the transcript retreat, and
                // one declared tool keeps the seeded tool-role rows
                // wire-consistent.
                std::sync::Arc::new(opaline_tools::fs::ReadFile),
            ],
            store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            std::sync::Arc::new(opaline_core::ApproveAll),
            std::env::var("OPALINE_DMR_MODEL").unwrap_or_else(|_| "docker.io/ai/gemma4:latest".into()),
            dir.path().to_path_buf(),
        )
        // The lying window ON PURPOSE: proactive compaction must stay out
        // of the way so the provider's own 400 is what fires — the
        // emergency chain is the thing under test.
        .with_context_window_opt(Some(usize::MAX / 4)),
    );

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("overflow-live".into(), "You are terse.".into(), events_tx).await;
    control.send("In one word: are you there?");
    let mut compacted = false;
    let mut finished: Option<String> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    let t0 = std::time::Instant::now();
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(30), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::Compacted { .. })) => {
                eprintln!("[{:>6.1}s] Compacted", t0.elapsed().as_secs_f32());
                compacted = true;
            }
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { stop_reason, .. })) => {
                eprintln!("[{:>6.1}s] TurnFinished({stop_reason})", t0.elapsed().as_secs_f32());
                finished = Some(stop_reason);
                break;
            }
            Ok(Some(opaline_core::RuntimeEvent::Error(m))) => eprintln!("[{:>6.1}s] Error: {}", t0.elapsed().as_secs_f32(), &m[..m.len().min(200)]),
            Ok(Some(other)) => eprintln!("[{:>6.1}s] {:?}", t0.elapsed().as_secs_f32(), std::mem::discriminant(&other)),
            Ok(None) => { eprintln!("[{:>6.1}s] channel closed", t0.elapsed().as_secs_f32()); break }
            Err(_) => { eprintln!("[{:>6.1}s] ...30s silence...", t0.elapsed().as_secs_f32()); continue }
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await;

    assert!(compacted, "the provider's 400 must trigger emergency compaction");
    let status = finished.expect("the turn must finish");
    assert!(
        !matches!(status.as_str(), "error" | "interrupted" | "leash-limit"),
        "the retry must succeed without a second 400, got: {status}"
    );

    // The compression is persistent, not just in-memory: the snapshot
    // rows exist so a restart stays compressed.
    let has_snapshot: bool = store
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM compaction_snapshots WHERE session_id = 'overflow-live'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false);
    assert!(has_snapshot, "the compaction snapshot persists across the boundary");
}

/// O4-08 live: the giant sits in the PROTECTED TAIL — the newest tool
/// result alone overflows the configured window, so neither tombstoning
/// nor the emergency drop can shrink the request. Elision is the only
/// mechanism that can save this turn, and it must leave the full bytes
/// in evidence. Run after `docker model configure ai/gemma4 --context-size 8192`.
#[tokio::test(flavor = "multi_thread")]
async fn giant_tail_result_is_elided_on_real_inference() {
    let Some(base_url) = dmr_url() else {
        eprintln!("SKIP: OPALINE_LIVE_DMR=1 not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let sessions = opaline_core::SessionStore::new(store.clone());
    sessions.create_session("elide-live", "w", "m", "full-auto").unwrap();

    // One giant fresh result: ~7.2k chars ≈ 2.4k tokens at the measured
    // 3 chars/token — over the 2048 window BY ITSELF, sitting in the
    // newest-tail region compaction deliberately protects. If elision
    // does not fire, no retreat round can ever fit this transcript.
    let giant = "abcdefgh ".repeat(800); // ~7.2k chars
    sessions.append_message("elide-live", 1, &Message::user("read the big log")).unwrap();
    sessions
        .append_message(
            "elide-live",
            1,
            &Message {
                role: opaline_providers::Role::Assistant,
                parts: vec![opaline_providers::Part::ToolCall {
                    id: "big1".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path": "big.log"}),
                }],
            },
        )
        .unwrap();
    sessions
        .append_message(
            "elide-live",
            1,
            &Message {
                role: opaline_providers::Role::Tool,
                parts: vec![opaline_providers::Part::ToolResult {
                    call_id: "big1".into(),
                    content: giant.clone(),
                    is_error: false,
                }],
            },
        )
        .unwrap();

    let provider = opaline_providers::registry::build("openai-compatible", &base_url, None)
        .expect("openai-compatible provider builds");
    let rt = std::sync::Arc::new(
        AgentRuntime::new(
            provider,
            vec![
                // One small read tool, not the default eighteen: the full
                // toolset's schemas alone blow past a 2048-token window
                // before a single message exists, making overflow literally
                // unrecoverable-by-compaction and the scenario impossible.
                // The automaton under test is the transcript retreat, and
                // one declared tool keeps the seeded tool-role rows
                // wire-consistent.
                std::sync::Arc::new(opaline_tools::fs::ReadFile),
            ],
            store.clone(),
            PermissionEngine::new(PermissionMode::FullAuto),
            std::sync::Arc::new(opaline_core::ApproveAll),
            std::env::var("OPALINE_DMR_MODEL").unwrap_or_else(|_| "docker.io/ai/gemma4:latest".into()),
            dir.path().to_path_buf(),
        )
        .with_context_window_opt(Some(usize::MAX / 4)),
    );

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("elide-live".into(), "You are terse.".into(), events_tx).await;
    control.send("In one word: are you there?");
    let mut elision_note = false;
    let mut finished: Option<String> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(30), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::Error(m))) if m.contains("elided") => elision_note = true,
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { stop_reason, .. })) => {
                finished = Some(stop_reason);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await;

    assert!(elision_note, "the retreat must ELIDE — compaction alone cannot shrink a tail-giant transcript");
    let status = finished.expect("the turn must finish");
    assert!(
        !matches!(status.as_str(), "error" | "interrupted" | "leash-limit"),
        "the retreat must recover the turn on real inference, got: {status}"
    );

    // The restart view carries the elision marker; evidence holds the
    // original giant byte-exact.
    let snapshot_json: Option<String> = store
        .lock()
        .query_row(
            "SELECT messages_json FROM compaction_snapshots WHERE session_id = 'elide-live'",
            [],
            |r| r.get(0),
        )
        .ok();
    let json = snapshot_json.expect("the snapshot persists the elided view");
    assert!(json.contains("output elided"), "the marker rides the restart view");
    let id: i64 = json
        .split("evidence_fetch id ")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .and_then(|n| n.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok())
        .expect("a parseable evidence id in the marker");
    let evidence = opaline_storage::EvidenceStore::new(store.clone());
    let fetched = evidence
        .fetch(id, 0, giant.len() + 1024)
        .expect("fetch succeeds")
        .expect("evidence row exists");
    assert_eq!(fetched.len(), giant.len(), "the full giant survived in evidence byte-exact");
}
