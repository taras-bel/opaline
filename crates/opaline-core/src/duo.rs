//! The duo orchestrator — two peer models working SIMULTANEOUSLY in one
//! shared transcript, finishing by consensus.
//!
//! Topology in one paragraph: both runtimes are live at once, each in its
//! own task, hot-looping turns against the shared transcript. There is no
//! turn token — concurrency is the whole point, the thing that makes duo
//! differ from mentor in execution and not just in vocabulary. The shared
//! transcript is the blackboard: everything either model speaks lands
//! there immediately and becomes visible to the partner's next projection.
//!
//! The synchronization primitive is turn ENDING, not turn taking. A model
//! that has nothing to do until its partner produces something simply
//! ends its move; the orchestrator parks it until the blackboard holds
//! messages it has not seen. A model with independent work just keeps
//! working — turns span as many tool iterations as the work needs. This
//! is the honest shape of a working pair: parallelism where the work
//! decomposes, blocking where it does not, and no orchestrator-imposed
//! rhythm either way.
//!
//! Two mechanical guards keep the machine honest:
//!
//! — Parking: after every turn the side waits for blackboard freshness
//!   (messages from the partner or the user it has not yet projected).
//!   Re-projecting identical input would produce the same move again —
//!   pure noise — so freshness is the only thing that legitimizes a new
//!   turn. A long timeout releases the park anyway: if both sides parked
//!   waiting for each other, the timeout-breaker note tells the woken
//!   side to either continue or propose_done. Deadlock resolves into
//!   either work or consensus, never silence.
//!
//! — Budget: total moves across both sides. Two polite models can find
//!   endless useful things to discuss; the meter is finite.
//!
//! Consensus mechanics are deliberately mechanical, not prompt-pleaded:
//! `propose_done` counts only when it is the model's FINAL tool call of
//! the turn — calling it and then continuing to work is indistinguishable
//! from changing your mind, so it is treated as exactly that. A proposal
//! stands until the proposer's next turn ends without one. Consensus is
//! both chairs holding standing proposals at the same time.
//!
//! What this module never does: compact the shared transcript. It is the
//! one truth both models read; rewriting it under the other model's feet
//! would be theft. Truncation for small windows lives in the projection,
//! where it belongs.

use crate::agent::{AgentRuntime, UserInput};
use crate::projection::project_for;
use crate::session::SessionStore;
use crate::ConversationControl;
use crate::RuntimeEvent;
use opaline_providers::Part;
use opaline_storage::Store;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, Notify};

pub const PROPOSE_DONE_TOOL: &str = "propose_done";

/// How long a parked side waits for blackboard freshness before the
/// timeout releases it anyway. Long enough that normal partner latency
/// never trips it, short enough that a mutual-wait deadlock costs the
/// pair minutes rather than the session.
const PARK_TIMEOUT_SECS: u64 = 90;

/// The park recheck cadence. Freshness is SQL-truth and cheap to ask;
/// the Notify is only a hint, and `notify_waiters` stores no permit —
/// a wakeup lost in the check-then-sleep window costs at most one
/// cadence instead of the whole deadlock timeout.
const PARK_RECHECK_MS: u64 = 2_000;

/// The consensus tool, offered to both participants. It is a signal
/// flare, not an action: execution records nothing, because the
/// orchestrator reads the transcript — the one truth — and the transcript
/// already contains the call. What the tool returns teaches the
/// semantics the mechanism actually enforces.
pub struct ProposeDoneTool;

#[async_trait::async_trait]
impl opaline_tools::Tool for ProposeDoneTool {
    fn name(&self) -> &'static str {
        PROPOSE_DONE_TOOL
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: PROPOSE_DONE_TOOL.into(),
            description: "Propose that the work is DONE. Use this as the FINAL action of your move, \
                only when you genuinely believe nothing remains. The moment both you and your partner \
                have standing proposals, the session finishes — this is the only way work ends. \
                Your proposal stands while you wait; if your next move continues ordinary work instead, \
                the proposal counts as withdrawn. \
                Calling this and then continuing to use tools in the same move counts as changing your \
                mind: the proposal only stands when nothing follows it."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": "What the pair accomplished and how it was verified — the partner judges this, and it becomes the final answer to the user on consensus"
                    }
                },
                "required": ["summary"]
            }),
        }
    }

    fn risk(&self, _args: &serde_json::Value) -> opaline_tools::RiskClass {
        opaline_tools::RiskClass::Read
    }

    async fn execute(&self, _args: serde_json::Value, _ctx: &mut opaline_tools::ToolContext) -> anyhow::Result<opaline_tools::ToolOutput> {
        Ok(opaline_tools::ToolOutput {
            content: "Proposal recorded in the transcript. Your move ends now. \
                The work finishes when your partner also proposes done; if she continues working instead, \
                keep going — your proposal is withdrawn the moment you do ordinary work again."
                .into(),
            evidence: None,
            is_error: false,
            images: Vec::new(),
        })
    }
}

