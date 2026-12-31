//! Duo orchestrator mechanism tests — the concurrent blackboard contract:
//!
//! 1. CONCURRENCY IS REAL: both sides run their first turns at the same
//!    time. The barrier test deadlocks any sequential machine — the
//!    alternating predecessor of this orchestrator could never have
//!    passed it — and passes trivially when both completions are truly
//!    in flight together.
//! 2. Each side reads the mirrored projection: its own speech as
//!    assistant, the partner's as user-role with the name prefix.
//! 3. Consensus is both chairs holding standing proposals at once; a
//!    proposal followed by continued ordinary work is withdrawn, and
//!    silence never counts as consent.
//! 4. The move budget is real: endless work without consensus stops
//!    instead of burning the accounts down.
//!
//! Scripted providers per the project discipline: mechanism here,
//! production inference in the live test.

use opaline_core::duo::{DuoOrchestrator, DuoSide, ProposeDoneTool};
use opaline_core::{AgentRuntime, PermissionEngine, PermissionMode, SessionStore};
use opaline_providers::{CompletionRequest, EventStream, Message, ProviderEvent, ToolSpec};
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// A probe tool both sides carry — the duo toolset is the full execution
/// set, so the runtime must actually execute tools mid-turn for the
/// transcript to interleave honestly.
struct EchoTool;

#[async_trait::async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &'static str {
        "echo_probe"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "echo_probe".into(),
            description: "probe".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }
    }
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, _args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput { content: "echo ok".into(), evidence: None, is_error: false, images: Vec::new() })
    }
}

#[derive(Default)]
struct SideLog {
    /// How many completions this side served.
    calls: usize,
    /// The roles+prefixes of what the LAST request carried — projection
    /// evidence: own speech assistant, partner's user-prefixed.
    last_roles: Vec<String>,
}

/// A scripted side: emits from a script queue — each entry is what one
/// completion returns. A dry script emits a harmless empty end-turn
/// rather than panicking: concurrent timing is legitimately nondetermin-
/// istic at the edges, and the assertions that matter (consensus,
/// withdrawal, budget) never depend on noise moves existing or not.
struct ScriptedSide {
    script: Mutex<Vec<Vec<ProviderEvent>>>,
    log: Mutex<SideLog>,
    /// When set, the FIRST completion awaits this barrier before
    /// answering — the concurrency proof. A sequential machine parks one
    /// side while the other waits at the barrier forever: deadlock, test
    /// timeout, honest failure. Both sides in flight together: the
    /// barrier releases and the machine proceeds.
    first_barrier: Option<Arc<tokio::sync::Barrier>>,
    barrier_used: Mutex<bool>,
    /// When set, the FIRST completion waits for this notify before
    /// answering — the test holds a turn genuinely in flight while it
    /// steers, then releases. The interruption must land at the next
    /// iteration boundary, never mid-byte.
    first_gate: Option<Arc<tokio::sync::Notify>>,
    gate_used: Mutex<bool>,
}

impl ScriptedSide {
    fn role_sketch(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .map(|m| {
                let prefix = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        opaline_providers::Part::Text { text } => Some(text.chars().take(24).collect::<String>()),
                        _ => None,
                    })
                    .next()
                    .unwrap_or_default();
                format!("{:?}:{prefix}", m.role)
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl opaline_providers::Provider for ScriptedSide {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        if let Some(barrier) = &self.first_barrier {
            // Scope the guard off the await — a MutexGuard held across
            // it is not Send and the spawn fails to compile, rightly.
            let should_wait = {
                let mut used = self.barrier_used.lock().unwrap();
                if !*used {
                    *used = true;
                    true
                } else {
                    false
                }
            };
            if should_wait {
                // Hold the completion until the partner arrives at hers.
                barrier.wait().await;
            }
        }
        if let Some(gate) = &self.first_gate {
            let should_wait = {
                let mut used = self.gate_used.lock().unwrap();
                if !*used {
                    *used = true;
                    true
                } else {
                    false
                }
            };
            if should_wait {
                gate.notified().await;
            }
        }
        let mut log = self.log.lock().unwrap();
        log.calls += 1;
        log.last_roles = Self::role_sketch(&req.messages);
        drop(log);
        let events = {
            let mut script = self.script.lock().unwrap();
            if script.is_empty() {
                vec![ProviderEvent::TextDelta("…".into()), ProviderEvent::Done { stop_reason: "end_turn".into() }]
            } else {
                script.remove(0)
            }
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }
    fn name(&self) -> &str {
        "scripted-side"
    }
}

fn text_end(text: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextDelta(text.into()),
        ProviderEvent::Done { stop_reason: "end_turn".into() },
    ]
}

fn propose_done(summary: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::ToolCallStart { index: 0, id: "pd1".into(), name: "propose_done".into() },
        ProviderEvent::ToolCallArgsDelta { index: 0, delta: serde_json::json!({"summary": summary}).to_string() },
        ProviderEvent::ToolCallEnd { index: 0 },
        ProviderEvent::Done { stop_reason: "tool_use".into() },
    ]
}

