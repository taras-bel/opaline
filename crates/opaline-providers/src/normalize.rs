//! Wire-grammar normalization for the canonical message model.
//!
//! Both strict wire families share one invariant the canonical model does
//! NOT enforce structurally: the tool results of a batch must follow their
//! assistant tool-call message with NOTHING in between. OpenAI rejects "an
//! assistant message with 'tool_calls' must be followed by tool messages";
//! Anthropic requires every tool_result in the first blocks of the very
//! next user message after tool_use.
//!
//! The harness inserts user-role traffic wherever it arises — vision image
//! notes land after the INDIVIDUAL tool result that produced them (inside
//! the batch when a sibling call is still pending), meter lines, compaction
//! notices, steering insertions. Legal in the canonical model, a hard 400
//! on the wire. Four independent insertion points knew nothing of each
//! other; this module is the single point where the grammar is enforced.
//!
//! Two halves, deliberately separate:
//! - [`normalize_for_wire`] REPAIRS production transcripts by reordering —
//!   content is never altered, only placement. A dead session is worse
//!   than a reordered note.
//! - [`validate_wire_grammar`] / [`WireStrict`] REFUSE anything invalid —
//!   the test-time tripwire. A normalized request must validate clean;
//!   if it does not, the normalizer itself is buggy and tests must burn.

use crate::types::{CompletionRequest, Message, Part, Role};
use crate::Provider;
use crate::EventStream;

fn tool_call_ids(m: &Message) -> Vec<&str> {
    if m.role != Role::Assistant {
        return Vec::new();
    }
    m.parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

fn tool_result_id(m: &Message) -> Option<&str> {
    if m.role != Role::Tool {
        return None;
    }
    m.parts.iter().find_map(|p| match p {
        Part::ToolResult { call_id, .. } => Some(call_id.as_str()),
        _ => None,
    })
}

/// Reorder canonical history so every tool batch is wire-grammatical.
///
/// The transform, exactly:
/// - an assistant message carrying tool calls is followed — immediately and
///   uninterruptedly — by the tool results of those calls, in the order the
///   results originally appeared;
/// - any non-tool message that was interleaved INSIDE the batch (vision
///   image notes first among them) moves intact to just after the batch's
///   final result, original relative order preserved;
/// - a tool result whose call never appears in the transcript (compaction
///   or a transcript edit gone wrong) cannot pair — it becomes a bracketed
///   user note so the information survives instead of killing the session;
/// - a tool call whose result never arrived (truncation, edit damage)
///   gains a synthetic error result saying exactly that, because an
///   unpaired call is a guaranteed 400 while a honest error result is
///   information the model can act on.
pub fn normalize_for_wire(messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len() + 2);
    let mut i = 0usize;
    while i < messages.len() {
        let m = &messages[i];
        let calls = tool_call_ids(m);
        if calls.is_empty() {
            // A bare tool result with no preceding call batch is an orphan.
            if let Some(call_id) = tool_result_id(m) {
                out.push(orphan_result_as_user_note(m, call_id));
            } else {
                out.push(m.clone());
            }
            i += 1;
            continue;
        }

        out.push(m.clone());
        i += 1;

        // Collect this batch's region: everything up to the next message
        // that is neither a tool result of this batch nor harness traffic
        // interleaved with one. In practice the runtime emits results in
        // batch order possibly with user notes between them; scanning to
        // the first message that cannot belong covers every producer
        // without depending on that accident.
        let mut results: Vec<Message> = Vec::new();
        let mut deferred: Vec<Message> = Vec::new();
        while i < messages.len() {
            let next = &messages[i];
            if tool_result_id(next).is_some_and(|id| calls.contains(&id)) {
                results.push(next.clone());
                i += 1;
                continue;
            }
            // A tool result for a DIFFERENT batch or the next assistant /
            // real user turn ends the collection scan. Harness user notes
            // and images are deferred only while we are still inside the
            // batch region — once a non-batch tool result or assistant
            // message shows up, everything after is ordinary flow.
            if next.role == Role::User && results.len() < calls.len() {
                // Only defer while results are still outstanding: a user
                // note after the LAST result already sits legally.
                deferred.push(next.clone());
                i += 1;
                continue;
            }
            break;
        }

        // Emit the batch's results in their original relative order, then
        // synthesize honest errors for calls whose result never arrived.
        let mut answered: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for r in &results {
            if let Some(id) = tool_result_id(r) {
                answered.insert(id);
            }
            out.push(r.clone());
        }
        for id in &calls {
            if !answered.contains(id) {
                out.push(Message::tool_result(
                    id.to_string(),
                    "[opaline] this tool call has no result in the transcript — it was lost to truncation or a transcript edit. Nothing it would have returned is available; do not assume its output.",
                    true,
                ));
            }
        }
        out.extend(deferred);
    }
    out
}