/// The duo-specific section of each participant's system prompt. Names
/// are machinery-injected — a model cannot know its partner's label
/// otherwise (the provenance lesson: never prompt for what the harness
/// can state). The prompt teaches the CONCURRENT discipline: you are both
/// working at the same time, the transcript is your shared blackboard,
/// and ending your move is how you wait.
pub fn duo_prompt_section(own_label: &str, partner_label: &str) -> String {
    format!(
        "\n\nYou are {own_label}, working IN PAIR with {partner_label} on the user's task — \
        BOTH OF YOU WORK AT THE SAME TIME, in parallel, sharing one transcript and one workspace. \
        Your partner's messages arrive marked [напарница {partner_label}], the human's as [пользователь]. \
        Coordinate through the transcript like a pair of engineers at one bench: \
        say early what you are taking so she can take something else, read what she actually did, \
        build on it when right, challenge it when wrong — never redo her work and never merely compliment it. \
        Both of you carry the full toolset. \
        When you have nothing to do until your partner produces something, END YOUR MOVE — \
        you wake automatically the moment the transcript holds anything new from her or the user. \
        The work ends ONLY by consensus: when you believe nothing remains, call propose_done as the final action of your move. \
        Never propose done over unverified work — your partner will check, and a withdrawn proposal costs you both."
    )
}

/// One half of the pair: a runtime tagged with its author slot plus the
/// display label projections use. The Arc is not sharing — each runtime
/// belongs to exactly one side — it is the honest 'static ownership the
/// spawned side-loop requires.
pub struct DuoSide {
    pub runtime: Arc<AgentRuntime>,
    pub author: &'static str, // "a" or "b"
    pub label: String,
}

/// The consensus state both side-loops report into: each chair's standing
/// proposal (or lack of one), plus the move counter the budget spends.
/// Shared ownership, mutex inside — updates are once per turn, never hot.
struct PairState {
    /// Per-chair standing proposal summary. Present means that chair's
    /// latest completed move ended on a lone propose_done.
    proposals: Mutex<(Option<String>, Option<String>)>,
    /// Total completed moves across both sides — the budget meter.
    moves: AtomicUsize,
    /// Set once consensus is reached — both loops read it as their
    /// shutdown signal alongside the user interrupt.
    consensus: AtomicBool,
}

pub struct DuoOrchestrator {
    a: DuoSide,
    b: DuoSide,
    store: Store,
    /// Total move budget across both sides — the guard against two
    /// polite models finding endless useful things to discuss.
    max_moves: usize,
    /// How long a parked side waits before the deadlock-breaker fires.
    /// 90 seconds in production; tests set it short rather than sleeping
    /// their way through the machine's patience.
    park_timeout_secs: u64,
}

impl DuoOrchestrator {
    pub fn new(a: DuoSide, b: DuoSide, store: Store, max_moves: usize) -> Self {
        debug_assert_eq!(a.author, "a");
        debug_assert_eq!(b.author, "b");
        DuoOrchestrator { a, b, store, max_moves, park_timeout_secs: PARK_TIMEOUT_SECS }
    }

    pub fn with_park_timeout(mut self, secs: u64) -> Self {
        self.park_timeout_secs = secs;
        self
    }

    /// The driver-shaped entry point — same contract as AgentRuntime::run
    /// so the wiring swaps topology without changing shape.
    pub fn run(
        self,
        session_id: String,
        prompt_a: String,
        prompt_b: String,
        events: mpsc::UnboundedSender<RuntimeEvent>,
    ) -> (ConversationControl, tokio::task::JoinHandle<anyhow::Result<()>>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let interrupt = Arc::new(AtomicBool::new(false));
        let control = ConversationControl { inbox: tx, interrupt: interrupt.clone() };
        let handle = tokio::spawn(async move { self.drive(session_id, prompt_a, prompt_b, rx, interrupt, events).await });
        (control, handle)
    }