fn scripted(script: Vec<Vec<ProviderEvent>>) -> Arc<ScriptedSide> {
    Arc::new(ScriptedSide {
        script: Mutex::new(script),
        log: Mutex::new(SideLog::default()),
        first_barrier: None,
        barrier_used: Mutex::new(false),
        first_gate: None,
        gate_used: Mutex::new(false),
    })
}

fn build_side(
    provider: Arc<dyn opaline_providers::Provider>,
    author: &'static str,
    label: &str,
    store: opaline_storage::Store,
    workspace: std::path::PathBuf,
) -> DuoSide {
    let engine = PermissionEngine::new(PermissionMode::FullAuto);
    let handler: Arc<dyn opaline_core::PermissionHandler> = Arc::new(opaline_core::ApproveAll);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(EchoTool), Arc::new(ProposeDoneTool)];
    let runtime = AgentRuntime::new(provider, tools, store, engine, handler, label, workspace)
        .with_author(author)
        .with_auto_compact(false);
    DuoSide { runtime: Arc::new(runtime), author, label: label.into() }
}

/// Collect events until the predicate or the deadline — the test driver
/// shape every scenario shares.
async fn wait_for<F>(events_rx: &mut tokio::sync::mpsc::UnboundedReceiver<opaline_core::RuntimeEvent>, secs: u64, pred: F) -> bool
where
    F: Fn(&opaline_core::RuntimeEvent) -> bool,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        match events_rx.try_recv() {
            Ok(ev) => {
                if pred(&ev) {
                    return true;
                }
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
        }
    }
    false
}

/// THE concurrency proof: both first completions block on a shared
/// barrier that only releases when BOTH arrive. A sequential orchestrator
/// deadlocks here — one side would wait at the barrier while the other
/// never starts. Consensus then closes normally, proving the machine is
/// not just concurrent but correct.
#[tokio::test]
async fn both_sides_work_simultaneously_then_reach_consensus() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-c", "w", "m", "full-auto").unwrap();

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mk = |script| Arc::new(ScriptedSide {
        script: Mutex::new(script),
        log: Mutex::new(SideLog::default()),
        first_barrier: Some(barrier.clone()),
        barrier_used: Mutex::new(false),
        first_gate: None,
        gate_used: Mutex::new(false),
    });
    // Both sides: barrier-gated work move, then a proposal move (flare +
    // closing words — the flare is a tool, the turn continues after it).
    let a = mk(vec![
        text_end("alpha building the frame"),
        propose_done("frame built and checked"),
        text_end("frame stands — proposing done"),
    ]);
    let b = mk(vec![
        text_end("beta verifying the frame"),
        propose_done("confirmed — nothing remains"),
        text_end("confirmed, nothing remains"),
    ]);

    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 30).with_park_timeout(2);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-c".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("build the frame together");

    // If the machine were sequential this deadline would never be met:
    // the barrier pins the first completion of whichever side moves
    // first, and the second side never starts to release it.
    let consensus = wait_for(&mut events_rx, 15, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("консенсус"))
    })
    .await;
    assert!(consensus, "consensus never arrived — concurrency or its detection broken");

    // Both sides passed their barriers: at least the work completion each.
    assert!(a.log.lock().unwrap().calls >= 1, "alpha never completed");
    assert!(b.log.lock().unwrap().calls >= 1, "beta never completed");

    // The mirror in practice: by the time beta scripted her proposal she
    // had seen alpha's speech partner-prefixed in her projection.
    let roles = b.log.lock().unwrap().last_roles.clone();
    let sketch = roles.join(" | ");
    assert!(
        roles.iter().any(|r| r.starts_with("User") && r.contains("[напарница alpha]")),
        "alpha's speech reached beta as partner-prefixed user text: {sketch}"
    );

    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
}

