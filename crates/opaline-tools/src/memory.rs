//! Memory tools (§3.5): the agent's deliberate path into the vault.
//! `memory_search/read/write/link/list/recent/supersede` — the full set
//! the doc specifies, each one thin over `opaline-vault` because the
//! vault owns the semantics and the tool owns the shaping.
//!
//! The vault-first rule these tools exist to serve: experience must not
//! die in transcripts. A session that fixed something writes the lesson;
//! a session starting something similar finds it. Knowledge accumulates
//! across providers because the files outlive any model.

use crate::framework::{error_output, RiskClass, Tool, ToolContext, ToolOutput};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use std::sync::Arc;

fn ok(text: String) -> ToolOutput {
    ToolOutput { content: text, evidence: None, is_error: false , images: Vec::new() }
}

/// Shared vault handle every memory tool carries. Arc'd because tools
/// are constructed once per session and cloned into the registry.
pub type SharedVault = Arc<opaline_vault::Vault>;

// ── memory_search ────────────────────────────────────────────────────

pub struct MemorySearch {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemorySearch {
    fn name(&self) -> &str {
        "memory_search"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Search the project knowledge vault: lessons from past fixes, architecture notes, \
                 procedures. Free text plus optional filters type:lesson tag:x path:y. ALWAYS search memory \
                 before starting non-trivial work — someone may have solved this already. \
                 Retrieval facts worth knowing: exact-term matching is AND-ed and cannot see words shorter \
                 than 3 characters (id, fn, rs are invisible to it) — when nothing matches, a fuzzy fallback \
                 (OR-ed terms + substring scan) fires automatically and its hits are marked [fuzzy]. \
                 Notes superseded by newer knowledge are hidden by default; add with:superseded to the \
                 query to see them marked with their successor."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Free text plus optional type:/tag:/path: filters"},
                    "max_results": {"type": "integer", "default": 8}
                },
                "required": ["query"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(query) = args.get("query").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: query"));
        };
        let limit = args.get("max_results").and_then(Value::as_u64).unwrap_or(8) as usize;
        match self.vault.search(query, limit) {
            Ok(hits) if hits.is_empty() => Ok(ok("no memories match — the vault has nothing on this yet".into())),
            Ok(hits) => {
                let mut out = format!("{} memor{}:\n", hits.len(), if hits.len() == 1 { "y" } else { "ies" });
                for hit in hits {
                    let kind = if hit.note_type.is_empty() { "note" } else { hit.note_type.as_str() };
                    let fuzzy = if hit.fuzzy { " [fuzzy]" } else { "" };
                    let chain = if hit.superseded_by.is_empty() {
                        String::new()
                    } else {
                        format!(" [SUPERSEDED → {} — read that one instead]", hit.superseded_by.trim_end_matches(".md"))
                    };
                    out.push_str(&format!("\n[{}{}{}] {} — {}\n  {}\n", kind, fuzzy, chain, hit.path.trim_end_matches(".md"), hit.title, hit.snippet.trim()));
                }
                out.push_str("\nRead the full note with memory_read(path=...).");
                Ok(ok(out))
            }
            Err(e) => Ok(error_output(format!("memory search failed: {e}"))),
        }
    }
}

// ── memory_read ──────────────────────────────────────────────────────

pub struct MemoryRead {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemoryRead {
    fn name(&self) -> &str {
        "memory_read"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Read a knowledge note from the vault by its path (as returned by memory_search or \
                 memory_list, without the .md extension)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Note path, e.g. lessons/default-branch"}
                },
                "required": ["path"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: path"));
        };
        match self.vault.read(path) {
            Ok(note) => {
                let fm = &note.frontmatter;
                let mut header = Vec::new();
                if !fm.note_type.is_empty() {
                    header.push(format!("type: {}", fm.note_type));
                }
                if !fm.confidence.is_empty() {
                    header.push(format!("confidence: {}", fm.confidence));
                }
                if !fm.tags.is_empty() {
                    header.push(format!("tags: {}", fm.tags.join(", ")));
                }
                if !fm.superseded_by.is_empty() {
                    header.push(format!("⚠ SUPERSEDED BY: {} — read that one instead", fm.superseded_by));
                }
                let head = if header.is_empty() { String::new() } else { format!("[{}]\n\n", header.join(" · ")) };
                Ok(ok(format!("{head}{}", note.body)))
            }
            Err(e) => Ok(error_output(format!("cannot read note: {e:#}"))),
        }
    }
}