/// Orphaned results carry real output the model once produced — dropping
/// them silently would erase information, pairing them is impossible.
/// The bracketed user note is the established harness-provenance shape.
fn orphan_result_as_user_note(m: &Message, call_id: &str) -> Message {
    let content = m
        .parts
        .iter()
        .find_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .unwrap_or_default();
    Message::user(format!(
        "[opaline] detached tool result (call {call_id} — its tool call is missing from the transcript): {}",
        content.chars().take(2000).collect::<String>()
    ))
}

/// Validate the wire grammar WITHOUT repairing. Returns one human-readable
/// string per violation — empty means the transcript is wire-grammatical.
/// This is the invariant checker both the WireStrict provider and tests
/// use; production runs the repair, tests run the refusal.
pub fn validate_wire_grammar(messages: &[Message]) -> Vec<String> {
    let mut violations = Vec::new();
    let mut i = 0usize;
    while i < messages.len() {
        let m = &messages[i];
        let calls = tool_call_ids(m);
        if calls.is_empty() {
            if let Some(id) = tool_result_id(m) {
                violations.push(format!("orphan tool result (call {id}) with no preceding tool call"));
            }
            i += 1;
            continue;
        }
        // Every result of this batch must be the IMMEDIATELY following
        // messages — nothing interleaved, none missing, no duplicates.
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut j = i + 1;
        while j < messages.len() {
            match tool_result_id(&messages[j]) {
                Some(id) if calls.contains(&id) => {
                    if !seen.insert(id) {
                        violations.push(format!("duplicate tool result for call {id}"));
                    }
                    j += 1;
                }
                _ => break,
            }
        }
        for id in &calls {
            if !seen.contains(id) {
                violations.push(format!("tool call {id} has no adjacent result"));
            }
        }
        if j - (i + 1) > calls.len() {
            violations.push("tool batch contains more results than calls".to_string());
        }
        // Anything non-tool between the assistant message and the end of
        // its results is the canonical failure this module exists for.
        if j < messages.len() && (j - i) <= calls.len() {
            if let Some(next_role) = Some(messages[j].role) {
                if next_role != Role::Assistant && tool_result_id(&messages[j]).is_none() && j - i <= calls.len() {
                    violations.push(format!(
                        "{next_role:?} message interleaves a tool batch at index {j}"
                    ));
                }
            }
        }
        i = j.max(i + 1);
    }
    violations
}

/// A provider wrapper that REFUSES to send a wire-invalid request.
///
/// Unit and integration tests wrap their scripted providers in this: any
/// runtime path — compaction, vision injection, duo projection, freehand
/// adoption — that produces an ungrammatical transcript fails the test
/// loudly at the exact call site, on every OS, for free. Production never
/// wraps: it normalizes instead.
pub struct WireStrict<P> {
    inner: P,
}

impl<P> WireStrict<P> {
    pub fn new(inner: P) -> Self {
        WireStrict { inner }
    }

    /// Validate a request the way the wrapper would, without streaming —
    /// exposed so tests can assert on transcripts directly.
    pub fn check(req: &CompletionRequest) -> Vec<String> {
        validate_wire_grammar(&req.messages)
    }
}

#[async_trait::async_trait]
impl<P: Provider> Provider for WireStrict<P> {
    async fn stream_completion(&self, req: CompletionRequest) -> anyhow::Result<EventStream> {
        let violations = validate_wire_grammar(&req.messages);
        if !violations.is_empty() {
            anyhow::bail!(
                "wire-grammar violation ({}): {} — the runtime produced a transcript no strict provider accepts; fix the producer, do not weaken this check",
                violations.len(),
                violations.join("; ")
            );
        }
        self.inner.stream_completion(req).await
    }

