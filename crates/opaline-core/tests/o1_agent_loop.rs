//! O1 regression suite: wire-level correctness of the agent loop.
//!
//! Contract under test:
//! 1. Malformed tool-call JSON never executes — the tool sees nothing,
//!    the transcript carries an honest error result. (O1-03)
//! 2. Schema-invalid arguments (missing required, wrong primitive type)
//!    are refused before execution with a repairable error. (O1-03)
//! 3. A steer typed during a text-only final answer joins the SAME turn —
//!    the model answers it in a follow-up iteration instead of a fresh
//!    turn afterwards. (O1-09)
//! 4. Parallel read batches: results land in strict batch order while
//!    execution overlaps — wall-clock proves concurrency. (O1-11)
//! 5. An interrupted turn closes with status 'interrupted' in SQLite,
//!    never a lying 'done'. (O1-07)
//! 6. A corrupt transcript row is skipped loudly — partial memory with
//!    a warning instead of silent total amnesia. (O1-08)
//! 7. WireStrict integration: a 3-call batch whose middle tool emits an
//!    image must reach the provider wire-grammatical on every request —
//!    the strict wrapper errors the turn otherwise. (O1-01/O1-02)
//! 8. Two failing quality gates consume ONE repair round, not two —
//!    the leash counts rounds, not hooks. (O1-10)

use opaline_core::{AgentRuntime, HookSet, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, Message, Part, ProviderEvent, ToolSpec, WireStrict};
use futures::StreamExt as _;
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---------- shared fixtures ----------

/// Records every execution. Sleeps `delay` per call so concurrency is
/// measurable in wall-clock.
struct Probe {
    delay: std::time::Duration,
    executions: Mutex<Vec<(String, std::time::Instant, std::time::Instant)>>,
}

impl Probe {
    fn new(delay_ms: u64) -> Arc<Self> {
        Arc::new(Probe {
            delay: std::time::Duration::from_millis(delay_ms),
            executions: Mutex::new(Vec::new()),
        })
    }
    fn count(&self) -> usize {
        self.executions.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl Tool for Probe {
    fn name(&self) -> &'static str {
        "probe"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "probe".into(),
            description: "test probe".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "count": {"type": "integer"}
                },
                "required": ["path"]
            }),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let start = std::time::Instant::now();
        tokio::time::sleep(self.delay).await;
        let end = std::time::Instant::now();
        let marker = args.get("path").and_then(Value::as_str).unwrap_or("?").to_string();
        self.executions.lock().unwrap().push((marker.clone(), start, end));
        Ok(ToolOutput {
            content: format!("probe-result-{marker}"),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

/// A provider scripted per-test by a closure over the call index.
struct ScriptProvider {
    calls: AtomicUsize,
    script: Box<dyn Fn(usize) -> Vec<ProviderEvent> + Send + Sync>,
    seen: Mutex<Vec<Vec<Message>>>,
}

impl ScriptProvider {
    fn new(script: impl Fn(usize) -> Vec<ProviderEvent> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(ScriptProvider { calls: AtomicUsize::new(0), script: Box::new(script), seen: Mutex::new(Vec::new()) })
    }
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ScriptProvider {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(req.messages.clone());
        let events = (self.script)(call);
        Ok(Box::pin(futures::stream::iter(events)))
    }
    fn name(&self) -> &str {
        "script"
    }
}

fn tool_call_events(calls: &[(&str, &str, &str)], stop: &str) -> Vec<ProviderEvent> {
    let mut events = Vec::new();
    for (index, (id, name, args)) in calls.iter().enumerate() {
        events.push(ProviderEvent::ToolCallStart { index, id: id.to_string(), name: name.to_string() });
        events.push(ProviderEvent::ToolCallArgsDelta { index, delta: args.to_string() });
        events.push(ProviderEvent::ToolCallEnd { index });
    }
    events.push(ProviderEvent::Done { stop_reason: stop.into() });
    events
}

fn text_events(text: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextDelta(text.into()),
        ProviderEvent::Done { stop_reason: "end_turn".into() },
    ]
}

fn runtime(
    provider: Arc<dyn opaline_providers::Provider>,
    tools: Vec<Arc<dyn Tool>>,
    dir: &std::path::Path,
) -> (Arc<AgentRuntime>, opaline_storage::Store) {
    let store = opaline_storage::Store::open(dir).unwrap();
    let rt = AgentRuntime::new(
        provider,
        tools,
        store.clone(),
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.to_path_buf(),
    );
    (Arc::new(rt), store)
}

/// Drive one turn to completion, return the finished seq numbers seen.
async fn drive_turn(
    rt: Arc<AgentRuntime>,
    session: &str,
    input: &str,
) -> (opaline_core::ConversationControl, tokio::sync::mpsc::UnboundedReceiver<opaline_core::RuntimeEvent>) {
    let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, _handle) = rt.run(session.into(), "system".into(), events_tx).await;
    control.send(input);
    (control, events_rx)
}