// ── memory_write ─────────────────────────────────────────────────────

pub struct MemoryWrite {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemoryWrite {
    fn name(&self) -> &str {
        "memory_write"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Write a knowledge note into the project vault. Use after solving something non-obvious: \
                 a lesson generalizes the fix (what future-me must know), an episode records the repair story. \
                 One-off task details do NOT belong here — write what would help a different session, possibly \
                 with a different model, in a different workspace of this project."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Note path like lessons/<slug> or episodes/<slug>"},
                    "type": {"type": "string", "description": "episode | lesson | procedure | project-note | preference"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "confidence": {"type": "string", "description": "low | medium | high — lessons only"},
                    "body": {"type": "string", "description": "Markdown body. Link related notes with [[wiki-links]]."}
                },
                "required": ["path", "body"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Writes land in the vault, never in the workspace — but they ARE
        // persistent mutations of project memory, so the permission engine
        // sees them as writes rather than silent reads.
        RiskClass::Write
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: path"));
        };
        let Some(body) = args.get("body").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: body"));
        };
        // Grounding guard, zero-secrets clause (§3.3): the project vault
        // may be committed to git and shared with the team — a secret that
        // lands here is a secret published. Detection is refusal, not
        // redaction: silently stripping corrupts the note around the hole,
        // while a refusal tells the agent exactly what to rewrite.
        if let Some(hit) = detect_secret(body) {
            return Ok(error_output(format!(
                "refusing to remember: the body contains what looks like a secret ({hit}). \
                 Secrets never enter the vault. Rewrite the note without it — refer to where \
                 the secret lives (env var, keychain) instead of its value."
            )));
        }
        // Merge semantics: rewriting a note overlays the provided fields on
        // what exists — hand edits and other sessions' metadata survive an
        // update they were not part of.
        let mut note = self.vault.read(path).unwrap_or_else(|_| opaline_vault::Note::parse("").unwrap());
        if let Some(t) = args.get("type").and_then(Value::as_str) {
            note.frontmatter.note_type = t.to_string();
        }
        if let Some(tags) = args.get("tags").and_then(Value::as_array) {
            note.frontmatter.tags = tags.iter().filter_map(Value::as_str).map(str::to_string).collect();
        }
        if let Some(conf) = args.get("confidence").and_then(Value::as_str) {
            note.frontmatter.confidence = conf.to_string();
        }
        note.body = body.to_string();
        match self.vault.write(path, &note) {
            Ok(()) => Ok(ok(format!("remembered: {path} — searchable by future sessions now"))),
            Err(e) => Ok(error_output(format!("memory write failed: {e:#}"))),
        }
    }
}

// ── memory_link ──────────────────────────────────────────────────────

