//! Transcript self-editing — the Freehand crown — verified end-to-end
//! without a model: a scripted provider drives a turn where a tool edits
//! the projected transcript file mid-turn (exactly what the model does
//! through shell/fs in production), and the NEXT completion request is
//! asserted to carry the edited transcript — the cut content gone, the
//! tail preserved, the harness note present.
//!
//! Unit tests cover the projection machinery's protocol states:
//! unchanged / valid edit / corrupt JSON / broken pairing / revert.

use opaline_core::transcript_edit::{load_edited, AdoptOutcome, TranscriptProjection};
use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode};
use opaline_providers::{CompletionRequest, EventStream, Message, Part, ProviderEvent, Role, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn user(text: &str) -> Message {
    Message::user(text)
}

fn assistant_text(text: &str) -> Message {
    Message::assistant_text(text)
}

fn paired_exchange(id: &str) -> Vec<Message> {
    vec![
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall {
                id: id.into(),
                name: "shell".into(),
                arguments: serde_json::json!({}),
            }],
        },
        Message::tool_result(id, "output", false),
    ]
}

// ---------- unit: the adoption protocol ----------

#[test]
fn unchanged_file_is_a_noop() {
    let dir = tempfile::tempdir().unwrap();
    let history = vec![user("one"), assistant_text("two")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &history);
    match proj.adopt_if_edited(&history) {
        AdoptOutcome::Unchanged => {}
        _ => panic!("an untouched file must not adopt"),
    }
}

#[test]
fn valid_edit_is_adopted_with_tail_preserved() {
    let dir = tempfile::tempdir().unwrap();
    // File-time state: three messages. Since the write, two more landed
    // (the edit command's own result, a meter line) — they are the tail.
    let at_write = vec![user("keep-me"), assistant_text("drop-me"), user("drop-me-too")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &at_write);
    let mut current = at_write.clone();
    current.push(user("tail-meter-line"));
    current.push(user("tail-edit-result"));

    // The edit: truncate the file to the first message only.
    let edited = serde_json::json!({"messages": [serde_json::to_value(user("keep-me")).unwrap()]});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();

    match proj.adopt_if_edited(&current) {
        AdoptOutcome::Adopted { messages, note } => {
            // first + two tail — the cut middle is gone
            assert_eq!(messages.len(), 3, "edited prefix + preserved tail, got {messages:?}");
            let texts: Vec<String> = messages
                .iter()
                .flat_map(|m| m.parts.iter())
                .filter_map(|p| match p {
                    Part::Text { text } => Some(text.clone()),
                    _ => None,
                })
                .collect();
            assert!(texts.iter().any(|t| t.contains("keep-me")));
            assert!(!texts.iter().any(|t| t.contains("drop-me")), "the edit's cut must be honored: {texts:?}");
            assert!(texts.iter().any(|t| t.contains("tail-meter-line")), "the tail must survive: {texts:?}");
            assert!(note.contains("edited transcript"), "the note announces the adoption");
        }
        _ => panic!("a valid edit must adopt"),
    }
}

#[test]
fn corrupt_json_is_rejected_and_memory_survives() {
    let dir = tempfile::tempdir().unwrap();
    let history = vec![user("one")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &history);
    std::fs::write(proj.file_path(), "{ this is not json").unwrap();
    match proj.adopt_if_edited(&history) {
        AdoptOutcome::Invalid { note } => {
            assert!(note.contains("could not be loaded"), "the note explains, got: {note}");
        }
        _ => panic!("corrupt JSON must not adopt"),
    }
}

#[test]
fn broken_tool_pairing_is_rejected_structurally() {
    let dir = tempfile::tempdir().unwrap();
    let mut base = vec![user("start")];
    base.extend(paired_exchange("c1"));
    let mut proj = TranscriptProjection::open(dir.path(), "s", &base);

    // The edit drops the RESULT but keeps the CALL — a wire-level 400
    // on strict providers, caught here for free.
    let mut broken = vec![serde_json::to_value(user("start")).unwrap()];
    broken.push(serde_json::to_value(&base[1]).unwrap()); // the call, orphaned
    let edited = serde_json::json!({"messages": broken});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();

    match proj.adopt_if_edited(&base) {
        AdoptOutcome::Invalid { note } => {
            assert!(note.contains("has no result"), "pairing violation named, got: {note}");
        }
        _ => panic!("a pairing-breaking edit must not adopt"),
    }
}