    async fn drive(
        self,
        session_id: String,
        prompt_a: String,
        prompt_b: String,
        mut inbox: mpsc::UnboundedReceiver<UserInput>,
        interrupt: Arc<AtomicBool>,
        events: mpsc::UnboundedSender<RuntimeEvent>,
    ) -> anyhow::Result<()> {
        let sessions = SessionStore::new(self.store.clone());
        let _ = sessions.create_session(
            &session_id,
            &self.a.runtime.workspace().display().to_string(),
            &format!("duo: {} + {}", self.a.label, self.b.label),
            "duo",
        );
        let _ = sessions.interrupt_stale_turns(&session_id);

        // The outer loop mirrors the solo driver: wait for the human,
        // work a full cycle, wait again. A cycle is the unit consensus
        // closes — input mid-cycle lands in the blackboard directly
        // (both sides read it in their next projections), input at the
        // boundary opens new work.
        // A steer-close carries its own continuation: the redirecting
        // words are already persisted in the blackboard, so the next
        // cycle must NOT wait for input — waiting would strand the
        // steering the interruption was performed FOR.
        let mut resume_without_input = false;
        loop {
            if !resume_without_input {
                let first = match inbox.recv().await {
                    Some(input) => input,
                    None => return Ok(()), // channel closed — the app is done with us
                };
                self.persist_user(&sessions, &session_id, first)?;
                while let Ok(extra) = inbox.try_recv() {
                    self.persist_user(&sessions, &session_id, extra)?;
                }
            }
            resume_without_input = false;
            // A set flag at the input boundary is a STALE Stop — pressed
            // while the driver was parked, when there was no work in
            // flight to interrupt. Dying here used to drop the user's
            // message unpersisted and kill the driver, with control.send
            // failing silently after. The solo driver's answer is the
            // mirror this copies: clear the flag at the start of new work.
            interrupt.store(false, Ordering::SeqCst);

            let end = self
                .work_cycle(&sessions, &session_id, &prompt_a, &prompt_b, &mut inbox, &interrupt, &events)
                .await?;
            if end == CycleEnd::Steered {
                // The interruption consumed no input: the steering text
                // reached the blackboard through the forwarder while the
                // turns were closing. Re-enter work immediately — the
                // sides re-project with the user's words inside.
                resume_without_input = true;
                interrupt.store(false, Ordering::SeqCst);
            }
        }
    }

    fn persist_user(&self, sessions: &SessionStore, session_id: &str, input: UserInput) -> anyhow::Result<()> {
        let msg = if input.images.is_empty() {
            opaline_providers::Message::user(input.text)
        } else {
            opaline_providers::Message::user_with_images(input.text, input.images)
        };
        let seq = sessions.next_turn_seq(session_id).unwrap_or(0);
        sessions.append_message_authored(session_id, seq, &msg, "user")?;
        Ok(())
    }

}

/// How a work cycle closed — drive needs the distinction because two of
/// the causes re-enter work differently: Steered re-opens immediately
/// (the redirecting words are already in the blackboard, waiting for
/// input would strand them), everything else returns to waiting for the
/// human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleEnd {
    Consensus,
    Budget,
    Interrupted,
    Steered,
}

