//! The mirrored transcript projection — the mechanic that makes duo a
//! dialogue instead of a soliloquy. Each model reads the shared
//! transcript from its own chair: its own speech stays assistant-role,
//! the partner's speech arrives as user-role text with a name prefix,
//! the human's input arrives as user-role with the `[пользователь]`
//! prefix — distinct from the partner's, because both ride the same
//! role and the model must know which voice is the paying customer.
//!
//! Why not raw transcripts: a model reading its partner's messages as
//! assistant-role cannot tell them from its own — it would continue the
//! partner's sentences as if it had written them, and the pair collapses
//! into one voice with two API keys.
//!
//! The projection is built fresh at every handoff from the persisted
//! authored transcript — never mutated, never compacted. Truncation for
//! small context windows happens HERE, at projection time, with an
//! honest omission marker; the full truth always stays in the database.

use opaline_providers::{Message, Part, Role};

/// How partner-authored work reads inside the projection. Tool calls and
/// their results fold into the user-role text as bracketed lines — the
/// substance of what the partner DID, without wire parts a user message
/// cannot legally carry.
const TOOL_RESULT_PREVIEW: usize = 300;

/// Build the transcript as `self_author` should see it.
///
/// - own assistant speech and tool results: verbatim, pairing intact
/// - partner speech: user-role, `[напарница <label>]:` prefix, tools folded
///   in as bracketed lines
/// - human input (author `user`): user-role, `[пользователь]:` prefix
/// - machinery notes (empty author): verbatim — they already speak their
///   own provenance in the `[opaline]` bracket
///
/// `max_bytes` bounds the projected size: over budget, the oldest middle
/// messages are dropped at a user-role boundary (never mid-tool-block)
/// and replaced with the honest omission note.
pub fn project_for(
    authored: &[(Message, String)],
    self_author: &str,
    partner_label: &str,
    max_bytes: usize,
) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    // Partner content accumulates across consecutive messages into one
    // user-role block — a partner turn is often text + calls + results +
    // more text, and thirty tiny user messages would read as noise.
    let mut pending = String::new();
    for (msg, author) in authored {
        let mine = !self_author.is_empty() && author == self_author;
        match msg.role {
            Role::Assistant if mine => {
                flush_pending(&mut out, &mut pending);
                out.push(msg.clone());
            }
            Role::Tool if mine => {
                flush_pending(&mut out, &mut pending);
                out.push(msg.clone());
            }
            Role::Assistant => {
                // The partner speaks: text folds in under her name, tool
                // calls become bracketed action lines.
                for part in &msg.parts {
                    match part {
                        Part::Text { text } if !text.trim().is_empty() => {
                            if !pending.is_empty() {
                                pending.push('\n');
                            }
                            pending.push_str(&format!("[напарница {partner_label}]: {text}"));
                        }
                        Part::ToolCall { name, arguments, .. } => {
                            let args = serde_json::to_string(arguments).unwrap_or_default();
                            pending.push_str(&format!("\n[напарница вызвала {name}: {}]", truncate(&args, 160)));
                        }
                        _ => {}
                    }
                }
            }
            Role::Tool => {
                // Partner tool results: the evidence of what her actions
                // returned, folded into the same block. The content rides
                // ToolResult parts — never Text — so it is extracted from
                // where it actually lives.
                let text = msg
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolResult { content, .. } => Some(content.as_str()),
                        Part::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                pending.push_str(&format!("\n[результат: {}]", truncate(&text, TOOL_RESULT_PREVIEW)));
            }
            Role::User => {
                flush_pending(&mut out, &mut pending);
                if author == "user" {
                    out.push(prefixed_user(msg, "[пользователь]: "));
                } else {
                    // Meter telemetry does not project: it is the harness
                    // talking to the HUMAN about token spend, and feeding
                    // it to the partner burns the exact tokens it counts.
                    // Orchestrator notes (`[opaline]` without the meter
                    // tag) pass verbatim — their bracket is the honest
                    // provenance and they carry coordination substance.
                    let is_meter = msg.parts.iter().any(|p| matches!(p, Part::Text { text } if text.starts_with("[opaline meter]")));
                    if !is_meter {
                        out.push(msg.clone());
                    }
                }
            }
            Role::System => {
                flush_pending(&mut out, &mut pending);
                out.push(msg.clone());
            }
        }
    }
    flush_pending(&mut out, &mut pending);

    truncate_middle(out, max_bytes)
}

fn flush_pending(out: &mut Vec<Message>, pending: &mut String) {
    if !pending.trim().is_empty() {
        out.push(Message::user(std::mem::take(pending)));
    } else {
        pending.clear();
    }
}