#[test]
fn clean_pair_drop_is_adopted() {
    let dir = tempfile::tempdir().unwrap();
    let mut base = vec![user("start")];
    base.extend(paired_exchange("c1"));
    let mut proj = TranscriptProjection::open(dir.path(), "s", &base);

    // Dropping BOTH call and result is a legitimate context trim.
    let edited = serde_json::json!({"messages": [serde_json::to_value(user("start")).unwrap()]});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();

    match proj.adopt_if_edited(&base) {
        AdoptOutcome::Adopted { messages, .. } => {
            assert_eq!(messages.len(), 1, "the whole pair is gone");
        }
        _ => panic!("a clean pair drop must adopt"),
    }
}

#[test]
fn revert_restores_the_last_accepted_state() {
    let dir = tempfile::tempdir().unwrap();
    let accepted = vec![user("accepted-state")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &accepted);

    // Adopt an edit — provisional until the API accepts it.
    let edited = serde_json::json!({"messages": [serde_json::to_value(user("edited-state")).unwrap()]});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();
    let adopted = match proj.adopt_if_edited(&accepted) {
        AdoptOutcome::Adopted { messages, .. } => messages,
        _ => panic!("setup adoption must succeed"),
    };
    assert!(proj.edited_pending, "the edit is provisional until accepted");

    // The API rejects: revert yields the pre-edit state.
    let restored = proj.revert_to_last_good(&adopted);
    let text = restored[0].parts.iter().find_map(|p| match p {
        Part::Text { text } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(text, Some("accepted-state"), "revert must restore the last ACCEPTED transcript");
    assert!(!proj.edited_pending);
    drop(adopted);
}

#[test]
fn confirmed_edit_becomes_the_new_revert_target() {
    let dir = tempfile::tempdir().unwrap();
    let accepted = vec![user("original")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &accepted);

    let edited = serde_json::json!({"messages": [serde_json::to_value(user("edited")).unwrap()]});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();
    let adopted = match proj.adopt_if_edited(&accepted) {
        AdoptOutcome::Adopted { messages, .. } => messages,
        _ => panic!("setup adoption must succeed"),
    };
    proj.confirm_accepted(&adopted);
    assert!(!proj.edited_pending);

    // A later rejection now reverts to the EDITED state, not the original.
    let restored = proj.revert_to_last_good(&[]);
    let text = restored[0].parts.iter().find_map(|p| match p {
        Part::Text { text } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(text, Some("edited"), "a confirmed edit is the new baseline");
}

#[test]
fn load_edited_roundtrips_a_valid_projection() {
    let dir = tempfile::tempdir().unwrap();
    let history = vec![user("persisted")];
    let proj = TranscriptProjection::open(dir.path(), "s", &history);
    let loaded = load_edited(proj.file_path()).expect("a just-written projection loads");
    assert_eq!(loaded.len(), 1);

    // Corrupt files load nothing — the store rebuild wins.
    std::fs::write(proj.file_path(), "garbage").unwrap();
    assert!(load_edited(proj.file_path()).is_none());
}

// ---------- integration: the live loop adopts mid-turn ----------

struct CaptureProvider {
    calls: AtomicUsize,
    /// Message-count and full-text snapshots of every request — the wire
    /// truth about what the model would have seen. Arc-shared so the
    /// WireStrict wrapper can OWN the provider while the test keeps the log.
    requests: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl opaline_providers::Provider for CaptureProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let snapshot: String = req
            .messages
            .iter()
            .flat_map(|m| m.parts.iter())
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                Part::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.requests.lock().unwrap().push(snapshot);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let events = match call {
            0 => vec![
                ProviderEvent::ToolCallStart { index: 0, id: "n1".into(), name: "noop".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ],
            1 => vec![
                ProviderEvent::ToolCallStart { index: 0, id: "e1".into(), name: "editor".into() },
                ProviderEvent::ToolCallArgsDelta { index: 0, delta: "{}".into() },
                ProviderEvent::ToolCallEnd { index: 0 },
                ProviderEvent::Done { stop_reason: "tool_use".into() },
            ],
            _ => vec![
                ProviderEvent::TextDelta("done".into()),
                ProviderEvent::Done { stop_reason: "end_turn".into() },
            ],
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        "capture-scripted"
    }
}

struct Noop;

#[async_trait::async_trait]
impl Tool for Noop {
    fn name(&self) -> &'static str {
        "noop"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "noop".into(),
            description: "does nothing, leaves a marker".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput {
            content: "NOOP-MARKER-777".into(),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

/// The stand-in for what the MODEL does through shell in production:
/// rewrite the transcript file, cutting everything past the first message.
struct Editor;

#[async_trait::async_trait]
impl Tool for Editor {
    fn name(&self) -> &'static str {
        "editor"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "editor".into(),
            description: "truncates the transcript projection".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }
    async fn execute(&self, _args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        // Same path arithmetic the runtime uses — cwd + session are what
        // a tool honestly knows; no privileged channel into the runtime.
        let file = ctx
            .cwd
            .join(".opaline")
            .join(format!("transcript-{}.json", ctx.session_id));
        let body = std::fs::read_to_string(&file)?;
        let mut v: serde_json::Value = serde_json::from_str(&body)?;
        if let Some(arr) = v.get_mut("messages").and_then(|m| m.as_array_mut()) {
            arr.truncate(1);
        }
        std::fs::write(&file, serde_json::to_string_pretty(&v)?)?;
        Ok(ToolOutput {
            content: "transcript truncated".into(),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_turn_edit_is_adopted_into_the_next_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn opaline_providers::Provider> = Arc::new(opaline_providers::WireStrict::new(CaptureProvider {
        calls: AtomicUsize::new(0),
        requests: log.clone(),
    }));
    let rt = AgentRuntime::new(
        provider.clone(),
        vec![Arc::new(Noop), Arc::new(Editor)],
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    )
    .with_transcript_editing(true);
    let rt = Arc::new(rt);

    opaline_core::SessionStore::new(store.clone())
        .create_session("edit-session", "w", "m", "full-auto")
        .unwrap();
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = rt.run("edit-session".into(), "system".into(), events_tx).await;
    control.send("go");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if std::time::Instant::now() > deadline {
            panic!("turn never finished");
        }
        if let Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) =
            tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await
        {
            break;
        }
    }
    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;

    let requests = log.lock().unwrap();
    assert!(requests.len() >= 3, "three completions expected, got {}", requests.len());

    // Request 2 (index 1) — the one that triggers the edit — still sees
    // the noop marker: the edit hasn't happened yet.
    assert!(
        requests[1].contains("NOOP-MARKER-777"),
        "pre-edit request carries the full transcript"
    );

    // Request 3 (index 2) — post-adoption: the noop exchange was cut by
    // the edit, so its marker must be GONE from the wire even though it
    // happened in this very turn.
    let post = &requests[2];
    assert!(
        !post.contains("NOOP-MARKER-777"),
        "the edit's cut must reach the wire — marker still present:\n{post}"
    );
    assert!(
        post.contains("loaded your edited transcript"),
        "the adoption note must ride the transcript:\n{post}"
    );
    assert!(
        post.contains("transcript truncated"),
        "the tail — the edit's own tool result — must survive the edit:\n{post}"
    );
    assert!(post.contains("go"), "the kept first message survives:\n{post}");
}

#[test]
fn revert_preserves_physically_executed_tool_results() {
    // The crown invariant: a revert rewrites the transcript BACK, never
    // sideways. The tool result that physically ran after the edit was
    // adopted is a fact of the world — dropping it teaches the transcript
    // to lie about what happened.
    let dir = tempfile::tempdir().unwrap();
    let accepted = vec![user("original")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &accepted);

    let edited = serde_json::json!({"messages": [serde_json::to_value(user("edited-state")).unwrap()]});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();
    let mut live = match proj.adopt_if_edited(&accepted) {
        AdoptOutcome::Adopted { messages, .. } => messages,
        _ => panic!("setup adoption must succeed"),
    };

    // A tool physically executes after adoption — a file got written
    // somewhere, reality changed. This MUST survive any revert.
    live.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall {
            id: "call-real".into(),
            name: "write_file".into(),
            arguments: "{}".into(),
        }],
    });
    live.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            call_id: "call-real".into(),
            content: "file written: /etc/proof".into(),
            is_error: false,
        }],
    });

    let restored = proj.revert_to_last_good(&live);
    let has_proof = restored.iter().any(|m| {
        m.parts.iter().any(|p| matches!(p, Part::ToolResult { content, .. } if content.contains("/etc/proof")))
    });
    assert!(has_proof, "the executed tool result must survive the revert — it is reality, not edit");
    let has_original = restored.iter().any(|m| {
        m.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "original"))
    });
    assert!(has_original, "the last accepted state is still the revert base");
}

