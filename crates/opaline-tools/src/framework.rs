//! The tool framework: one trait every capability implements, plus the
//! output-cap machinery that keeps context lean.
//!
//! Design contract (from the context discipline in docs/AGENTIC-APP.md §6):
//! no tool result may unboundedly grow the context. Oversized output is
//! spilled into the evidence index; the model receives a capped excerpt plus
//! a pointer it can follow deliberately with `evidence_fetch`/`evidence_search`.

use opaline_storage::EvidenceStore;
use serde_json::Value;
use std::path::PathBuf;

/// Output caps in bytes, calibrated from context-mode's measurements.
pub const READ_CAP: usize = 16 * 1024;
pub const SEARCH_CAP: usize = 8 * 1024;
pub const SHELL_CAP: usize = 8 * 1024;
pub const EVIDENCE_NOTE_CAP: usize = 800;

/// How dangerous a call is, decided before execution. The permission engine
/// in opaline-core maps classes onto the active permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskClass {
    /// Pure read: cannot mutate anything.
    Read,
    /// Mutates the workspace but is reversible via the edit journal.
    Write,
    /// Irreversible or wide-reaching: needs explicit approval in most modes.
    Destructive,
}

#[derive(Debug)]
pub struct ToolOutput {
    /// The capped text the model actually sees.
    pub content: String,
    /// Present when the full output exceeded the cap and was spilled.
    pub evidence: Option<EvidenceRefMeta>,
    pub is_error: bool,
    /// Image payloads (mime, base64) the tool produced for the model to
    /// SEE — screenshots first among them. The runtime injects these as a
    /// synthetic user message after the tool result, because the wire
    /// shape that every provider honors is images in user-role messages.
    /// Empty in the overwhelmingly common case: images are expensive
    /// context and a tool must opt in deliberately.
    pub images: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct EvidenceRefMeta {
    pub id: i64,
    pub byte_len: usize,
    pub hash: String,
}

/// Everything a tool needs beyond its arguments. Owned handles so futures
/// stay `Send` across `.await` points.
pub struct ToolContext {
    pub cwd: PathBuf,
    pub session_id: String,
    pub turn_seq: i64,
    pub evidence: EvidenceStore,
}

impl ToolContext {
    /// Resolve a possibly-relative path against the workspace root.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = PathBuf::from(path);
        if p.is_absolute() {
            p
        } else {
            self.cwd.join(p)
        }
    }

    /// The workspace-write half of the restraint triangle: mutations stay
    /// inside the workspace. `..` traversal and absolute paths pointing
    /// elsewhere both count as escapes. Reads are unrestricted — the agent
    /// legitimately reads registries and system files; writes are not,
    /// because the workspace is the unit of isolation and rollback.
    pub fn escapes_workspace(&self, path: &str) -> bool {
        let resolved = self.resolve(path);
        // Lexical normalization: both paths are made absolute-ish here; the
        // workspace root itself is canonicalized by the runtime at open.
        let normalize = |p: &std::path::Path| {
            let mut out = std::path::PathBuf::new();
            for comp in p.components() {
                match comp {
                    std::path::Component::ParentDir => {
                        out.pop();
                    }
                    other => out.push(other.as_os_str()),
                }
            }
            out
        };
        let target = normalize(&resolved);
        let root = normalize(&self.cwd);
        !target.starts_with(&root)
    }
}

#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn spec(&self) -> opaline_providers::ToolSpec;
    /// Classify a concrete call before it runs. Default: read-only.
    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }
    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput>;
}

/// Strip the `\\?\` verbatim prefix Rust's canonicalize produces on
/// Windows. External tools — docker, kern, anything parsing `host:guest`
/// mount specs — do not understand verbatim paths, and the drive colon
/// inside them corrupts spec parsing downstream. Paths without the
/// prefix pass through unchanged.
pub fn strip_verbatim(p: &std::path::Path) -> std::path::PathBuf {
    let s = p.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(stripped)
    } else {
        p.to_path_buf()
    }
}

/// Apply the spillover discipline: small outputs pass through; oversized ones
/// land in the evidence index and the model gets the head plus a pointer.
pub fn cap_output(
    text: String,
    cap: usize,
    source: &str,
    ctx: &mut ToolContext,
    is_error: bool,
) -> ToolOutput {
    if text.len() <= cap {
        return ToolOutput { content: text, evidence: None, is_error, images: Vec::new() };
    }
    let evidence = ctx
        .evidence
        .insert(&ctx.session_id, ctx.turn_seq, source, &text)
        .ok()
        .map(|r| EvidenceRefMeta { id: r.id, byte_len: r.byte_len, hash: r.hash });

    // Middle truncation — the Freehand refinement: beginnings carry
    // structure (command echoes, headers, first errors), endings carry
    // conclusions (test summaries, final error lines), and the middle
    // is where bulk repetition lives. Head-only display used to throw
    // the conclusion away precisely when output was large enough to
    // matter. 60/40 split, both cuts on char boundaries.
    let head_cap = cap * 3 / 5;
    let tail_cap = cap - head_cap;
    let mut head_end = head_cap.min(text.len());
    while !text.is_char_boundary(head_end) && head_end > 0 {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(tail_cap);
    while !text.is_char_boundary(tail_start) && tail_start < text.len() {
        tail_start += 1;
    }
    let head = &text[..head_end];
    let tail = if tail_start > head_end { &text[tail_start..] } else { "" };
    let omitted = text.len().saturating_sub(head_end + (text.len() - tail_start));
    let note = match &evidence {
        Some(meta) => format!(
            "\n\n[…{omitted} bytes omitted here of {total} total. Full output is evidence #{id}. \
             Offsets are BYTES, not lines. To read what was omitted: evidence_fetch(id={id}, offset={mid_offset}). \
             To find specific content: evidence_search(query=\"...\")]\n\n",
            omitted = omitted,
            total = text.len(),
            id = meta.id,
            mid_offset = head_end,
        ),
        None => format!(
            "\n\n[…{omitted} bytes omitted of {total} total; evidence store unavailable]\n\n",
            omitted = omitted,
            total = text.len(),
        ),
    };
    ToolOutput { content: format!("{head}{note}{tail}"), evidence, is_error, images: Vec::new() }
}

pub fn error_output(message: impl Into<String>) -> ToolOutput {
    ToolOutput { content: message.into(), evidence: None, is_error: true , images: Vec::new() }
}

/// Serialize a `ToolOutput` into the single string a tool-result message
/// carries on the wire.
pub fn render(out: &ToolOutput) -> String {
    out.content.clone()
}