/// Withdrawal mechanics: alpha proposes early, beta keeps working, alpha
/// wakes on beta's work and does ordinary work — the proposal counts as
/// withdrawn. When beta finally proposes, consensus must NOT fire (alpha
/// holds nothing). Only alpha's renewed proposal closes the machine.
#[tokio::test]
async fn continued_work_withdraws_the_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-w", "w", "m", "full-auto").unwrap();

    let a = scripted(vec![
        // Move 1: premature proposal.
        propose_done("done already, trust me"),
        text_end("proposing done early"),
        // Move 2 (woken by beta's continued work): ordinary work — the
        // withdrawal. Any completion without a trailing lone flare.
        text_end("hmm, beta found more — fixing the joint"),
        // Move 3 (woken by beta's proposal): the real proposal.
        propose_done("now truly done — joint fixed and verified"),
        text_end("proposing done for real"),
    ]);
    let b = scripted(vec![
        // Move 1: review finds more work — NO proposal.
        text_end("the joint is loose — tightening it"),
        // Move 2: propose.
        propose_done("joint tightened, all verified"),
        text_end("proposing after the fix"),
    ]);

    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 30).with_park_timeout(2);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-w".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("build and verify the frame");

    // Track the consensus note AND the move count at the moment it fires.
    let consensus = wait_for(&mut events_rx, 15, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("консенсус"))
    })
    .await;
    assert!(consensus, "consensus never arrived");

    // Alpha MUST have consumed her withdrawal move and her re-proposal —
    // if consensus fired early (off the stale standing proposal), alpha's
    // script would still hold unconsumed entries. The exact count varies
    // with timing noise; what matters is the withdrawal move was spoken.
    let transcript = SessionStore::new(store.clone()).load_messages_authored("duo-w").unwrap();
    let sketch: Vec<String> = transcript
        .iter()
        .filter_map(|(m, author)| {
            m.parts.iter().filter_map(|p| match p {
                opaline_providers::Part::Text { text } => Some(format!("{author}:{text}")),
                _ => None,
            }).next()
        })
        .collect();
    assert!(
        sketch.iter().any(|s| s.contains("fixing the joint")),
        "alpha's withdrawal move never happened — consensus would have been stale: {sketch:?}"
    );
    assert!(
        sketch.iter().any(|s| s.contains("proposing done for real")),
        "alpha's renewed proposal never happened: {sketch:?}"
    );

    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
}

/// The budget: neither side ever proposes — the machine stops instead of
/// burning both accounts in a polite infinite discussion.
#[tokio::test]
async fn budget_stops_endless_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-b", "w", "m", "full-auto").unwrap();

    // Dry scripts emit noise forever — the budget is the only exit.
    let a = scripted(vec![text_end("alpha polishing")]);
    let b = scripted(vec![text_end("beta polishing")]);

    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 6).with_park_timeout(1);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-b".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("polish forever");

    let budget_note = wait_for(&mut events_rx, 20, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("лимит ходов"))
    })
    .await;
    assert!(budget_note, "the budget never closed the cycle");

    // The burn count AT the moment the budget fires is not the property:
    // the 250ms poll cadence means fast machines burn more inside the
    // grace window than slow ones — any absolute bound is a machine-speed
    // lottery (macOS CI hit 213 against a <200 bound written on a faster
    // box). The honest containment property is what happens AFTER: the
    // note is out, the interrupt propagates, and the burn must STOP —
    // bounded only by the wind-down of in-flight turns, which scripted
    // instant providers complete in single digits.
    let at_note = a.log.lock().unwrap().calls + b.log.lock().unwrap().calls;

    drop(control);
    let finished = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await;
    assert!(finished.is_ok(), "without containment the discussion never ends — the run would hang forever");

    let total = a.log.lock().unwrap().calls + b.log.lock().unwrap().calls;
    assert!(total >= 2, "barely any work happened: {total}");
    assert!(
        total - at_note <= 20,
        "the burn continued past the budget note: {at_note} at note, {total} at end — the interrupt is not propagating"
    );
}