#[test]
fn merged_validation_rejects_tail_orphaning_deletions() {
    // The structural hole the merge-order fix closes: the model deletes a
    // call from the edited prefix while its result sits in the unwritten
    // tail — a pre-merge check validates each piece separately and both
    // look fine; the merged whole is wire-illegal.
    let dir = tempfile::tempdir().unwrap();
    // Baseline: a call+result pair in the transcript.
    let baseline = vec![
        user("start"),
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "c1".into(), name: "read_file".into(), arguments: "{}".into() }],
        },
    ];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &baseline);

    // The tail: c1's result landed AFTER the projection write — the exact
    // mid-flight state of a real turn.
    let mut live = baseline.clone();
    live.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult { call_id: "c1".into(), content: "data".into(), is_error: false }],
    });

    // The edit deletes the assistant message carrying call c1 — with the
    // result in the tail, the merged transcript orphans it.
    let edited = serde_json::json!({"messages": [serde_json::to_value(user("start")).unwrap()]});
    std::fs::write(proj.file_path(), serde_json::to_string_pretty(&edited).unwrap()).unwrap();
    match proj.adopt_if_edited(&live) {
        AdoptOutcome::Invalid { note } => {
            assert!(note.contains("wire grammar") || note.contains("c1"), "the orphan is named: {note}");
        }
        AdoptOutcome::Adopted { .. } => panic!("a tail-orphaning edit must NOT be adopted"),
        AdoptOutcome::Unchanged => panic!("the edit exists — unchanged is impossible"),
    }
}