/// Collect events until `n` TurnFinished arrive or the deadline passes.
async fn collect_turns(
    events_rx: &mut tokio::sync::mpsc::UnboundedReceiver<opaline_core::RuntimeEvent>,
    n: usize,
    secs: u64,
) -> Vec<opaline_core::RuntimeEvent> {
    let mut out = Vec::new();
    let mut finished = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while finished < n && std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await {
            Ok(Some(ev)) => {
                if matches!(ev, opaline_core::RuntimeEvent::TurnFinished { .. }) {
                    finished += 1;
                }
                out.push(ev);
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    out
}

fn transcript(store: &opaline_storage::Store, session: &str) -> Vec<Message> {
    SessionStore::new(store.clone()).load_messages(session).unwrap()
}

fn tool_result_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

// ---------- O1-03: malformed / schema-invalid arguments never execute ----------

#[tokio::test(flavor = "multi_thread")]
async fn malformed_json_args_never_execute() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::new(0);
    let provider = ScriptProvider::new(|call| {
        if call == 0 {
            // Arguments truncated mid-string — not valid JSON at all.
            tool_call_events(&[("c1", "probe", "{\"path\": \"unterminated")], "tool_use")
        } else {
            text_events("done")
        }
    });
    let (rt, store) = runtime(provider.clone(), vec![probe.clone() as Arc<dyn Tool>], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;
    collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    assert_eq!(probe.count(), 0, "malformed arguments must NEVER execute the tool");
    let results = tool_result_texts(&transcript(&store, "s"));
    assert!(
        results.iter().any(|r| r.contains("malformed tool arguments") && r.contains("NOT executed")),
        "honest error result in transcript: {results:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_validation_refuses_missing_required_and_wrong_type() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::new(0);
    let provider = ScriptProvider::new(|call| {
        if call == 0 {
            tool_call_events(
                &[
                    ("c1", "probe", "{\"count\": 3}"),              // missing required path
                    ("c2", "probe", "{\"path\": \"x\", \"count\": \"5\"}"), // count stringly-typed
                ],
                "tool_use",
            )
        } else {
            text_events("done")
        }
    });
    let (rt, store) = runtime(provider.clone(), vec![probe.clone() as Arc<dyn Tool>], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;
    collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    assert_eq!(probe.count(), 0, "schema-invalid calls must not execute");
    let results = tool_result_texts(&transcript(&store, "s"));
    assert!(
        results.iter().any(|r| r.contains("missing required field 'path'")),
        "missing-required error names the field: {results:?}"
    );
    assert!(
        results.iter().any(|r| r.contains("count") && r.contains("string")),
        "wrong-type error names the field and actual type: {results:?}"
    );
    // Both refusals recorded — pairing intact for every call.
    assert_eq!(results.len(), 2, "every call answered: {results:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn valid_args_still_execute_normally() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::new(0);
    let provider = ScriptProvider::new(|call| {
        if call == 0 {
            tool_call_events(&[("c1", "probe", "{\"path\": \"alpha\", \"count\": 5}")], "tool_use")
        } else {
            text_events("done")
        }
    });
    let (rt, store) = runtime(provider.clone(), vec![probe.clone() as Arc<dyn Tool>], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;
    collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    assert_eq!(probe.count(), 1, "a valid call executes exactly once");
    let results = tool_result_texts(&transcript(&store, "s"));
    assert!(results.iter().any(|r| r == "probe-result-alpha"), "real result recorded: {results:?}");
}

// ---------- O1-09: steer during a text-only answer joins the same turn ----------

#[tokio::test(flavor = "multi_thread")]
async fn steer_during_text_answer_continues_the_same_turn() {
    let dir = tempfile::tempdir().unwrap();
    // First completion: text only, no tools. If a steer is already in the
    // inbox when the answer ends, the turn must iterate — completion two
    // carries the steering in its context.
    let provider = ScriptProvider::new(|call| {
        if call == 0 {
            text_events("initial answer")
        } else {
            text_events("steered answer")
        }
    });
    let (rt, store) = runtime(provider.clone(), vec![], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "question one").await;

    // Wait for the first text delta — the turn is now mid-answer — THEN steer.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut steered = false;
    let mut finished_seqs = Vec::new();
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::TextDelta(_))) if !steered => {
                control.send("actually, also answer this");
                steered = true;
            }
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { seq, .. })) => {
                finished_seqs.push(seq);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    drop(control);

    assert!(steered, "the steer was sent mid-answer");
    assert_eq!(provider.call_count(), 2, "the steer produced a SECOND completion inside the turn");
    assert_eq!(finished_seqs, vec![1], "everything happened inside ONE turn — no fresh turn afterwards");
    let second = provider.seen.lock().unwrap().get(1).cloned().expect("second completion observed");
    let carries_steer = second.iter().flat_map(|m| m.parts.iter()).any(|p| matches!(p, Part::Text { text } if text.contains("actually, also answer this")));
    assert!(carries_steer, "the second completion's context contains the steering text");
}

// ---------- O1-11: parallel read batches ----------

#[tokio::test(flavor = "multi_thread")]
async fn parallel_reads_overlap_and_results_keep_batch_order() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::new(300);
    let provider = ScriptProvider::new(|call| {
        if call == 0 {
            tool_call_events(
                &[
                    ("c1", "probe", "{\"path\": \"first\"}"),
                    ("c2", "probe", "{\"path\": \"second\"}"),
                    ("c3", "probe", "{\"path\": \"third\"}"),
                ],
                "tool_use",
            )
        } else {
            text_events("done")
        }
    });
    let (rt, store) = runtime(provider.clone(), vec![probe.clone() as Arc<dyn Tool>], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();

    let started = std::time::Instant::now();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;
    collect_turns(&mut events_rx, 1, 15).await;
    let elapsed = started.elapsed();
    drop(control);

    assert_eq!(probe.count(), 3, "all three reads executed");
    // Serial execution costs ≥900ms of probe time alone; parallel caps at
    // roughly one probe duration plus scheduling noise.
    assert!(
        elapsed < std::time::Duration::from_millis(800),
        "wall-clock proves overlap: {elapsed:?} for three 300ms reads"
    );
    // Ordering: the transcript records results strictly in batch order
    // regardless of completion order.
    let results = tool_result_texts(&transcript(&store, "s"));
    let positions: Vec<usize> = ["first", "second", "third"]
        .iter()
        .map(|marker| {
            results
                .iter()
                .position(|r| r == &format!("probe-result-{marker}"))
                .unwrap_or(usize::MAX)
        })
        .collect();
    assert!(
        positions[0] < positions[1] && positions[1] < positions[2],
        "results in strict batch order: {results:?}"
    );
    // Overlap proof beyond wall-clock: execution intervals intersect.
    let execs = probe.executions.lock().unwrap();
    let overlap = execs.iter().any(|(_, s1, e1)| {
        execs.iter().any(|(_, s2, e2)| s1 < e2 && s2 < e1 && !std::ptr::eq(s1, s2))
    });
    assert!(overlap, "execution intervals must overlap: {:?}", execs.iter().map(|(m, s, e)| (m.clone(), s.elapsed(), e.elapsed())).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_batch_write_calls_stay_sequential() {
    // A batch containing a Write-risk call must NOT take the parallel
    // path at all — write ordering is semantic.
    struct Writer;
    #[async_trait::async_trait]
    impl Tool for Writer {
        fn name(&self) -> &'static str {
            "writer"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "writer".into(),
                description: "write probe".into(),
                parameters: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            }
        }
        fn risk(&self, _args: &Value) -> RiskClass {
            RiskClass::Write
        }
        async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput { content: "written".into(), evidence: None, is_error: false, images: Vec::new() })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::new(150);
    let provider = ScriptProvider::new(|call| {
        if call == 0 {
            tool_call_events(
                &[
                    ("c1", "probe", "{\"path\": \"r1\"}"),
                    ("c2", "writer", "{\"path\": \"w1\"}"),
                    ("c3", "probe", "{\"path\": \"r2\"}"),
                ],
                "tool_use",
            )
        } else {
            text_events("done")
        }
    });
    let (rt, store) = runtime(provider.clone(), vec![probe.clone() as Arc<dyn Tool>, Arc::new(Writer)], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;
    collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    // Every call answered exactly once, in batch order — the sequential
    // path is the only one that can produce that for mixed risk.
    let results = tool_result_texts(&transcript(&store, "s"));
    assert_eq!(results.len(), 3, "all three answered: {results:?}");
    assert!(results[0].contains("r1") && results[1].contains("written") && results[2].contains("r2"), "batch order: {results:?}");
}

// ---------- O1-07: honest interrupted status ----------

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_turn_closes_as_interrupted_not_done() {
    let dir = tempfile::tempdir().unwrap();
    // The provider streams a delta then silence forever — the interrupt
    // must break the parked read, and the close status must be honest.
    struct HangingProvider;
    #[async_trait::async_trait]
    impl opaline_providers::Provider for HangingProvider {
        async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
            let stream = futures::stream::iter(vec![ProviderEvent::TextDelta("start".into())])
                .chain(futures::stream::pending());
            Ok(Box::pin(stream))
        }
        fn name(&self) -> &str {
            "hanging"
        }
    }

    let (rt, store) = runtime(Arc::new(HangingProvider), vec![], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;

    // Wait for the first delta — the stream is now parked mid-read — then Stop.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut interrupted_seen = false;
    let interrupt_sent_at;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::TextDelta(_))) => {
                control.interrupt();
                interrupt_sent_at = std::time::Instant::now();
                break;
            }
            Ok(Some(_)) => {}
            _ => {
                if std::time::Instant::now() > deadline {
                    panic!("never saw the first delta");
                }
            }
        }
    }
    // The parked stream must die fast — the select on the interrupt flag
    // fires at the next await, not after a socket timeout that does not exist.
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) => {
                interrupted_seen = true;
                break;
            }
            Ok(Some(opaline_core::RuntimeEvent::Interrupted)) => {}
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let reaction = interrupt_sent_at.elapsed();
    drop(control);

    assert!(interrupted_seen, "the interrupted turn still finishes — honestly");
    assert!(reaction < std::time::Duration::from_secs(2), "Stop breaks the parked stream in <2s, took {reaction:?}");

    // The DB record tells the truth.
    let conn = store.lock();
    let status: String = conn
        .query_row("SELECT status FROM turns WHERE session_id = 's' AND seq = 1", [], |r| r.get(0))
        .expect("turn row exists");
    assert_eq!(status, "interrupted", "SQLite records the honest status, not a lying 'done'");
}