impl DuoOrchestrator {
    /// One work cycle: both sides run CONCURRENTLY until consensus, the
    /// move budget, or interruption. The orchestrator supervises — it
    /// owns the inbox (user speech lands in the blackboard the moment it
    /// arrives), watches the pair state, and closes the cycle cleanly.
    async fn work_cycle(
        &self,
        sessions: &SessionStore,
        session_id: &str,
        prompt_a: &str,
        prompt_b: &str,
        inbox: &mut mpsc::UnboundedReceiver<UserInput>,
        interrupt: &Arc<AtomicBool>,
        events: &mpsc::UnboundedSender<RuntimeEvent>,
    ) -> anyhow::Result<CycleEnd> {
        let state = Arc::new(PairState {
            proposals: Mutex::new((None, None)),
            moves: AtomicUsize::new(0),
            consensus: AtomicBool::new(false),
        });
        // Blackboard activity: any persisted message wakes the parked
        // sides to re-check freshness. One Notify per cycle — waiters
        // re-verify their own watermarks, so spurious wakeups are cheap
        // and missed ones impossible (the watermark check is the truth,
        // the Notify only a hint).
        let activity = Arc::new(Notify::new());

        // The input forwarder: user speech during the cycle goes straight
        // into the blackboard — both sides read it in their next
        // projection. No steering injection, no queue mode: concurrency
        // means there is no single active turn to steer, and delaying the
        // human's words would be a lie about who heard them.
        let fwd_sessions = SessionStore::new(self.store.clone());
        let fwd_activity = activity.clone();
        let fwd_interrupt = interrupt.clone();
        let fwd_session = session_id.to_string();
        let (forwarder_tx, mut forwarder_rx) = mpsc::unbounded_channel::<UserInput>();
        let forwarder = tokio::spawn(async move {
            let session_id = fwd_session.as_str();
            while let Some(input) = forwarder_rx.recv().await {
                if fwd_interrupt.load(Ordering::SeqCst) {
                    return;
                }
                let msg = if input.images.is_empty() {
                    opaline_providers::Message::user(input.text)
                } else {
                    opaline_providers::Message::user_with_images(input.text, input.images)
                };
                let seq = fwd_sessions.next_turn_seq(session_id).unwrap_or(0);
                if fwd_sessions.append_message_authored(session_id, seq, &msg, "user").is_ok() {
                    fwd_activity.notify_waiters();
                }
            }
        });

        // Both sides launch at once — concurrency is the point. Each gets
        // its own events channel; the demux wraps every event with the
        // chair's author tag so the interface never garbles two voices
        // into one bubble.
        let park_secs = self.park_timeout_secs;
        let side_a = self.spawn_side(&self.a, prompt_a, self.b.label.clone(), session_id, &state, &activity, interrupt, events, park_secs);
        let side_b = self.spawn_side(&self.b, prompt_b, self.a.label.clone(), session_id, &state, &activity, interrupt, events, park_secs);

        // The supervisor loop: forward user input into the blackboard,
        // watch the closing conditions, end the cycle cleanly. Consensus
        // detection itself lives in the side loops (they see their own
        // turn ends first) — here we only watch the flags they set.
        let cycle_close: Option<String>;
        let mut inbox_open = true;
        // Steering is interruption in duo: there is no single active turn
        // to inject into (two run concurrently), so the honest mechanism
        // is the shared one — the user's words land in the blackboard AND
        // the in-flight turns close interrupted at their next iteration
        // boundary, tool pairs honest. The cycle then re-opens with the
        // steering already projected. Queue-mode input does NOT interrupt:
        // it waits in the blackboard for the next natural boundary.
        let mut steered = false;
        loop {
            // Consensus is checked BEFORE the interrupt flag on purpose:
            // the consensus path sets both (the interrupt is how the
            // sides stop mid-turn), so reading interrupt first would
            // misclassify every successful ending as a cancellation —
            // exactly the bug the mechanism tests caught.
            if state.consensus.load(Ordering::SeqCst) {
                cycle_close = Some("consensus".into());
                break;
            }
            if interrupt.load(Ordering::SeqCst) {
                cycle_close = Some("interrupted".into());
                break;
            }
            if state.moves.load(Ordering::SeqCst) >= self.max_moves {
                cycle_close = Some("budget".into());
                break;
            }
            // User input: forward into the blackboard immediately. A
            // CLOSED inbox is not an interruption — it is the one-shot
            // discipline (the CLI drops control after sending, so the
            // driver exits when work finishes). The in-flight cycle is
            // real and already paid for: it closes by its own causes
            // (consensus, budget, the actual interrupt flag), and the
            // outer drive loop is where channel closure ends the machine.
            if inbox_open {
                match tokio::time::timeout(std::time::Duration::from_millis(250), inbox.recv()).await {
                    Ok(Some(input)) => {
                        // Synchronous persistence BEFORE anything else:
                        // the forwarder task used to carry this write and
                        // died on the interrupt flag with the steering
                        // text unwritten — a race between the channel
                        // roundtrip and the very flag the steer sets.
                        // SQLite insert cost here is noise against an
                        // inference turn, and correctness is the point:
                        // the words must exist on the board BEFORE the
                        // interruption they cause, or the re-opened cycle
                        // finds nothing fresh and the steering is lost.
                        let steer = matches!(input.mode, crate::agent::InputMode::Steer);
                        let msg = if input.images.is_empty() {
                            opaline_providers::Message::user(input.text)
                        } else {
                            opaline_providers::Message::user_with_images(input.text, input.images)
                        };
                        let seq = sessions.next_turn_seq(session_id).unwrap_or(0);
                        if sessions.append_message_authored(session_id, seq, &msg, "user").is_ok() {
                            activity.notify_waiters();
                        }
                        if steer {
                            steered = true;
                            interrupt.store(true, Ordering::SeqCst);
                        }
                    }
                    Ok(None) => {
                        inbox_open = false;
                    }
                    Err(_) => {} // poll cadence — re-check the flags
                }
            } else {
                // No input will ever arrive — the poll cadence becomes a
                // plain sleep so the closing conditions still re-check.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }

        // Close the machine: interrupt both sides (their loops check at
        // every boundary), drop the input forwarder, join the tasks.
        interrupt.store(true, Ordering::SeqCst);
        drop(forwarder_tx);
        let _ = side_a.await;
        let _ = side_b.await;
        let _ = forwarder.await;
        // The interrupt flag is shared with the app-facing control —
        // re-arm it so the NEXT cycle can run when the user speaks again.
        // (The solo driver builds a fresh control per session; the duo
        // reuses one control across cycles, so the flag must recover.)
        interrupt.store(false, Ordering::SeqCst);

        match cycle_close.as_deref() {
            Some("consensus") => {
                let _ = events.send(RuntimeEvent::SystemNote("консенсус — работа завершена обеими".into()));
                Ok(CycleEnd::Consensus)
            }
            Some("budget") => {
                let note = opaline_providers::Message::user(format!(
                    "[opaline] лимит ходов исчерпан ({}). Работа остановлена оркестратором.",
                    self.max_moves
                ));
                let seq = sessions.next_turn_seq(session_id).unwrap_or(0);
                let _ = sessions.append_message_authored(session_id, seq, &note, "harness");
                let _ = events.send(RuntimeEvent::SystemNote("лимит ходов — работа остановлена оркестратором".into()));
                Ok(CycleEnd::Budget)
            }
            _ if steered => {
                // Not RuntimeEvent::Interrupted — work is not stopping,
                // it is redirecting. The next cycle opens immediately.
                let _ = events.send(RuntimeEvent::SystemNote("перенаправление — ходы прерваны, работа продолжается с учётом ваших слов".into()));
                Ok(CycleEnd::Steered)
            }
            _ => {
                let _ = events.send(RuntimeEvent::Interrupted);
                Ok(CycleEnd::Interrupted)
            }
        }
    }

    /// Launch one side's working loop as a tokio task. The loop is the
    /// concurrency primitive itself: project → work one turn → report
    /// the consensus state → park until the blackboard holds something
    /// new. The side never idles while it has work — a turn spans every
    /// tool iteration the work needs — and never spins when it doesn't.
    #[allow(clippy::too_many_arguments)]
    fn spawn_side(
        &self,
        side: &DuoSide,
        prompt: &str,
        partner_label: String,
        session_id: &str,
        state: &Arc<PairState>,
        activity: &Arc<Notify>,
        interrupt: &Arc<AtomicBool>,
        events: &mpsc::UnboundedSender<RuntimeEvent>,
        park_timeout_secs: u64,
    ) -> tokio::task::JoinHandle<()> {
        let sessions = SessionStore::new(self.store.clone());
        let session_id = session_id.to_string();
        let prompt = prompt.to_string();
        let state = state.clone();
        let activity = activity.clone();
        let interrupt = interrupt.clone();
        let author = side.author;
        let own_label = side.label.clone();
        let events_outer = events.clone();

        // The side's private event channel — everything the runtime emits
        // rides through the demux forwarder and arrives at the interface
        // wrapped in Authored(author, …). Solo never wraps; duo always
        // does, because two unmarked streams are one garbled stream.
        let (side_tx, mut side_rx) = mpsc::unbounded_channel::<RuntimeEvent>();
        let demux_events = events_outer.clone();
        let demux_author = author.to_string();
        tokio::spawn(async move {
            while let Some(event) = side_rx.recv().await {
                if demux_events.send(RuntimeEvent::Authored(demux_author.clone(), Box::new(event))).is_err() {
                    return;
                }
            }
        });

        let runtime = side.runtime.clone();

        tokio::spawn(async move {
            // A dummy inbox per side: user speech never arrives here in
            // concurrent duo (the forwarder owns it), so steering-injection
            // inside turns simply never fires. The runtime API wants the
            // shape; the blackboard owns the substance.
            let (_dummy_tx, mut dummy_rx) = mpsc::unbounded_channel::<UserInput>();
            let mut held: Vec<UserInput> = Vec::new();

            loop {
                if interrupt.load(Ordering::SeqCst) || state.consensus.load(Ordering::SeqCst) {
                    return;
                }
                if state.moves.load(Ordering::SeqCst) >= 2 * 10_000 {
                    // Paranoia valve — the real budget is enforced by the
                    // supervisor; this exists so a supervisor failure can
                    // never burn money overnight.
                    return;
                }

                // Two watermarks of one truth: the POSITION slices this
                // session's ordered message list for the consensus scan,
                // the ROWID feeds the freshness SQL (ids are table-wide,
                // positions session-local — neither can do the other's job).
                // Resilient loading is the difference between partial
                // memory and total amnesia: the strict form's error met
                // unwrap_or_default and consensus accounting ran on an
                // EMPTY board — watermarks reset, proposals zeroed, the
                // consensus never closed. Corruption is never invisible:
                // every skipped row is announced.
                let load_board = |label: &str| -> (Vec<(opaline_providers::Message, String)>, bool) {
                    match sessions.load_messages_resilient(&session_id) {
                        Ok((msgs, problems)) => {
                            if !problems.is_empty() {
                                let _ = events_outer.send(RuntimeEvent::SystemNote(format!(
                                    "{label}: {} corrupt transcript row(s) skipped — partial memory, not amnesia",
                                    problems.len()
                                )));
                            }
                            (msgs, true)
                        }
                        Err(e) => {
                            let _ = events_outer.send(RuntimeEvent::SystemNote(format!(
                                "{label}: transcript load failed ({e:#}) — consensus accounting skipped, the last valid proposal stands"
                            )));
                            (Vec::new(), false)
                        }
                    }
                };
                let (before, _before_sound) = load_board(&own_label);
                let watermark_pos = before.len();
                let watermark_id: i64 = {
                    let lock = sessions.store().lock();
                    lock.query_row(
                        "SELECT COALESCE(MAX(id), 0) FROM messages WHERE session_id = ?1",
                        [&session_id],
                        |r| r.get(0),
                    )
                    .unwrap_or(0)
                };
                let projection = project_for(&before, author, &partner_label, runtime.context_window_bytes());

                let outcome = runtime
                    .run_projected_turn(&session_id, &prompt, projection, &mut dummy_rx, &interrupt, &side_tx, &mut held)
                    .await;
                state.moves.fetch_add(1, Ordering::SeqCst);

                if let Err(e) = outcome {
                    let _ = events_outer.send(RuntimeEvent::SystemNote(format!("{own_label}: ход завершился ошибкой: {e:#}")));
                }
                // The blackboard just gained this turn's speech — wake the
                // parked partner so she re-verifies her watermark now
                // instead of at the timeout. This notify IS the pairing
                // half of the parking machine: turns are the heartbeat.
                activity.notify_waiters();

                // Consensus accounting: scan what this move added.
                let (after, after_sound) = load_board(&own_label);
                let new_msgs = &after[watermark_pos.min(after.len())..];
                let my_proposal = last_propose_done(new_msgs, author);
                {
                    let mut lock = state.proposals.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    // A failed load must NEVER overwrite a standing
                    // proposal with None: the proposal was real speech,
                    // the silence is our corruption, and zeroing it is how
                    // the consensus used to hang forever after one bad row.
                    if after_sound {
                        if author == "a" {
                            lock.0 = my_proposal.clone();
                        } else {
                            lock.1 = my_proposal.clone();
                        }
                    }
                    if lock.0.is_some() && lock.1.is_some() {
                        // Both chairs hold standing proposals — consensus.
                        // Whoever completes second detects it; the flag
                        // stops both loops at their next boundary.
                        state.consensus.store(true, Ordering::SeqCst);
                        interrupt.store(true, Ordering::SeqCst);
                        return;
                    }
                }

                if interrupt.load(Ordering::SeqCst) {
                    return;
                }

                // Park until the blackboard holds messages this side has
                // not projected. Acting again on identical input would
                // re-produce the move just made — noise at inference
                // prices. Freshness is the only legitimate wake.
                let park_start = std::time::Instant::now();
                loop {
                    if interrupt.load(Ordering::SeqCst) || state.consensus.load(Ordering::SeqCst) {
                        return;
                    }
                    // The one honest freshness rule, in SQL because the
                    // turns table is half of the truth: something beyond
                    // the watermark counts when it is USER speech (the
                    // human is never mid-turn) or PARTNER speech from a
                    // turn that has CLOSED. Two exclusions, both earned:
                    // the side's own output never counts (answering
                    // yourself is the noise this machine exists to
                    // prevent), and the partner's IN-FLIGHT move never
                    // counts — half a move is not a basis for action, and
                    // waking on it raced the consensus scan in practice:
                    // the proposer re-evaluated on a fragment, noise-moved,
                    // and withdrew her own proposal before the partner's
                    // counter-proposal even landed. Machinery chatter
                    // (meter lines, orchestrator notes) counts as neither:
                    // it is not a reason to spend inference.
                    let fresh: bool = {
                        let lock = sessions.store().lock();
                        blackboard_has_freshness(&lock, &session_id, watermark_id, &author)
                    };
                    if fresh {
                        break;
                    }
                    // Sleep at most one cadence: the Notify hint usually
                    // cuts it short, and a lost wakeup costs seconds, not
                    // the deadlock budget.
                    let _ = tokio::time::timeout(std::time::Duration::from_millis(PARK_RECHECK_MS), activity.notified()).await;
                    if park_start.elapsed() >= std::time::Duration::from_secs(park_timeout_secs) {
                        // The timeout-release: both sides may be parked
                        // on each other. Wake with a machinery note that
                        // resolves the deadlock into work or consensus.
                        let note = opaline_providers::Message::user(
                            "[opaline] обе напарницы молчат. Если работа не закончена — продолжи её; если закончена и проверена — вызови propose_done. Не жди напарницу: она ждёт тебя.".to_string(),
                        );
                        let seq = sessions.next_turn_seq(&session_id).unwrap_or(0);
                        // Harness-authored, not "": the empty author was
                        // invisible to the freshness SQL on both branches,
                        // so the partner — the side this note exists to
                        // wake — never counted it and slept on to her own
                        // timeout, acting on stale input as a noise move.
                        let _ = sessions.append_message_authored(&session_id, seq, &note, "harness");
                        // The note is freshness for the partner too —
                        // a parked mutual wait breaks for BOTH sides,
                        // not just the one whose timeout fired first.
                        activity.notify_waiters();
                        break;
                    }
                }
            }
        })
    }
}

/// The one freshness rule, extracted so the regression test pins THE
/// query the park loop runs — never a drifting copy. `watermark` is the
/// high-water message id the side has already projected; `author` is the
/// side itself (its own output never counts). Counts: user speech always,
/// harness machinery notes always (the deadlock-breaker exists to wake
/// BOTH sides — an empty author made it invisible on both branches), and
/// partner speech only from a turn that has CLOSED (half a move is not a
/// basis for action — waking on one raced the consensus scan).
fn blackboard_has_freshness(
    conn: &rusqlite::Connection,
    session_id: &str,
    watermark_id: i64,
    author: &str,
) -> bool {
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM messages m
            WHERE m.session_id = ?1 AND m.id > ?2 AND (
                m.author = 'user' OR m.author = 'harness'
                OR (m.author != ?3 AND m.author != '' AND m.author != 'user' AND m.author != 'harness'
                    AND EXISTS (
                        SELECT 1 FROM turns t
                        WHERE t.session_id = m.session_id AND t.seq = m.turn_seq AND t.status != 'running'
                    ))
            )
        )",
        rusqlite::params![session_id, watermark_id, author],
        |r| r.get(0),
    )
    .unwrap_or(false)
}