/// No self-answering: a side whose partner never speaks does not keep
/// moving on its own output. Beta speaks once and falls silent (her dry
/// script still emits noise, but the ASSERTION is on move counts): alpha
/// must not out-move beta by more than the freshness rule allows — every
/// alpha move beyond the first requires beta speech in between.
#[tokio::test]
async fn parked_sides_never_answer_themselves() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-p", "w", "m", "full-auto").unwrap();

    // Beta is a brick: one noise script entry, then dry noise. Both sides
    // are noise machines — the ONLY ordering force is freshness-parking.
    // Under a broken park, move counts explode asymmetrically; under the
    // real one, they stay locked within one move of each other (plus the
    // timeout-release jitter bounded by the short park timeout).
    let a = scripted(vec![]);
    let b = scripted(vec![]);

    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 8).with_park_timeout(1);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-p".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("noise test");

    let budget_note = wait_for(&mut events_rx, 20, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("лимит ходов"))
    })
    .await;
    assert!(budget_note, "the budget never closed the noise machine");

    let am = a.log.lock().unwrap().calls;
    let bm = b.log.lock().unwrap().calls;
    // The freshness lockstep: neither side laps the other. The timeout-
    // release note breaks ties — authored "" — and counts as freshness
    // for both, so perfect equality is NOT required; a small skew is the
    // honest signature of the deadlock-breaker doing its job.
    let skew = am.abs_diff(bm);
    assert!(skew <= 3, "self-answering detected — alpha {am} moves, beta {bm} moves");

    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
}
// ── O5-11 regression locks ───────────────────────────────────────────

/// Corrupt transcript rows are partial memory, never total amnesia: the
/// strict load's error used to meet unwrap_or_default, watermarking
/// reset to zero and every proposal computed over an EMPTY board — the
/// consensus never closed. With corruption present from the start, the
/// machine must still reach consensus and must SAY what it skipped.
#[tokio::test]
async fn corrupt_rows_do_not_zero_the_consensus() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-corrupt", "w", "m", "full-auto").unwrap();
    // Plant a row whose parts JSON no longer deserializes — the torn
    // write / part-shape drift the resilient loader exists for.
    store.lock().execute(
        "INSERT INTO messages (session_id, turn_seq, role, parts, created_at, author) VALUES ('duo-corrupt', 0, 'user', 'this is not json', 0, '')",
        [],
    ).unwrap();

    let a = scripted(vec![
        text_end("alpha working despite the rot"),
        propose_done("frame complete"),
        text_end("proposing done"),
    ]);
    let b = scripted(vec![
        text_end("beta working despite the rot"),
        propose_done("verified complete"),
        text_end("proposing done"),
    ]);
    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 30).with_park_timeout(2);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-corrupt".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("build it together");

    // The corruption must be NAMED — resilience is not silence.
    let corruption_announced = wait_for(&mut events_rx, 10, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("corrupt transcript row"))
    })
    .await;
    assert!(corruption_announced, "the skipped row was never announced — resilience must not be silent");

    // And the machine still closes: proposals survive intact rows.
    let consensus = wait_for(&mut events_rx, 15, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("консенсус"))
    })
    .await;
    assert!(consensus, "consensus never closed — the corrupt row zeroed the board (the pre-fix failure)");

    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
}