// ---------- O1-08: resilient history loading ----------

#[test]
fn corrupt_row_is_skipped_loudly_not_amnesiac() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let sessions = SessionStore::new(store.clone());
    sessions.create_session("s", "w", "m", "full-auto").unwrap();
    sessions.open_turn("s", 1).unwrap();
    sessions.append_message("s", 1, &Message::user("first — valid")).unwrap();
    sessions.append_message("s", 1, &Message::user("third — valid")).unwrap();

    // Corrupt the FIRST row's parts JSON directly in the database.
    store
        .lock()
        .execute(
            "UPDATE messages SET parts = '{\"not valid json' WHERE id = (SELECT MIN(id) FROM messages WHERE session_id = 's')",
            [],
        )
        .unwrap();

    let (rows, problems) = sessions.load_messages_resilient("s").unwrap();
    assert_eq!(rows.len(), 1, "the intact row survives: corruption costs one row, not the session");
    assert_eq!(problems.len(), 1, "the loss is named exactly");
    assert!(problems[0].contains("dropped"), "problem text is honest: {}", problems[0]);
    let surviving_text = rows[0].0.parts.iter().find_map(|p| match p {
        Part::Text { text } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(surviving_text.as_deref(), Some("third — valid"));
}

// ---------- O1-01/02: WireStrict integration ----------

#[tokio::test(flavor = "multi_thread")]
async fn wire_strict_accepts_vision_batch_transcripts() {
    // The canonical wire-breaker: a 3-call batch whose middle tool emits
    // an image — the image note lands mid-batch in canonical history and
    // ONLY normalization keeps the wire legal. WireStrict errors the turn
    // on any violation, so completing two completions proves every request
    // was grammatical.
    struct Camera;
    #[async_trait::async_trait]
    impl Tool for Camera {
        fn name(&self) -> &'static str {
            "camera"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "camera".into(),
                description: "captures".into(),
                parameters: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            }
        }
        fn risk(&self, _args: &Value) -> RiskClass {
            RiskClass::Read
        }
        async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput {
                content: "captured".into(),
                evidence: None,
                is_error: false,
                images: vec![("image/png".into(), "aGVsbG8=".into())],
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::new(0);
    let inner = ScriptProvider::new(|call| {
        if call == 0 {
            tool_call_events(
                &[
                    ("c1", "probe", "{\"path\": \"before\"}"),
                    ("c2", "camera", "{\"path\": \"shot\"}"),
                    ("c3", "probe", "{\"path\": \"after\"}"),
                ],
                "tool_use",
            )
        } else {
            text_events("done")
        }
    });
    let strict = Arc::new(WireStrict::new(inner));
    let (rt, store) = runtime(strict, vec![probe as Arc<dyn Tool>, Arc::new(Camera)], dir.path());
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;
    let events = collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    let errors: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            opaline_core::RuntimeEvent::Error(msg) => Some(msg.clone()),
            _ => None,
        })
        .collect();
    assert!(
        errors.iter().all(|e| !e.contains("wire-grammar violation")),
        "no request may violate the wire grammar: {errors:?}"
    );
    let finished = events.iter().any(|e| matches!(e, opaline_core::RuntimeEvent::TurnFinished { .. }));
    assert!(finished, "the turn completed — normalization repaired the image interleave");
}

