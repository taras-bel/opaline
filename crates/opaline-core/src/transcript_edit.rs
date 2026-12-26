//! Transcript self-editing — the Freehand crown, reimplemented for
//! opaline's canonical message store. The thesis their measurements
//! support: for FRONTIER models, the model itself is the best judge of
//! what in its context still matters — better than any fixed-threshold
//! compaction rule, because it knows what it still needs. For weaker
//! models the same freedom is a loaded gun (their own bench shows the
//! reversal), which is why this machinery exists but is OFF by default
//! and rides an opt-in runtime profile.
//!
//! The protocol, adopted faithfully from their proven shape:
//!
//! - After every iteration the runtime projects the transcript to
//!   `.opaline/transcript-<session>.json` — canonical messages, pretty
//!   printed, sha256 + length recorded.
//! - The model edits that file with its ordinary tools (shell, fs —
//!   no special machinery, which is the entire point).
//! - Before the next completion, the runtime hashes the file. Unchanged
//!   → nothing. Changed → parse and validate; invalid → bracketed
//!   harness note, in-memory transcript survives. Valid → adopt, with
//!   the TAIL re-appended: messages that landed after the last write
//!   (the very tool result of the edit command, meter lines) must not
//!   be silently eaten by the edit.
//! - Validation is structural + the API as backstop: malformed shapes
//!   die in-process; provider-rejected edits revert to last_good with
//!   the error shown — the edit is provisional until the API accepts it.
//!
//! Structural validation is what canonical format buys over their
//! wire-native approach: tool-call/result pairing is checkable HERE,
//! so most broken edits never reach the wire at all.

use opaline_providers::{Message, Part};
use std::path::{Path, PathBuf};

/// What one adoption check concluded. The runtime maps these onto
// history replacement + harness notes; the machinery itself is pure.
pub enum AdoptOutcome {
    /// File untouched since the last write — the common case, zero cost.
    Unchanged,
    /// A valid edit: replace history with these messages. The note
    /// tells the model its edit landed (and how much tail was kept).
    Adopted { messages: Vec<Message>, note: String },
    /// The file changed but doesn't parse or fails structural rules —
    /// in-memory transcript survives, the note explains why.
    Invalid { note: String },
}

pub struct TranscriptProjection {
    path: PathBuf,
    sha: String,
    saved_len: usize,
    /// The last API-accepted transcript — the revert target when the
    /// provider rejects an edit. Written through to disk alongside the
    /// projection so a crash loses nothing.
    last_good: Vec<Message>,
    /// An adopted edit not yet accepted by the API — provisional state.
    pub edited_pending: bool,
    /// History length at the moment the pending edit was adopted. The
    /// revert target is last_good PLUS whatever was appended after this
    /// mark — those messages are physically executed tool results, and
    /// a revert that drops them rewrites reality.
    len_at_adoption: usize,
}

impl TranscriptProjection {
    pub fn path_for(workspace: &Path, session_id: &str) -> PathBuf {
        workspace.join(".opaline").join(format!("transcript-{session_id}.json"))
    }

    /// Resume or create: if a projection exists on disk and parses, the
    /// session continues with it as the baseline — restarts don't
    /// amnesia the editing channel.
    pub fn open(workspace: &Path, session_id: &str, current: &[Message]) -> Self {
        let path = Self::path_for(workspace, session_id);
        let mut proj = Self {
            path,
            sha: String::new(),
            saved_len: 0,
            last_good: current.to_vec(),
            edited_pending: false,
            len_at_adoption: 0,
        };
        // First write establishes the baseline the edit-detection diffs.
        let _ = proj.write(current);
        proj
    }

    pub fn file_path(&self) -> &Path {
        &self.path
    }

    /// Project the transcript to disk and record the baseline hash.
    /// Called after each iteration — write failure is silent because
    /// a read-only workspace must not kill the turn; editing simply
    /// doesn't work there.
    pub fn write(&mut self, messages: &[Message]) -> std::io::Result<()> {
        self.write_stamped(messages, None)
    }