/// Stop pressed while PARKED must not kill the driver or eat the next
/// message. The pre-fix boundary check read the stale flag and returned
/// Ok(()) — the message dropped unpersisted, the driver died, and
/// control.send failed silently ever after.
#[tokio::test]
async fn stop_during_park_does_not_eat_the_next_message() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-stop", "w", "m", "full-auto").unwrap();

    // Both sides: quick work, NO proposals — the cycle ends, the driver
    // parks waiting for input. Scripts run dry into harmless end-turns.
    let a = scripted(vec![text_end("alpha did a little work")]);
    let b = scripted(vec![text_end("beta did a little work")]);
    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 30).with_park_timeout(1);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-stop".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("first task");

    // Let the first cycle complete: both sides served their work turn.
    // Duo events arrive voice-wrapped — the peel is the test's job.
    let first_done = wait_for(&mut events_rx, 10, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::Authored(_, inner) if matches!(inner.as_ref(), opaline_core::RuntimeEvent::TurnFinished { .. }))
    })
    .await;
    assert!(first_done, "the first cycle never ran");
    // The park is real only after the quiet settles — give the cycle end
    // a beat, then press Stop while nothing is in flight.
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    control.interrupt();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // The user speaks again. Pre-fix this message vanished into the dead
    // driver; post-fix it is persisted and processed.
    control.send("second task — are you still alive");
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;

    let persisted: i64 = store.lock().query_row(
        "SELECT COUNT(*) FROM messages WHERE session_id = 'duo-stop' AND role = 'user' AND parts LIKE '%still alive%'",
        [],
        |r| r.get(0),
    ).unwrap_or(0);
    assert_eq!(persisted, 1, "the post-Stop message was never persisted — the driver ate it");

    // And the machine processed it: a completion happened after the
    // first cycle's work — the driver is alive, not a corpse.
    let calls = a.log.lock().unwrap().calls + b.log.lock().unwrap().calls;
    assert!(calls >= 3, "the driver never processed the post-Stop message: {calls} completions");

    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
}

fn echo_call(id: &str) -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::ToolCallStart { index: 0, id: id.into(), name: "echo".into() },
        ProviderEvent::ToolCallArgsDelta { index: 0, delta: serde_json::json!({"text": "x"}).to_string() },
        ProviderEvent::ToolCallEnd { index: 0 },
        ProviderEvent::Done { stop_reason: "tool_use".into() },
    ]
}