#[test]
fn rejected_edits_are_preserved_on_disk() {
    // The model's edit is her work product: rejection must not silently
    // clobber it with the next projection write. The copy is named in the
    // note so she can read what the validator saw.
    let dir = tempfile::tempdir().unwrap();
    let accepted = vec![user("x")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &accepted);

    std::fs::write(proj.file_path(), "this is not json at all").unwrap();
    let note = match proj.adopt_if_edited(&accepted) {
        AdoptOutcome::Invalid { note } => note,
        _ => panic!("unparseable must reject"),
    };
    assert!(note.contains("rejected-"), "the note names the preservation file: {note}");
    let rejected: Vec<_> = std::fs::read_dir(dir.path().join(".opaline"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("rejected-"))
        .collect();
    assert_eq!(rejected.len(), 1, "exactly one preservation copy on disk");
    let body = std::fs::read_to_string(rejected[0].path()).unwrap();
    assert_eq!(body, "this is not json at all", "the copy is byte-exact her edit");
}


#[test]
fn watermark_roundtrips_through_the_projection_file() {
    let dir = tempfile::tempdir().unwrap();
    let history = vec![user("stamped")];
    let mut proj = TranscriptProjection::open(dir.path(), "s", &history);
    proj.write_stamped(&history, Some(4242)).unwrap();
    let (loaded, watermark) = opaline_core::transcript_edit::load_edited_with_meta(proj.file_path())
        .expect("stamped projection loads");
    assert_eq!(watermark, Some(4242), "the watermark survives the roundtrip");
    assert_eq!(loaded.len(), 1);
}