/// Prepend the prefix to the first text part of a user message — the
/// human's voice must read differently from the partner's even though
/// both arrive in the same role.
fn prefixed_user(msg: &Message, prefix: &str) -> Message {
    let mut parts = Vec::with_capacity(msg.parts.len());
    let mut done = false;
    for part in &msg.parts {
        match part {
            Part::Text { text } if !done => {
                parts.push(Part::Text { text: format!("{prefix}{text}") });
                done = true;
            }
            other => parts.push(other.clone()),
        }
    }
    Message { role: msg.role.clone(), parts }
}

/// The truncation contract: the FIRST user message (the original task)
/// and the most recent tail survive; the dropped middle is replaced by
/// an honest note. Cutting happens only at user-role boundaries — a
/// tail that opens with an orphaned tool result or ends with an
/// unanswered tool call is a wire-level 400 at strict providers.
fn truncate_middle(projection: Vec<Message>, max_bytes: usize) -> Vec<Message> {
    // Honest byte accounting: every part counts at its real content size.
    // The blind version counted ToolResult and Image as a flat 64 — one
    // screenshot (768KB base64) or one large file read silently blew the
    // projection to 12x the budget, and every completion carried it at
    // input-token prices. Reasoning is the sole exclusion: no provider
    // accepts it echoed back, so it never hits the wire.
    let size = |m: &Message| {
        m.parts
            .iter()
            .map(|p| match p {
                Part::Text { text } => text.len(),
                Part::ToolCall { arguments, .. } => arguments.to_string().len(),
                Part::ToolResult { content, .. } => content.len(),
                Part::Image { data, .. } => data.len(),
                _ => 64,
            })
            .sum::<usize>()
    };
    let total: usize = projection.iter().map(&size).sum();
    if total <= max_bytes {
        return projection;
    }
    if projection.len() < 4 {
        return projection;
    }

    // The head: everything up to and including the first user message
    // (the task that opened the work). Usually exactly one message.
    let mut head_len = 0usize;
    for (i, m) in projection.iter().enumerate() {
        head_len = i + 1;
        if matches!(m.role, Role::User) {
            break;
        }
    }
    let head: Vec<Message> = projection[..head_len].to_vec();
    let head_bytes: usize = head.iter().map(&size).sum();

    // The tail: walk backwards from the newest message, accumulating
    // until the remaining budget is spent — then advance the cut forward
    // to the next user-role boundary so no tool block is orphaned.
    let budget = max_bytes.saturating_sub(head_bytes + 256);
    let mut acc = 0usize;
    let mut tail_start = projection.len();
    for i in (head_len..projection.len()).rev() {
        let s = size(&projection[i]);
        if acc + s > budget && acc > 0 {
            break;
        }
        acc += s;
        tail_start = i;
        if acc >= budget {
            break;
        }
    }
    while tail_start < projection.len() && !matches!(projection[tail_start].role, Role::User) {
        tail_start += 1;
    }
    if tail_start >= projection.len() {
        // No clean boundary exists — better the whole transcript over
        // budget than a corrupt one.
        return projection;
    }
    if tail_start <= head_len {
        return projection;
    }

    let dropped = tail_start - head_len;
    let mut out = head;
    out.push(Message::user(format!(
        "[opaline] {dropped} ранних сообщений опущены из этого контекста ради окна модели — полный транскрипт сохранён в сессии, ничего не потеряно"
    )));
    out.extend_from_slice(&projection[tail_start..]);
    out
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authored(msg: Message, author: &str) -> (Message, String) {
        (msg, author.to_string())
    }

    fn assistant_text(text: &str) -> Message {
        Message { role: Role::Assistant, parts: vec![Part::Text { text: text.into() }] }
    }

    fn assistant_call(name: &str, args: serde_json::Value) -> Message {
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { id: "c1".into(), name: name.into(), arguments: args }],
        }
    }

    fn tool_result(text: &str) -> Message {
        Message::tool_result("c1", text, false)
    }

    /// The mirror itself: same transcript, two projections — A reads her
    /// own words as assistant and B's as the partner's voice, B reads the
    /// exact inverse. Neither ever meets a mirror.
    #[test]
    fn projections_mirror_each_other() {
        let transcript = vec![
            authored(Message::user("build the thing"), "user"),
            authored(assistant_text("I will start with the frame"), "a"),
            authored(assistant_text("good plan, I will do the wiring"), "b"),
        ];
        let for_a = project_for(&transcript, "a", "glm", 1_000_000);
        let for_b = project_for(&transcript, "b", "swe", 1_000_000);

        // A's view: own message assistant, B's user-prefixed.
        assert!(matches!(for_a[1].role, Role::Assistant), "own speech stays assistant");
        assert!(matches!(for_a[2].role, Role::User), "partner speech becomes user");
        let b_text = match &for_a[2].parts[0] {
            Part::Text { text } => text.clone(),
            _ => panic!(),
        };
        assert!(b_text.contains("[напарница glm]"), "partner name rides: {b_text}");

        // B's view: the exact inverse.
        assert!(matches!(for_b[1].role, Role::User), "A's speech is partner speech for B");
        assert!(matches!(for_b[2].role, Role::Assistant), "B's own stays assistant");
    }

    /// Tool blocks keep wire legality: own calls and results pass verbatim
    /// in order (strict providers demand the pairing), the partner's fold
    /// into bracketed text a user message can legally carry.
    #[test]
    fn tool_blocks_project_legally() {
        let transcript = vec![
            authored(Message::user("fix it"), "user"),
            authored(assistant_call("write_file", serde_json::json!({"path": "x.rs"})), "a"),
            authored(tool_result("written ok"), "a"),
            authored(assistant_call("read_file", serde_json::json!({"path": "x.rs"})), "b"),
            authored(tool_result("file contents here"), "b"),
            authored(assistant_text("the file looks right"), "b"),
        ];
        let for_a = project_for(&transcript, "a", "glm", 1_000_000);

        // Own call and result: verbatim, roles intact.
        assert!(matches!(for_a[1].role, Role::Assistant));
        assert!(matches!(for_a[2].role, Role::Tool));
        assert!(
            matches!(&for_a[1].parts[0], Part::ToolCall { name, .. } if name == "write_file"),
            "own tool call survives verbatim"
        );

        // The partner's whole block is ONE user message carrying the
        // action line, the result, and her final words.
        let partner = &for_a[3];
        assert!(matches!(partner.role, Role::User));
        let text = match &partner.parts[0] {
            Part::Text { text } => text.clone(),
            _ => panic!(),
        };
        assert!(text.contains("напарница вызвала read_file"), "action line: {text}");
        assert!(text.contains("file contents here"), "result folded: {text}");
        assert!(text.contains("the file looks right"), "her words: {text}");
    }

    /// O5-03 wire-legality pin: the concurrent blackboard interleaves
    /// partner speech BETWEEN one side's assistant(ToolCall) and its
    /// tool_result — the rows are independent inserts in one SQLite, so
    /// this ordering is not exotic but Tuesday. The projection folds the
    /// partner's move into a user block, which lands mid-batch; strict
    /// wire families (OpenAI: tool results must immediately follow the
    /// call) answer 400. The pin: after normalize_for_wire the transcript
    /// is grammatical — no violations, content preserved.
    #[test]
    fn partner_speech_mid_tool_round_normalizes_to_a_legal_wire() {
        let transcript = vec![
            authored(Message::user("fix it"), "user"),
            authored(assistant_call("write_file", serde_json::json!({"path": "x.rs"})), "a"),
            // The partner's move lands here — mid-round, before the result.
            authored(assistant_text("I checked the wiring meanwhile"), "b"),
            authored(tool_result("written ok"), "a"),
        ];
        let projected = project_for(&transcript, "a", "glm", 1_000_000);

        // Sanity on the shape under test: the partner block really did
        // land between the call and its result — otherwise the pin tests
        // nothing.
        let roles: Vec<Role> = projected.iter().map(|m| m.role).collect();
        let call_pos = roles.iter().position(|r| matches!(r, Role::Assistant)).expect("own call present");
        let result_pos = roles.iter().position(|r| matches!(r, Role::Tool)).expect("own result present");
        assert!(
            roles[call_pos + 1..result_pos].iter().any(|r| matches!(r, Role::User)),
            "the interleave exists in the projection: user-role partner speech between call and result — {roles:?}"
        );

        let normalized = opaline_providers::normalize_for_wire(&projected);
        let violations = opaline_providers::validate_wire_grammar(&normalized);
        assert!(
            violations.is_empty(),
            "strict providers would 400 this transcript — normalization must repair the interleave: {violations:?}"
        );
        // Content honesty: the partner's words survived the reorder —
        // normalization moves messages, never rewrites them.
        let all_text: String = normalized
            .iter()
            .flat_map(|m| m.parts.iter())
            .filter_map(|p| match p {
                Part::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(all_text.contains("I checked the wiring meanwhile"), "partner speech preserved: {all_text}");
    }

    /// The human's voice is distinct from the partner's — both ride the
    /// user role, and without the prefix the model cannot tell who pays.
    #[test]
    fn user_input_carryes_the_human_prefix() {
        let transcript = vec![
            authored(Message::user("build the thing"), "user"),
            authored(Message::user("[opaline] harness note about a tool"), ""),
        ];
        let for_a = project_for(&transcript, "a", "glm", 1_000_000);
        let first = match &for_a[0].parts[0] {
            Part::Text { text } => text.clone(),
            _ => panic!(),
        };
        assert!(first.starts_with("[пользователь]: "), "human prefixed: {first}");
        let second = match &for_a[1].parts[0] {
            Part::Text { text } => text.clone(),
            _ => panic!(),
        };
        assert!(second.starts_with("[opaline]"), "machinery verbatim, not double-labeled: {second}");
    }

    /// Truncation: over budget, the oldest middle goes, the task and the
    /// recent tail survive, the note says honestly what happened — and
    /// the cut never lands inside a tool block.
    #[test]
    fn truncation_keeps_edges_and_cuts_clean() {
        let mut transcript = vec![authored(Message::user("the original task"), "user")];
        // Ten rounds of alternating speech with tool blocks on A's side.
        for i in 0..10 {
            transcript.push(authored(assistant_call("shell", serde_json::json!({"command": format!("step {i}")})), "a"));
            transcript.push(authored(tool_result(&format!("output of step {i}")), "a"));
            transcript.push(authored(assistant_text(&format!("partner comment {i} with some padding text to weigh")), "b"));
        }
        let full = project_for(&transcript, "a", "glm", 1_000_000);
        let full_len = full.len();

        // Budget tuned to force a drop but keep the tail.
        let truncated = project_for(&transcript, "a", "glm", 700);
        assert!(truncated.len() < full_len, "truncated: {} vs full: {}", truncated.len(), full_len);

        // The task survives first.
        let head = match &truncated[0].parts[0] {
            Part::Text { text } => text.clone(),
            _ => panic!(),
        };
        assert!(head.contains("the original task"), "task survives: {head}");

        // The honest note rides second.
        let note = match &truncated[1].parts[0] {
            Part::Text { text } => text.clone(),
            _ => panic!(),
        };
        assert!(note.contains("опущены"), "omission is confessed: {note}");

        // No orphaned tool parts: every Tool message follows an Assistant
        // carrying the call — scan the projection for the invariant.
        for (i, m) in truncated.iter().enumerate() {
            if matches!(m.role, Role::Tool) {
                assert!(i > 0, "tool result at position 0 is an orphan");
                let prev = &truncated[i - 1];
                // Either the assistant directly precedes it, or another
                // tool result of the same batch does.
                assert!(
                    matches!(prev.role, Role::Assistant | Role::Tool),
                    "tool result at {i} orphaned after {:?}",
                    prev.role
                );
            }
        }
        // And no assistant ends the projection with an unanswered call.
        if let Some(last) = truncated.last() {
            if matches!(last.role, Role::Assistant) {
                let has_call = last.parts.iter().any(|p| matches!(p, Part::ToolCall { .. }));
                assert!(!has_call, "projection ends on an unanswered tool call");
            }
        }
    }

    /// The byte-estimator regression: a single large tool result must count
    /// at its real size. The blind version counted it as 64 bytes — the
    /// projection then sailed past the budget unnoticed, and every
    /// completion carried the fat at input-token prices.
    #[test]
    fn oversized_tool_results_trigger_truncation() {
        let big = "x".repeat(200_000);
        // Partner speech after the fat result supplies the user-role
        // boundary the truncator legitimately needs — pairing protection
        // for strict wires. (A tail with no boundary at all is the
        // documented give-up edge: better over-budget than wire-corrupt.)
        let transcript = vec![
            authored(Message::user("do the task"), "user"),
            authored(assistant_call("read_file", serde_json::json!({"path": "big.rs"})), "a"),
            authored(tool_result(&big), "a"),
            authored(assistant_text("read it, now what"), "a"),
            authored(assistant_text("partner says: checking your work now"), "b"),
            authored(assistant_text("looks right to me, ship it"), "b"),
        ];
        let proj = project_for(&transcript, "a", "b", 10_000);
        let total: usize = proj
            .iter()
            .map(|m| {
                m.parts
                    .iter()
                    .map(|p| match p {
                        Part::Text { text } => text.len(),
                        Part::ToolResult { content, .. } => content.len(),
                        _ => 64,
                    })
                    .sum::<usize>()
            })
            .sum();
        assert!(total < 10_000 + 4096, "truncation must engage against real content sizes, got {total}");
        let marker = proj.iter().any(|m| {
            m.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("опущены")))
        });
        assert!(marker, "the honest omission marker rides the truncated projection");
    }

}