/// O5-03: steering in duo is interruption, not injection. There is no
/// single active turn to inject into — two run concurrently — so the
/// user's words land in the blackboard AND the in-flight turns close
/// interrupted at the iteration boundary; the cycle then re-opens with
/// the steering already inside the projection. Before the fix the words
/// waited out the whole turn (up to 100 iterations) — the human paid
/// for a direction the machine never took. Pin: the in-flight turn
/// closes interrupted, the machine does NOT die, and the very next
/// projection carries the steering text.
#[tokio::test]
async fn steer_mid_turn_interrupts_and_redirects_both_sides() {
    let dir = tempfile::tempdir().unwrap();
    let store = opaline_storage::Store::open(dir.path()).unwrap();
    SessionStore::new(store.clone()).create_session("duo-s", "w", "m", "full-auto").unwrap();

    let gate = Arc::new(tokio::sync::Notify::new());
    // Script shape is load-bearing: EVERY move of both sides ends in a
    // standing proposal (propose completion, then closing words — the
    // final tool-calling message is the sole propose_done). The dry-
    // script alternative livelocks: noise moves are legitimate freshness
    // for the partner, whose noise answer is freshness back — an infinite
    // ping-pong the consensus never closes, and any fixed-position
    // proposal entries are consumed in the first cycle's death throes
    // (the steer text IS freshness and wakes the parked side before the
    // cycle finishes closing). All-proposal scripts make withdrawal
    // structurally impossible, so consensus is a pure function of both
    // sides having moved once after the steer.
    let propose_pair = || {
        let mut entries = Vec::new();
        for _ in 0..20 {
            entries.push(propose_done("aligned with the redirect"));
            entries.push(text_end("aligned, nothing remains"));
        }
        entries
    };
    let b_provider = Arc::new(ScriptedSide {
        script: Mutex::new({
            let mut v = vec![echo_call("e1")];
            v.extend(propose_pair());
            v
        }),
        log: Mutex::new(SideLog::default()),
        first_barrier: None,
        barrier_used: Mutex::new(false),
        first_gate: Some(gate.clone()),
        gate_used: Mutex::new(false),
    });
    let a = scripted(propose_pair());

    let side_a = build_side(a.clone(), "a", "alpha", store.clone(), dir.path().to_path_buf());
    let side_b = build_side(b_provider.clone(), "b", "beta", store.clone(), dir.path().to_path_buf());
    let orchestrator = DuoOrchestrator::new(side_a, side_b, store.clone(), 30).with_park_timeout(2);

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, handle) = orchestrator.run("duo-s".into(), "prompt a".into(), "prompt b".into(), events_tx);
    control.send("build the frame together");

    // The controlled race, made deterministic: beta's first completion
    // is held at the gate, so she can neither propose nor finish before
    // the steer lands — consensus in cycle 1 is impossible. Steer FIRST,
    // then watch the blackboard: the supervisor writes user input
    // synchronously BEFORE setting the interrupt flag, so observed
    // persistence plus a grace pause guarantees the flag is set before
    // the gate releases. No ordering the test depends on is left to
    // scheduling.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    control.send("stop building the frame — paint it blue instead");
    let steer_seen_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let persisted: bool = store.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = 'duo-s' AND author = 'user' AND parts LIKE '%paint it blue%')",
            [],
            |r| r.get(0),
        ).unwrap_or(false);
        if persisted {
            break;
        }
        assert!(std::time::Instant::now() < steer_seen_deadline, "the steering text never reached the blackboard");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Persistence is program-ordered before the interrupt store; a short
    // grace covers the gap between them with orders of magnitude to spare.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    gate.notify_waiters();

    // The redirect note proves the steer path closed the cycle as
    // Steered rather than Interrupted.
    let redirected = wait_for(&mut events_rx, 15, |ev| {
        matches!(ev, opaline_core::RuntimeEvent::SystemNote(t) if t.contains("перенаправление"))
    })
    .await;
    assert!(redirected, "the steer never closed the cycle as a redirect");

    // The machine lives on: consensus arrives with both proposals standing.
    let mut trace: Vec<String> = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut consensus = false;
    while std::time::Instant::now() < deadline && !consensus {
        match events_rx.try_recv() {
            Ok(ev) => {
                let desc = format!("{ev:?}");
                trace.push(desc.chars().take(160).collect());
                if matches!(ev, opaline_core::RuntimeEvent::SystemNote(ref t) if t.contains("консенсус")) {
                    consensus = true;
                }
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
        }
    }
    let a_calls = a.log.lock().unwrap().calls;
    let b_calls = b_provider.log.lock().unwrap().calls;
    assert!(consensus, "the machine died or stalled after the steer — consensus never arrived. a_completions={a_calls} b_completions={b_calls} events: {trace:#?}");

    // The steering text rode the blackboard into the projections. The
    // role sketch truncates each message to 24 chars, so the probe is the
    // message PREFIX — a second `[пользователь]:` entry distinct from the
    // opening instruction — plus the byte-exact persistence check in the
    // blackboard itself.
    let roles = b_provider.log.lock().unwrap().last_roles.clone();
    let sketch = roles.join(" | ");
    assert!(
        sketch.contains("[пользователь]: stop bu"),
        "the steering message projected to the in-flight side: {sketch}"
    );
    let persisted: bool = store.lock().query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = 'duo-s' AND author = 'user' AND parts LIKE '%paint it blue%')",
        [],
        |r| r.get(0),
    ).unwrap_or(false);
    assert!(persisted, "the steering text persisted to the blackboard byte-exact");

    // Honest interruption, not silent abandonment: at least one turn in
    // the session closed with the interrupted status — tool pairs closed.
    let interrupted_turns: i64 = store.lock().query_row(
        "SELECT COUNT(*) FROM turns WHERE session_id = 'duo-s' AND status = 'interrupted'",
        [],
        |r| r.get(0),
    ).unwrap_or(0);
    assert!(interrupted_turns >= 1, "the steered turn must close honestly interrupted, not vanish");

    drop(control);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
}