    /// write + the store watermark — see render_with_watermark for why
    /// the stamp exists. Callers without store access degrade to plain
    /// write; the runtime path always stamps.
    pub fn write_stamped(&mut self, messages: &[Message], watermark: Option<i64>) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = render_with_watermark(messages, watermark);
        std::fs::write(&self.path, &body)?;
        self.sha = sha256(body.as_bytes());
        self.saved_len = messages.len();
        if !self.edited_pending {
            // Only API-accepted states become the revert target —
            // otherwise the safety copy is the very edit that failed.
            let good_path = self.path.with_extension("last_good.json");
            let _ = std::fs::write(good_path, &body);
            self.last_good = messages.to_vec();
        }
        Ok(())
    }

    /// Check the file against the baseline and adopt when edited.
    /// `current` is the in-memory history — the tail beyond saved_len
    /// is what must survive the edit.
    pub fn adopt_if_edited(&mut self, current: &[Message]) -> AdoptOutcome {
        let Ok(body) = std::fs::read_to_string(&self.path) else {
            return AdoptOutcome::Unchanged; // deleted or unreadable — nothing to adopt
        };
        if sha256(body.as_bytes()) == self.sha {
            return AdoptOutcome::Unchanged;
        }
        // The model's edit is her work product: before ANY rejection
        // path, the edited file is copied aside — the next projection
        // write would otherwise overwrite it, and the error note alone
        // cannot reconstruct what she actually wrote. The copy is named
        // in the note so she can read her own failed edit and fix it.
        let preserve_rejected = |why: &str| -> AdoptOutcome {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let copy = self.path.with_extension(format!("rejected-{stamp}.json"));
            let _ = std::fs::write(&copy, &body);
            AdoptOutcome::Invalid {
                note: format!("[opaline] transcript edit rejected: {why}; the previous transcript is used. Your edited file was preserved at {} — read it to see what the validator saw.", copy.display()),
            }
        };
        let messages: Vec<Message> = match parse(&body) {
            Ok(m) => m,
            Err(e) => return preserve_rejected(&format!("could not be loaded ({e})")),
        };
        // Tail preservation: everything appended since the write —
        // the edit command's own result, meter lines, steering — is
        // re-appended after the edited prefix. Losing it would be the
        // edit silently eating the present.
        let tail: Vec<Message> = current.iter().skip(self.saved_len).cloned().collect();
        let tail_len = tail.len();
        let mut adopted = messages;
        adopted.extend(tail);
        // Validation runs on the MERGED transcript — validating the edit
        // alone was the structural hole: the model can legally delete a
        // call whose result sits in the not-yet-written tail, and a
        // pre-merge check cannot see the breakage. The wire-grammar
        // validator rides second: pairing alone is necessary, not
        // sufficient — ordering, adjacency and duplicates are what the
        // strict providers 400 on.
        if let Err(reason) = validate_structure(&adopted) {
            return preserve_rejected(&reason);
        }
        let violations = opaline_providers::normalize::validate_wire_grammar(&adopted);
        if !violations.is_empty() {
            return preserve_rejected(&format!("wire grammar: {}", violations.join("; ")));
        }
        let kept = if tail_len > 0 { format!(", {tail_len} recent messages kept") } else { String::new() };
        let before = current.len();
        self.saved_len = adopted.len() - tail_len; // the edit becomes the new baseline prefix
        self.len_at_adoption = adopted.len();
        self.edited_pending = true;
        // Re-baseline the hash so the same file isn't re-adopted every
        // iteration — the sha now matches what we just consumed.
        self.sha = sha256(body.as_bytes());
        AdoptOutcome::Adopted {
            note: format!("[opaline] loaded your edited transcript ({} messages → {} items{kept}).", before, adopted.len()),
            messages: adopted,
        }
    }

    /// The API rejected the transcript — revert to the last accepted
    /// state, WITHOUT dropping what physically happened since the edit:
    /// tool results executed after adoption are real-world facts (files
    /// written, commands run) and a revert that erases them teaches the
    /// transcript to lie about reality. They are appended on top of
    /// last_good, exactly as tail preservation appends them on top of an
    /// edit — the same invariant in both directions.
    pub fn revert_to_last_good(&mut self, current: &[Message]) -> Vec<Message> {
        self.edited_pending = false;
        let mut restored = self.last_good.clone();
        if current.len() > self.len_at_adoption {
            restored.extend(current.iter().skip(self.len_at_adoption).cloned());
        }
        restored
    }

    /// The API accepted the provisional edit — promote it to the
    /// revert target. Called after any successful completion.
    pub fn confirm_accepted(&mut self, accepted: &[Message]) {
        if self.edited_pending {
            self.edited_pending = false;
            self.last_good = accepted.to_vec();
        }
    }
}