pub struct MemoryLink {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemoryLink {
    fn name(&self) -> &str {
        "memory_link"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Link two vault notes: appends a wiki-link line to the source note's body. Backlinks \
                 and the graph update automatically — this is how knowledge connects instead of fragmenting."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "Path of the note that gains the link"},
                    "target": {"type": "string", "description": "Wiki-link target, e.g. episodes/vi-hang"}
                },
                "required": ["source", "target"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let (Some(source), Some(target)) = (
            args.get("source").and_then(Value::as_str),
            args.get("target").and_then(Value::as_str),
        ) else {
            return Ok(error_output("missing required arguments: source, target"));
        };
        match self.vault.read(source) {
            Ok(mut note) => {
                if note.links.iter().any(|l| l == target) {
                    return Ok(ok(format!("already linked: {source} → {target}")));
                }
                if !note.body.ends_with('\n') {
                    note.body.push('\n');
                }
                note.body.push_str(&format!("\nSee also [[{target}]].\n"));
                match self.vault.write(source, &note) {
                    Ok(()) => Ok(ok(format!("linked: {source} → {target}"))),
                    Err(e) => Ok(error_output(format!("link failed: {e:#}"))),
                }
            }
            Err(e) => Ok(error_output(format!("cannot read source note: {e:#}"))),
        }
    }
}

// ── memory_list / memory_recent ──────────────────────────────────────

pub struct MemoryList {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemoryList {
    fn name(&self) -> &str {
        "memory_list"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "List vault notes, freshest first — optionally narrowed to one type \
                 (lesson, episode, procedure…)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "type": {"type": "string", "description": "optional type filter"},
                    "max_results": {"type": "integer", "default": 20}
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let limit = args.get("max_results").and_then(Value::as_u64).unwrap_or(20) as usize;
        let type_filter = args.get("type").and_then(Value::as_str).unwrap_or("");
        // Management surfaces SEE the chain (O7-02): retrieval hides
        // superseded notes so agents stop applying stale lessons, but a
        // listing that hides them too would make the chain invisible to
        // the human auditing memory. Opt in, mark clearly.
        let query = if type_filter.is_empty() { "with:superseded".to_string() } else { format!("type:{type_filter} with:superseded") };
        match self.vault.search(&query, limit) {
            Ok(hits) if hits.is_empty() => Ok(ok("the vault is empty — nothing remembered yet".into())),
            Ok(hits) => {
                let mut out = String::new();
                for hit in hits {
                    let kind = if hit.note_type.is_empty() { "note" } else { hit.note_type.as_str() };
                    let chain = if hit.superseded_by.is_empty() {
                        String::new()
                    } else {
                        format!(" [superseded → {}]", hit.superseded_by.trim_end_matches(".md"))
                    };
                    out.push_str(&format!("[{}] {}{}\n", kind, hit.path.trim_end_matches(".md"), chain));
                }
                Ok(ok(out))
            }
            Err(e) => Ok(error_output(format!("memory list failed: {e}"))),
        }
    }
}

pub struct MemoryRecent {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemoryRecent {
    fn name(&self) -> &str {
        "memory_recent"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "The freshest notes in the vault — what the project learned most recently.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "max_results": {"type": "integer", "default": 10}
                }
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        // Recent IS list without a filter — one code path, two honest names
        // because the doc names them separately and agents pattern-match on
        // the name they mean.
        MemoryList { vault: self.vault.clone() }.execute(args, ctx).await
    }
}

// ── memory_supersede ─────────────────────────────────────────────────

pub struct MemorySupersede {
    pub vault: SharedVault,
}

#[async_trait::async_trait]
impl Tool for MemorySupersede {
    fn name(&self) -> &str {
        "memory_supersede"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Mark an old note as superseded by a newer one. Knowledge is arguable — when a lesson \
                 turns out wrong or incomplete, write the correction and supersede; readers of the old note get \
                 pointed at the new one automatically."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "old": {"type": "string", "description": "path of the outdated note"},
                    "new": {"type": "string", "description": "path of the correction"}
                },
                "required": ["old", "new"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let (Some(old), Some(new)) = (
            args.get("old").and_then(Value::as_str),
            args.get("new").and_then(Value::as_str),
        ) else {
            return Ok(error_output("missing required arguments: old, new"));
        };
        match self.vault.supersede(old, new) {
            Ok(()) => Ok(ok(format!("superseded: {old} → readers now see the chain to {new}"))),
            Err(e) => Ok(error_output(format!("supersede failed: {e:#}"))),
        }
    }
}


/// Zero-secrets detection (§3.3 grounding guard). Hand-rolled rather than
/// regex: the patterns are prefix-plus-length facts, and one less
/// dependency in the pattern-matching path is one less place to be wrong.
/// Returns a human-readable naming of what matched, never the secret itself.
fn detect_secret(body: &str) -> Option<&'static str> {
    // (prefix, minimum trailing alphanumerics, public name)
    const PATTERNS: &[(&str, usize, &str)] = &[
        ("sk-ant-", 20, "an Anthropic API key"),
        ("sk-", 20, "an OpenAI-style API key"),
        ("ghp_", 20, "a GitHub personal access token"),
        ("gho_", 20, "a GitHub OAuth token"),
        ("ghs_", 20, "a GitHub server-to-server token"),
        ("ghr_", 20, "a GitHub refresh token"),
        ("xoxb-", 10, "a Slack bot token"),
        ("xoxp-", 10, "a Slack user token"),
        ("AKIA", 16, "an AWS access key id"),
    ];
    for (prefix, tail, name) in PATTERNS {
        let mut start = 0;
        while let Some(pos) = body[start..].find(prefix) {
            let abs = start + pos;
            let after = &body[abs + prefix.len()..];
            let run = after.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').count();
            if run >= *tail {
                return Some(name);
            }
            start = abs + prefix.len();
        }
    }
    if body.contains("-----BEGIN") && body.contains("PRIVATE KEY-----") {
        return Some("a PEM private key");
    }
    None
}

// ── Session wiring ───────────────────────────────────────────────────

/// Resolve the vault a session in this workspace belongs to (§3.5): the
/// project vault lives at the REPO root — every worktree of the project
/// shares it, which is the entire point of fleet-level memory. Sessions
/// outside the fleet fall back to their own workspace as the project.
///
/// Failure is None, never an error: memory is an enhancement, and a
/// corrupt vault directory must not block anyone's session.
pub fn vault_for_workspace(workspace_path: &std::path::Path, repo_path: Option<&std::path::Path>) -> Option<SharedVault> {
    let base = repo_path.unwrap_or(workspace_path);
    let dir = base.join(".opaline").join("vault");
    match opaline_vault::Vault::open(&dir) {
        Ok(v) => {
            let shared = Arc::new(v);
            // Semantic warmup in the background: the embedding model's
            // first-ever load downloads ~120MB, and no user-facing action
            // may pay that — so the search contract is "embed only when
            // warm" and this thread is the only warmer. It loads the
            // model, then catches up note vectors until the index is
            // semantically current. Failure is silent degradation to
            // FTS-only, by design.
            // O7-02: the warmer must not DIE when the startup catch-up
            // turns clean — notes written through memory_write mid-session
            // used to stay invisible to semantic search until the next
            // vault open. The tick is cheap (a hash compare over indexed
            // rows), dedup is inherent in the content-hash check, and the
            // pending query already orders freshest-first. The Weak is
            // the lifetime discipline: when the session's vault drops,
            // the thread exits instead of pinning the database open for
            // the rest of the process.
            let weak = Arc::downgrade(&shared);
            std::thread::Builder::new()
                .name("vault-embed-warmup".into())
                .spawn(move || {
                    opaline_vault::embeddings::warm();
                    loop {
                        let Some(warmer) = weak.upgrade() else { break };
                        match warmer.embed_pending(32) {
                            Ok(0) => {
                                // Clean — sleep the tick and re-check:
                                // freshness is a standing duty, not a
                                // startup phase.
                                drop(warmer);
                                std::thread::sleep(std::time::Duration::from_secs(5));
                            }
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                })
                .ok();
            Some(shared)
        }
        Err(e) => {
            eprintln!("[memory] vault at {} unavailable: {e:#}", dir.display());
            None
        }
    }
}

/// The vault-first prompt section (§3.5): the standing rule plus the
/// freshest lessons inside a hard byte budget. What gets injected shapes
/// behavior more than what merely exists — freshness ordering is the
/// honest first answer, because recency correlates with relevance before
/// any semantic machinery exists, and because it never injects nothing
/// into a nonempty vault.
pub fn vault_prompt_section(vault: &opaline_vault::Vault, byte_budget: usize) -> String {
    let mut section = String::from(
        "

Project memory (vault): this project accumulates knowledge across sessions and models.          BEFORE non-trivial work, check memory_search for relevant lessons — someone may have hit this wall before.          AFTER solving something non-obvious, write the lesson with memory_write — future sessions depend on it.          Knowledge is arguable: correct wrong memories by writing the correction and memory_supersede.",
    );
    let lessons = vault
        .search("type:lesson", 6)
        .unwrap_or_default();
    if lessons.is_empty() {
        return section;
    }
    section.push_str("

Freshest lessons already in the vault:");
    for hit in lessons {
        if section.len() > byte_budget {
            section.push_str("
… (further lessons truncated — memory_list/memory_search for more)");
            break;
        }
        if let Ok(note) = vault.read(hit.path.trim_end_matches(".md")) {
            // Rendered notes open with a blank line after the frontmatter fence —
            // the first NON-empty line is the lesson's headline, not literally the first.
            let one_liner: String = note
                .body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("")
                .chars()
                .take(220)
                .collect();
            if !one_liner.trim().is_empty() {
                section.push_str(&format!("
- [{}] {}", hit.path.trim_end_matches(".md"), one_liner.trim()));
            }
        }
    }
    section
}

/// The full memory toolset for one session's registry.
pub fn memory_tools(vault: SharedVault) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(MemorySearch { vault: vault.clone() }),
        Arc::new(MemoryRead { vault: vault.clone() }),
        Arc::new(MemoryWrite { vault: vault.clone() }),
        Arc::new(MemoryLink { vault: vault.clone() }),
        Arc::new(MemoryList { vault: vault.clone() }),
        Arc::new(MemoryRecent { vault: vault.clone() }),
        Arc::new(MemorySupersede { vault }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (tempfile::TempDir, SharedVault) {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Arc::new(opaline_vault::Vault::open(tmp.path()).unwrap());
        (tmp, vault)
    }

    fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
        ToolContext {
            cwd: tmp.path().to_path_buf(),
            session_id: "s".into(),
            turn_seq: 1,
            evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        }
    }

    #[tokio::test]
    async fn write_then_search_then_read_the_full_loop() {
        let (tmp, vault) = fixture();
        let mut ctx = ctx(&tmp);
        let write = MemoryWrite { vault: vault.clone() };
        let out = write
            .execute(
                json!({
                    "path": "lessons/tree-kill",
                    "type": "lesson",
                    "tags": ["windows", "processes"],
                    "confidence": "high",
                    "body": "Kill the whole process tree — grandchildren orphan otherwise."
                }),
                &mut ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "write succeeds: {}", out.content);

        // The file exists on disk — the durable truth, not a cache ghost.
        assert!(tmp.path().join("lessons/tree-kill.md").exists());

        let search = MemorySearch { vault: vault.clone() };
        let out = search.execute(json!({"query": "grandchildren"}), &mut ctx).await.unwrap();
        assert!(out.content.contains("lessons/tree-kill"), "search finds it: {}", out.content);

        let read = MemoryRead { vault: vault.clone() };
        let out = read.execute(json!({"path": "lessons/tree-kill"}), &mut ctx).await.unwrap();
        assert!(out.content.contains("confidence: high"));
        assert!(out.content.contains("Kill the whole process tree"));
    }

    #[tokio::test]
    async fn write_is_classified_write_not_read() {
        let (_tmp, vault) = fixture();
        let write = MemoryWrite { vault };
        assert_eq!(write.risk(&json!({})), RiskClass::Write);
    }

    #[tokio::test]
    async fn merge_semantics_preserve_untouched_fields() {
        let (tmp, vault) = fixture();
        let mut ctx = ctx(&tmp);
        let write = MemoryWrite { vault: vault.clone() };
        write
            .execute(json!({"path": "lessons/x", "type": "lesson", "confidence": "high", "body": "v1"}), &mut ctx)
            .await
            .unwrap();
        // Second write omits confidence — it must survive, not reset.
        write
            .execute(json!({"path": "lessons/x", "body": "v2 revised"}), &mut ctx)
            .await
            .unwrap();
        let read = MemoryRead { vault: vault.clone() };
        let out = read.execute(json!({"path": "lessons/x"}), &mut ctx).await.unwrap();
        assert!(out.content.contains("confidence: high"), "merge preserved it: {}", out.content);
        assert!(out.content.contains("v2 revised"));
    }

    #[tokio::test]
    async fn supersede_flow_warns_readers_of_the_old_note() {
        let (tmp, vault) = fixture();
        let mut ctx = ctx(&tmp);
        let write = MemoryWrite { vault: vault.clone() };
        write.execute(json!({"path": "lessons/old", "body": "wrong understanding"}), &mut ctx).await.unwrap();
        write.execute(json!({"path": "lessons/new", "body": "corrected understanding"}), &mut ctx).await.unwrap();
        let sup = MemorySupersede { vault: vault.clone() };
        let out = sup.execute(json!({"old": "lessons/old", "new": "lessons/new"}), &mut ctx).await.unwrap();
        assert!(!out.is_error);
        let read = MemoryRead { vault: vault.clone() };
        let out = read.execute(json!({"path": "lessons/old"}), &mut ctx).await.unwrap();
        assert!(out.content.contains("SUPERSEDED BY: lessons/new"), "chain visible: {}", out.content);
    }

    #[tokio::test]
    async fn link_appends_and_backlinks_follow() {
        let (tmp, vault) = fixture();
        let mut ctx = ctx(&tmp);
        let write = MemoryWrite { vault: vault.clone() };
        write.execute(json!({"path": "lessons/a", "body": "lesson a"}), &mut ctx).await.unwrap();
        write.execute(json!({"path": "episodes/b", "body": "episode b"}), &mut ctx).await.unwrap();
        let link = MemoryLink { vault: vault.clone() };
        link.execute(json!({"source": "lessons/a", "target": "episodes/b"}), &mut ctx).await.unwrap();
        // Idempotent: second link is a no-op, not a duplicate line.
        let out = link.execute(json!({"source": "lessons/a", "target": "episodes/b"}), &mut ctx).await.unwrap();
        assert!(out.content.contains("already linked"));
        let backlinks = vault.backlinks("episodes/b").unwrap();
        assert_eq!(backlinks, vec!["lessons/a.md"]);
    }

    #[tokio::test]
    async fn empty_vault_speaks_honestly() {
        let (tmp, vault) = fixture();
        let mut ctx = ctx(&tmp);
        let search = MemorySearch { vault: vault.clone() };
        let out = search.execute(json!({"query": "anything"}), &mut ctx).await.unwrap();
        assert!(out.content.contains("no memories match"), "honest emptiness: {}", out.content);
        let list = MemoryList { vault: vault.clone() };
        let out = list.execute(json!({}), &mut ctx).await.unwrap();
        assert!(out.content.contains("empty"));
    }
}

#[cfg(test)]
#[cfg(test)]
mod secret_guard_tests {
    use super::*;

    #[test]
    fn api_keys_are_detected_but_normal_prose_is_not() {
        assert!(detect_secret("use sk-abcdefghijklmnopqrstuvwxyz1234567890 here").is_some());
        assert!(detect_secret("token ghp_abcdefghijklmnopqrstuvwxyz123456").is_some());
        assert!(detect_secret("-----BEGIN RSA PRIVATE KEY-----
stuff").is_some());
        assert!(detect_secret("the fix was floor division for negative numbers").is_none());
        assert!(detect_secret("sk-short").is_none(), "short fragments are not keys");
        assert!(detect_secret("we use sk- in the docs as a placeholder").is_none());
    }

    #[tokio::test]
    async fn write_with_secret_is_refused_and_nothing_lands() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = std::sync::Arc::new(opaline_vault::Vault::open(tmp.path()).unwrap());
        let tool = MemoryWrite { vault: vault.clone() };
        let mut ctx = ToolContext {
            cwd: tmp.path().to_path_buf(),
            session_id: "s".into(),
            turn_seq: 1,
            evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        };
        let out = tool
            .execute(
                serde_json::json!({
                    "path": "lessons/deploy",
                    "type": "lesson",
                    "body": "the deploy key is sk-abcdefghijklmnopqrstuvwxyz1234567890 — rotate it"
                }),
                &mut ctx,
            )
            .await
            .unwrap();
        assert!(out.is_error, "secret-bearing writes refuse");
        assert!(out.content.contains("without it"), "the refusal is instructive: {}", out.content);
        assert!(!vault.exists("lessons/deploy"), "nothing lands in the vault");
    }
}

#[cfg(test)]
mod injection_tests {
    use super::*;

    #[test]
    fn prompt_section_injects_fresh_lessons_within_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = opaline_vault::Vault::open(tmp.path()).unwrap();
        let mut note = opaline_vault::Note::parse("Never trust the checked-out HEAD for the default branch.").unwrap();
        note.frontmatter.note_type = "lesson".into();
        vault.write("lessons/head-trust", &note).unwrap();

        let section = vault_prompt_section(&vault, 2500);
        assert!(section.contains("memory_search"), "the vault-first rule rides along");
        assert!(section.contains("Never trust the checked-out HEAD"), "the freshest lesson injects");
        assert!(section.len() < 3000, "budget roughly respected: {}", section.len());
    }

    #[test]
    fn empty_vault_injects_only_the_rule() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = opaline_vault::Vault::open(tmp.path()).unwrap();
        let section = vault_prompt_section(&vault, 2500);
        assert!(section.contains("memory_search"));
        assert!(!section.contains("Freshest lessons"), "no lessons section in an empty vault");
    }

    #[test]
    fn vault_resolution_prefers_repo_over_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let vault = vault_for_workspace(&ws, Some(&repo)).unwrap();
        assert_eq!(vault.root(), repo.join(".opaline").join("vault").as_path());
        // Without a repo the workspace itself is the project.
        let vault = vault_for_workspace(&ws, None).unwrap();
        assert_eq!(vault.root(), ws.join(".opaline").join("vault").as_path());
    }
}