// ---------- O1-10: quality gates count repair rounds, not failing hooks ----------

fn failing_gate(tag: &str) -> String {
    if cfg!(windows) {
        format!("echo error in {tag} & exit /b 1")
    } else {
        format!("echo 'error in {tag}'; exit 1")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_failing_gates_consume_one_repair_round_not_two() {
    // The counting bug: quality_chain incremented PER FAILING HOOK, so two
    // red gates on the first turn ate the entire two-round budget at once
    // and the leash fired after a SINGLE repair round. Correct behavior:
    // original turn + round 1 + round 2 = 3 completions before the leash,
    // exactly as with one gate.
    let dir = tempfile::tempdir().unwrap();
    let opaline = dir.path().join(".opaline");
    std::fs::create_dir_all(&opaline).unwrap();
    std::fs::write(
        opaline.join("hooks.json"),
        serde_json::to_string(&serde_json::json!({
            "turn-complete": [
                { "command": failing_gate("gate-a"), "inject": true },
                { "command": failing_gate("gate-b"), "inject": true }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut hooks = HookSet::default();
    hooks.absorb(&opaline.join("hooks.json"));

    let provider = ScriptProvider::new(|_| text_events("acknowledged"));
    let store = opaline_storage::Store::open(dir.path()).unwrap();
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
    control.send("do the work");

    let mut turns_finished = 0;
    let mut leash_error = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while !(turns_finished >= 3 && leash_error) && std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_secs(3), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) => turns_finished += 1,
            Ok(Some(opaline_core::RuntimeEvent::Error(e))) if e.contains("quality gate still failing") => leash_error = true,
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }

    assert_eq!(
        provider.call_count(),
        3,
        "original + two repair rounds — two simultaneous gates are ONE round each time, got {} completions",
        provider.call_count()
    );
    assert!(leash_error, "the leash fires only after two full repair rounds");
    drop(control);
}

// ---------- O1-06: idle stream timeout is a retryable transport failure ----------

#[tokio::test(flavor = "multi_thread")]
async fn idle_stream_dies_as_dead_connection_instead_of_hanging_forever() {
    // A stream that goes silent mid-completion is a dead connection, not
    // deep thought: the idle timeout must surface it as a retryable
    // transport failure and the turn must end loudly — not park forever
    // the way it did when body reads carried no timeout at all.
    struct SilentProvider {
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl opaline_providers::Provider for SilentProvider {
        async fn stream_completion(&self, _req: CompletionRequest) -> anyhow::Result<EventStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // One delta, then eternal silence: the wedged-socket shape.
            let stream = futures::stream::iter(vec![ProviderEvent::TextDelta("start".into())])
                .chain(futures::stream::pending());
            Ok(Box::pin(stream))
        }
        fn name(&self) -> &str {
            "silent"
        }
    }

    let provider = Arc::new(SilentProvider { calls: AtomicUsize::new(0) });
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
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
        .with_stream_idle_timeout(std::time::Duration::from_secs(1)),
    );
    SessionStore::new(store.clone()).create_session("s", "w", "m", "full-auto").unwrap();
    let (control, mut events_rx) = drive_turn(rt, "s", "go").await;

    let mut saw_idle_error = false;
    let mut saw_terminal = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline && !saw_terminal {
        match tokio::time::timeout(std::time::Duration::from_secs(4), events_rx.recv()).await {
            Ok(Some(opaline_core::RuntimeEvent::Error(e))) => {
                if e.contains("idle") || e.contains("provider error") {
                    saw_idle_error = true;
                }
                if e.contains("provider error") {
                    saw_terminal = true;
                }
            }
            Ok(Some(opaline_core::RuntimeEvent::TurnFinished { .. })) => saw_terminal = true,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    drop(control);

    assert!(saw_idle_error, "the idle death surfaces as an error event, not silence");
    // The retry budget is finite: after MAX_STREAM_RETRIES the turn fails
    // loudly — the provider saw 1 + 2 attempts, never an infinite loop.
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3, "initial + two retries, then loud failure");
}

// ---------- overflow retry: the emergency path must send the COMPACTED transcript ----------

#[tokio::test(flavor = "multi_thread")]
async fn overflow_retry_carries_the_compacted_transcript_not_the_original() {
    // The double-failure bug: the connect-time overflow retry reused the
    // ORIGINAL request — the same oversized transcript the provider just
    // rejected. Regression lock: after compaction, the retry must carry
    // tombstones where the bulky middle used to be.
    struct OverflowOnce {
        calls: AtomicUsize,
        seen_sizes: Mutex<Vec<usize>>,
        saw_tombstone: Mutex<bool>,
    }
    #[async_trait::async_trait]
    impl opaline_providers::Provider for OverflowOnce {
        async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let total: usize = req
                .messages
                .iter()
                .flat_map(|m| m.parts.iter())
                .map(|p| match p {
                    Part::Text { text } => text.len(),
                    Part::ToolResult { content, .. } => content.len(),
                    _ => 0,
                })
                .sum();
            self.seen_sizes.lock().unwrap().push(total);
            let tombstoned = req.messages.iter().flat_map(|m| m.parts.iter()).any(|p| {
                matches!(p, Part::Text { text } if text.contains("[compacted]"))
            });
            if tombstoned {
                *self.saw_tombstone.lock().unwrap() = true;
            }
            if call == 0 {
                anyhow::bail!("context length exceeded: maximum context window reached")
            }
            Ok(Box::pin(futures::stream::iter(text_events("recovered"))))
        }
        fn name(&self) -> &str {
            "overflow-once"
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let sessions = SessionStore::new(store.clone());
    sessions.create_session("s", "w", "m", "full-auto").unwrap();
    // A transcript bulky enough to compact: the task, then several big
    // assistant messages, then recent tail. The middle is tombstone food.
    sessions.open_turn("s", 1).unwrap();
    sessions.append_message("s", 1, &Message::user("the task")).unwrap();
    for i in 0..8 {
        let big = format!("assistant reply {i}: {}", "x".repeat(4000));
        sessions.append_message("s", 1, &Message::assistant_text(big)).unwrap();
    }
    sessions.close_turn("s", 1, "done", opaline_providers::Usage::default()).unwrap();

    let provider = Arc::new(OverflowOnce {
        calls: AtomicUsize::new(0),
        seen_sizes: Mutex::new(Vec::new()),
        saw_tombstone: Mutex::new(false),
    });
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
        .with_context_window(65536),
    );
    let (control, mut events_rx) = drive_turn(rt, "s", "continue").await;
    collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    assert_eq!(provider.calls.load(Ordering::SeqCst), 2, "overflow, compaction, retry — exactly two attempts");
    assert!(
        *provider.saw_tombstone.lock().unwrap(),
        "the retry carries compaction tombstones — proof the compacted transcript reached the wire"
    );
    let sizes = provider.seen_sizes.lock().unwrap();
    assert!(
        sizes[1] < sizes[0],
        "the retry is strictly smaller than the rejected original: {:?}",
        *sizes
    );
}

// ---------- O1-07 (second half): orphaned running turns close as interrupted at drive start ----------

#[tokio::test(flavor = "multi_thread")]
async fn orphaned_running_turn_is_closed_as_interrupted_when_the_next_driver_starts() {
    // The crash shape: a driver dies mid-turn (panic, kill -9, power) and
    // leaves turns.status = 'running' forever. The NEXT driver on the
    // session is the janitor: it must close the zombie as 'interrupted'
    // before starting its own turn — never leave a turn pretending to be
    // live, and never mark it 'done'.
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let sessions = SessionStore::new(store.clone());
    sessions.create_session("s", "w", "m", "full-auto").unwrap();
    sessions.open_turn("s", 1).unwrap();
    sessions.append_message("s", 1, &Message::user("work that never finished")).unwrap();
    // No close_turn — the driver "died" here.

    let provider = ScriptProvider::new(|_| text_events("resumed"));
    let (rt, store2) = runtime(provider, vec![], dir.path());
    drop(store);
    let (control, mut events_rx) = drive_turn(rt, "s", "resume").await;
    collect_turns(&mut events_rx, 1, 15).await;
    drop(control);

    let conn = store2.lock();
    let zombie_status: String = conn
        .query_row("SELECT status FROM turns WHERE session_id = 's' AND seq = 1", [], |r| r.get(0))
        .expect("zombie turn row exists");
    assert_eq!(zombie_status, "interrupted", "the orphan is honestly closed, got: {zombie_status}");
    let new_status: String = conn
        .query_row("SELECT status FROM turns WHERE session_id = 's' AND seq = 2", [], |r| r.get(0))
        .expect("the new turn exists");
    assert_eq!(new_status, "done", "the healthy turn completes normally");
}

// ---------- O1-10 (second half): quality gates ride delegation, with the same leash ----------

#[tokio::test(flavor = "multi_thread")]
async fn delegated_run_passes_quality_gates_with_the_two_round_leash() {
    // A gate-failing subagent is the same unfinished work as an interactive
    // one, just better hidden. The delegated loop must inject gate output
    // verbatim as a fix-me task and stop after two repair rounds — a
    // subagent arguing with a linter forever is a budget fire.
    let dir = tempfile::tempdir().unwrap();
    let opaline = dir.path().join(".opaline");
    std::fs::create_dir_all(&opaline).unwrap();
    std::fs::write(
        opaline.join("hooks.json"),
        serde_json::to_string(&serde_json::json!({
            "turn-complete": [{ "command": failing_gate("delegated-gate"), "inject": true }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut hooks = HookSet::default();
    hooks.absorb(&opaline.join("hooks.json"));

    let provider = ScriptProvider::new(|_| text_events("work report"));
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let rt = AgentRuntime::new(
        provider.clone(),
        vec![],
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    )
    .with_hooks(hooks);

    let outcome = rt
        .run_delegated("ward", "sys", "build the thing")
        .await
        .expect("the delegated run completes — the leash is not an error, the report is the honest record");

    assert_eq!(
        provider.call_count(),
        3,
        "original + exactly two repair rounds — the delegated leash matches the interactive one, got {}",
        provider.call_count()
    );
    // The gate's output reached the subagent verbatim as the next task.
    let second = provider.seen.lock().unwrap().get(1).cloned().expect("second completion observed");
    let carries_gate = second.iter().flat_map(|m| m.parts.iter()).any(|p| {
        matches!(p, Part::Text { text } if text.contains("[opaline quality gate]") && text.contains("error in delegated-gate"))
    });
    assert!(carries_gate, "the repair round carries the gate output verbatim");
    // The report extraction reads the transcript, not the stream — the
    // last assistant text is what the parent receives.
    assert_eq!(outcome.report, "work report");
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_run_with_passing_gate_completes_in_one_turn() {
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

    let provider = ScriptProvider::new(|_| text_events("clean report"));
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    let rt = AgentRuntime::new(
        provider.clone(),
        vec![],
        store,
        PermissionEngine::new(PermissionMode::FullAuto),
        Arc::new(opaline_core::ApproveAll),
        "test-model",
        dir.path().to_path_buf(),
    )
    .with_hooks(hooks);

    let report = rt.run_delegated("ward2", "sys", "work").await.expect("completes").report;
    assert_eq!(provider.call_count(), 1, "passing gate — no repair rounds");
    assert_eq!(report, "clean report");
}