/// Load a projection file for session resume: parse + validate, return
/// None on any defect — a corrupt file must never replace a good store
/// rebuild, it just means "no edited context to continue".
pub fn load_edited(path: &Path) -> Option<Vec<Message>> {
    load_edited_with_meta(path).map(|(messages, _)| messages)
}

/// The load-plus-watermark variant: restart reconciliation needs to
/// know how much of the append-only store this projection already
/// covers — rows written after the stamp are the crash-window surplus
/// the caller must re-append, or the projection silently eats reality.
pub fn load_edited_with_meta(path: &Path) -> Option<(Vec<Message>, Option<i64>)> {
    let body = std::fs::read_to_string(path).ok()?;
    let watermark = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("_opaline_meta")?.get("store_watermark")?.as_i64());
    let messages = parse(&body).ok()?;
    validate_structure(&messages).ok()?;
    if messages.is_empty() { None } else { Some((messages, watermark)) }
}

fn render(messages: &[Message]) -> String {
    render_with_watermark(messages, None)
}

fn render_with_watermark(messages: &[Message], watermark: Option<i64>) -> String {
    // The watermark is the store's MAX(message id) at projection time —
    // rows beyond it were written to the append-only audit AFTER this
    // projection and must not silently drop out at restart. The file's
    // consumers ignore unknown top-level keys, so the meta rides free.
    let mut root = serde_json::json!({ "messages": messages });
    if let Some(wm) = watermark {
        root["_opaline_meta"] = serde_json::json!({ "store_watermark": wm });
    }
    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{\"messages\":[]}".into())
}

fn parse(body: &str) -> anyhow::Result<Vec<Message>> {
    let v: serde_json::Value = serde_json::from_str(body)?;
    let arr = v
        .get("messages")
        .and_then(|m| m.as_array())
        .ok_or_else(|| anyhow::anyhow!("expected {{\"messages\": [...]}}"))?;
    Ok(serde_json::from_value(serde_json::Value::Array(arr.clone()))?)
}

/// The structural rules a canonical transcript must satisfy or the wire
/// adapters will produce garbage the API 400s on — catching them here
/// is cheaper and clearer than catching them there.
fn validate_structure(messages: &[Message]) -> Result<(), String> {
    if messages.is_empty() {
        return Err("the transcript is empty — a conversation with no messages is not a conversation".into());
    }
    for (i, m) in messages.iter().enumerate() {
        if m.parts.is_empty() {
            return Err(format!("message {i} ({:?}) has no parts", m.role));
        }
    }
    // Tool pairing both ways: every result needs its call, every call
    // needs its result. Unpaired either way is a wire-level 400 on
    // strict providers — and a hallucinated tool on lenient ones.
    let mut calls: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut results: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in messages {
        for part in &m.parts {
            match part {
                Part::ToolCall { id, .. } => {
                    calls.insert(id.clone());
                }
                Part::ToolResult { call_id, .. } => {
                    results.insert(call_id.clone());
                }
                _ => {}
            }
        }
    }
    if let Some(orphan) = results.difference(&calls).next() {
        return Err(format!("tool result '{orphan}' has no matching call — dropping a call without its result breaks the wire contract"));
    }
    if let Some(orphan) = calls.difference(&results).next() {
        return Err(format!("tool call '{orphan}' has no result — dropping a result without its call breaks the wire contract"));
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    // No external crate — the workspace already depends on sha2 via
    // evidence hashing; a tiny inline digest would be worse. Use the
    // crate directly.
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}