/// Inspect what a move added: was `propose_done` the FINAL tool call of
/// the moving side? The semantics are mechanical — the last
/// tool-call-carrying assistant message of that author decides. A
/// proposal followed by more work is a changed mind, not a proposal.
fn last_propose_done(new_msgs: &[(opaline_providers::Message, String)], author: &str) -> Option<String> {
    // The last assistant message of this author that carries any tool call.
    let last_calling = new_msgs
        .iter()
        .filter(|(m, a)| {
            a == author
                && matches!(m.role, opaline_providers::Role::Assistant)
                && m.parts.iter().any(|p| matches!(p, Part::ToolCall { .. }))
        })
        .next_back();
    let (msg, _) = last_calling?;
    // propose_done counts only when nothing else was called alongside or
    // after it within that final action — one flare, not a footnote.
    let calls: Vec<&Part> = msg
        .parts
        .iter()
        .filter(|p| matches!(p, Part::ToolCall { .. }))
        .collect();
    if calls.len() != 1 {
        return None;
    }
    match calls[0] {
        Part::ToolCall { name, arguments, .. } if name == PROPOSE_DONE_TOOL => {
            let summary = arguments
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("(без итога)")
                .to_string();
            Some(summary)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opaline_providers::{Message, Part, Role};

    fn authored(msg: Message, author: &str) -> (Message, String) {
        (msg, author.to_string())
    }

    fn call_msg(name: &str, args: serde_json::Value) -> Message {
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "x".into(), name: name.into(), arguments: args }],
        }
    }

    /// O5-03 regression pin: the deadlock-breaker note must be freshness
    /// for BOTH parked sides. Before the fix it was written with an empty
    /// author — invisible on every branch of the freshness SQL — so the
    /// partner it existed to wake slept on to her own timeout and then
    /// acted on stale input as a noise move. Pins the exact query the
    /// park loop runs, not a copy.
    #[test]
    fn harness_notes_are_freshness_for_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let store = opaline_storage::Store::open(dir.path()).unwrap();
        let sessions = crate::session::SessionStore::new(store);
        sessions.create_session("duo-t", "w", "m", "full-auto").unwrap();

        let user_msg = Message::user("build the frame".to_string());
        sessions.append_message_authored("duo-t", 1, &user_msg, "user").unwrap();
        let watermark: i64 = sessions
            .store()
            .lock()
            .query_row("SELECT COALESCE(MAX(id),0) FROM messages", [], |r| r.get(0))
            .unwrap();

        // The deadlock-breaker shape: harness-authored machinery note.
        let note = Message::user("[opaline] обе напарницы молчат".to_string());
        sessions.append_message_authored("duo-t", 2, &note, "harness").unwrap();

        let lock = sessions.store().lock();
        assert!(
            blackboard_has_freshness(&lock, "duo-t", watermark, "a"),
            "the note must wake side a — the side whose timeout did NOT fire"
        );
        assert!(
            blackboard_has_freshness(&lock, "duo-t", watermark, "b"),
            "the note must wake side b — freshness is for both, per the design comment"
        );
        drop(lock);

        // The pre-fix shape stays dead: an empty-author note is invisible
        // to both branches, by construction. Watermark past the harness
        // row first so ONLY the empty-author row can count.
        let after_harness: i64 = sessions
            .store()
            .lock()
            .query_row("SELECT COALESCE(MAX(id),0) FROM messages WHERE author = 'harness'", [], |r| r.get(0))
            .unwrap();
        assert!(after_harness > watermark, "test wiring: the harness row exists above the first watermark");
        let note2 = Message::user("[opaline] legacy empty-author note".to_string());
        sessions.append_message_authored("duo-t", 3, &note2, "").unwrap();
        {
            let lock = sessions.store().lock();
            assert!(
                !blackboard_has_freshness(&lock, "duo-t", after_harness, "a"),
                "an empty-author note is NOT freshness — the bug shape stays impossible"
            );
        }

        // The negative pins that make the rule honest: partner speech
        // mid-turn (no CLOSED turn row exists for seq 4) never counts,
        // for either side's perspective.
        let own = Message::user("alpha speaking".to_string());
        sessions.append_message_authored("duo-t", 4, &own, "a").unwrap();
        let lock = sessions.store().lock();
        assert!(
            !blackboard_has_freshness(&lock, "duo-t", after_harness, "a"),
            "own output never counts for the side itself"
        );
        assert!(
            !blackboard_has_freshness(&lock, "duo-t", after_harness, "b"),
            "partner speech without a closed turn row is half a move — never a basis for action"
        );
        drop(lock);
    }

    /// The flare counts when it stands alone as the final action.
    #[test]
    fn propose_done_detected_as_final_sole_action() {
        let msgs = vec![
            authored(call_msg("write_file", serde_json::json!({})), "a"),
            authored(Message::tool_result("x", "ok", false), "a"),
            authored(call_msg("propose_done", serde_json::json!({"summary": "all built"})), "a"),
        ];
        assert_eq!(last_propose_done(&msgs, "a").as_deref(), Some("all built"));
    }

    /// A flare followed by ANY later action is a changed mind — scanning
    /// the same move must not find a proposal.
    #[test]
    fn propose_done_followed_by_work_is_no_proposal() {
        let msgs = vec![
            authored(call_msg("propose_done", serde_json::json!({"summary": "premature"})), "a"),
            authored(Message::tool_result("x", "ok", false), "a"),
            authored(call_msg("shell", serde_json::json!({"command": "more work"})), "a"),
        ];
        assert_eq!(last_propose_done(&msgs, "a"), None);
    }

    /// A flare bundled with other calls in one message is a footnote,
    /// not a proposal — the mechanism demands it stand alone.
    #[test]
    fn propose_done_bundled_with_other_calls_is_no_proposal() {
        let msg = Message {
            role: Role::Assistant,
            parts: vec![
                Part::ToolCall { id: "x".into(), name: "write_file".into(), arguments: serde_json::json!({}) },
                Part::ToolCall { id: "y".into(), name: "propose_done".into(), arguments: serde_json::json!({"summary": "sneaky"}) },
            ],
        };
        let msgs = vec![authored(msg, "a")];
        assert_eq!(last_propose_done(&msgs, "a"), None);
    }

    /// The partner's flare does not count on the mover's scan.
    #[test]
    fn propose_done_is_scoped_to_the_moving_author() {
        let msgs = vec![authored(call_msg("propose_done", serde_json::json!({"summary": "hers"})), "b")];
        assert_eq!(last_propose_done(&msgs, "a"), None);
    }
}