    fn name(&self) -> &str {
        self.inner.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assistant_with_calls(ids: &[&str]) -> Message {
        Message {
            role: Role::Assistant,
            parts: ids
                .iter()
                .map(|id| Part::ToolCall {
                    id: id.to_string(),
                    name: "read_file".into(),
                    arguments: json!({}),
                })
                .collect(),
        }
    }

    #[test]
    fn clean_batch_validates_and_passes_through() {
        let msgs = vec![
            Message::user("hi"),
            assistant_with_calls(&["a", "b"]),
            Message::tool_result("a", "ra", false),
            Message::tool_result("b", "rb", false),
            Message::assistant_text("done"),
        ];
        assert!(validate_wire_grammar(&msgs).is_empty());
        let normalized = normalize_for_wire(&msgs);
        assert_eq!(normalized.len(), msgs.len());
    }

    #[test]
    fn interleaved_user_note_moves_after_the_batch() {
        let msgs = vec![
            assistant_with_calls(&["a", "b"]),
            Message::tool_result("a", "ra", false),
            Message::user("[opaline: image output from tool 'a']"),
            Message::tool_result("b", "rb", false),
        ];
        let v = validate_wire_grammar(&msgs);
        assert!(!v.is_empty(), "interleaving must violate: {v:?}");
        let n = normalize_for_wire(&msgs);
        assert!(validate_wire_grammar(&n).is_empty(), "normalized must validate: {:?}", validate_wire_grammar(&n));
        // Order: assistant, ra, rb, note.
        assert_eq!(tool_result_id(&n[1]), Some("a"));
        assert_eq!(tool_result_id(&n[2]), Some("b"));
        assert_eq!(n[3].role, Role::User);
    }

    #[test]
    fn missing_result_is_synthesized_honestly() {
        let msgs = vec![
            assistant_with_calls(&["a", "b"]),
            Message::tool_result("a", "ra", false),
        ];
        let n = normalize_for_wire(&msgs);
        assert!(validate_wire_grammar(&n).is_empty());
        let synth = n.iter().find(|m| tool_result_id(m) == Some("b")).expect("synthesized result for b");
        match &synth.parts[0] {
            Part::ToolResult { is_error, content, .. } => {
                assert!(is_error);
                assert!(content.contains("no result in the transcript"), "{content}");
            }
            _ => panic!("expected tool result"),
        }
    }

    #[test]
    fn orphan_result_becomes_a_user_note() {
        let msgs = vec![
            Message::user("start"),
            Message::tool_result("ghost", "important output", false),
            Message::assistant_text("ok"),
        ];
        let n = normalize_for_wire(&msgs);
        assert!(validate_wire_grammar(&n).is_empty(), "{:?}", validate_wire_grammar(&n));
        let note = n.iter().find(|m| m.role == Role::User && m.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("detached tool result"))));
        assert!(note.is_some(), "orphan must surface as a bracketed user note");
        assert!(note.unwrap().parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("important output"))));
    }

    #[test]
    fn meter_and_compaction_notes_after_a_batch_stay_put() {
        // The meter lands after the full batch already — normalization must
        // not move what is already legal, and validation must agree.
        let msgs = vec![
            assistant_with_calls(&["a"]),
            Message::tool_result("a", "ra", false),
            Message::user("[opaline meter] iter 1"),
            Message::assistant_text("next"),
        ];
        assert!(validate_wire_grammar(&msgs).is_empty());
        let n = normalize_for_wire(&msgs);
        assert_eq!(n.len(), msgs.len(), "no spurious moves");
    }

    #[test]
    fn multiple_batches_normalize_independently() {
        let msgs = vec![
            assistant_with_calls(&["a", "b"]),
            Message::tool_result("a", "ra", false),
            Message::user("note inside batch one"),
            Message::tool_result("b", "rb", false),
            assistant_with_calls(&["c"]),
            Message::user("note before c's result"),
            Message::tool_result("c", "rc", false),
            Message::assistant_text("end"),
        ];
        let n = normalize_for_wire(&msgs);
        assert!(validate_wire_grammar(&n).is_empty(), "{:?}", validate_wire_grammar(&n));
    }
}
