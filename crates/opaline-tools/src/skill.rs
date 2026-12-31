//! The skill_use tool: point activation of crystallized procedures.
//!
//! The catalog in the system prompt tells the agent WHAT exists; this
//! tool is how a skill's body enters context — exactly once, exactly when
//! the task matches, never as passive weight in every session. That is
//! the §7.7 context-economy lesson made mechanical.

use crate::framework::{error_output, RiskClass, Tool, ToolContext, ToolOutput};
use opaline_providers::ToolSpec;

fn ok(text: String) -> ToolOutput {
    ToolOutput { content: text, evidence: None, is_error: false , images: Vec::new() }
}
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Resolve the skills directory a session belongs to — the same
/// repo-binding as the vault: every worktree of the project shares the
/// procedures the project crystallized. Sessions outside the fleet fall
/// back to their own workspace as the project.
pub fn skills_dir_for_workspace(workspace_path: &Path, repo_path: Option<&Path>) -> PathBuf {
    let base = repo_path.unwrap_or(workspace_path);
    base.join(".opaline").join("skills")
}

pub struct SkillUse {
    pub dir: Arc<PathBuf>,
}

#[async_trait::async_trait]
impl Tool for SkillUse {
    fn name(&self) -> &str {
        "skill_use"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Activate a project skill by its slug (shown in the skills catalog): the full procedure \
                 enters this conversation and you MUST follow it. Use when the task matches a skill's description — \
                 crystallized procedures beat improvising because they encode what went wrong before."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "The skill slug from the catalog"},
                    "allow_draft": {"type": "boolean", "default": false,
                        "description": "Permit activating a draft-state skill — drafts are excluded from the catalog \
                        precisely because they are not ready; activating one is a deliberate development act, never an accident"}
                },
                "required": ["name"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        // record_activation rewrites .opaline/active-skills.json — shared
        // mutable bookkeeping state. Two concurrent activations racing on
        // that file can interleave a read-modify-write into a lost update,
        // so the skill contract record itself would lie about what fired.
        false
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(name) = args.get("name").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: name"));
        };
        // Scanned fresh at every activation: a skill promoted mid-session —
        // possibly by another workspace of this same project — must be
        // visible immediately. The scan is a directory walk of a handful
        // of small files; freshness beats caching here. A scan failure is
        // an honest error result, never a panic — a malformed SKILL.md in
        // the project must not kill the agent's turn.
        let skills = match opaline_skills::scan(self.dir.as_path()) {
            Ok(s) => s,
            Err(e) => return Ok(error_output(format!("skill scan failed: {e:#}"))),
        };
        let Some(skill) = skills.iter().find(|s| s.slug == name) else {
            let available: Vec<&str> = skills.iter().map(|s| s.slug.as_str()).collect();
            return Ok(error_output(format!(
                "no skill named '{name}'. Available: {}",
                if available.is_empty() { "(none)".into() } else { available.join(", ") }
            )));
        };
        // State gates (O7-05): the catalog hides drafts, but skill_use
        // scanned the directory fresh — a guessed slug used to activate
        // a draft anyway, the filter betrayed by the back door. Drafts
        // need the explicit allow_draft; deprecated skills activate with
        // their replacement named because blocking them outright would
        // strand sessions mid-migration.
        let allow_draft = args.get("allow_draft").and_then(Value::as_bool).unwrap_or(false);
        if skill.is_draft() && !allow_draft {
            return Ok(error_output(format!(
                "'{name}' is a draft — deliberately excluded from the catalog as not-ready. \
                 If you are developing it, activate with allow_draft: true; otherwise pick a published skill."
            )));
        }
        let deprecated_warning = if skill.is_deprecated() {
            format!(
                "\n\nWARNING: this skill is DEPRECATED — it fires because removal would strand sessions, \
                 but prefer its replacement if the catalog offers one and do not crystallize new work on it."
            )
        } else {
            String::new()
        };
        // Activation is a fact the machine keeps: the contract check at
        // turn end reads this record. Without it, enforcement would have
        // to guess which skills fired from the transcript — the record
        // is what makes the contract machine-checkable instead of
        // prompt-impressionistic.
        opaline_skills::record_activation(&_ctx.cwd, &skill.slug);
        let contract_note = if skill.requires.is_empty() {
            String::new()
        } else {
            format!(
                "\n\nCONTRACT — machine-enforced: when this turn ends, these outputs MUST exist in the workspace: {}. \
                 The machine checks, not your conscience — produce them or the turn does not pass.",
                skill.requires.join(", ")
            )
        };
        Ok(ok(format!(
            "# Skill: {}\n\n{}\n\n---\nThis procedure is now active — follow it for the task at hand, \
             and say where you deviate and why if you do.{contract_note}{deprecated_warning}",
            skill.name, skill.body
        )))
    }
}

/// The wiring helper every session-construction site shares: skills dir
/// resolved by the repo-binding rule, activation tool plus catalog text.
/// The catalog is rendered even when empty (then it's an empty string) so
/// the caller appends unconditionally.
pub fn skill_wiring(workspace_path: &Path, repo_path: Option<&Path>) -> (Vec<std::sync::Arc<dyn Tool>>, String) {
    let dir = skills_dir_for_workspace(workspace_path, repo_path);
    // Wiring degrades, never dies: a scan failure here (malformed SKILL.md
    // in the project) must not take session construction down with it —
    // the session simply starts skill-less, and the first activation
    // attempt reports the scan error honestly.
    let skills = opaline_skills::scan(&dir).unwrap_or_default();
    // Bytes, not skills (O7-04): ~4000 tokens at the crude chars/4 rate —
    // enough for dozens of one-line entries, never the whole window.
    let catalog = opaline_skills::catalog(&skills, 16_000);
    (
        vec![std::sync::Arc::new(SkillUse { dir: Arc::new(dir) }) as std::sync::Arc<dyn Tool>],
        catalog,
    )
}


// O7-05 pins: the draft back door is shut, deprecation warns, and the
// activation record writes atomically.
#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx(root: &std::path::Path) -> ToolContext {
        let store = opaline_storage::Store::open_memory().expect("memory store");
        ToolContext {
            cwd: root.to_path_buf(),
            session_id: "test".into(),
            turn_seq: 0,
            evidence: opaline_storage::EvidenceStore::new(store),
        }
    }

    fn write_skill(dir: &std::path::Path, slug: &str, state: &str) {
        let d = dir.join(slug);
        std::fs::create_dir_all(&d).unwrap();
        let fm = format!(
            "---
name: {slug}
description: test skill {slug}
state: {state}
---

Body of {slug}.
"
        );
        std::fs::write(d.join("SKILL.md"), fm).unwrap();
    }

    fn make_tool(dir: &std::path::Path) -> SkillUse {
        SkillUse { dir: std::sync::Arc::new(dir.to_path_buf()) }
    }

    #[tokio::test]
    async fn draft_skill_refused_without_explicit_permission() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "half-baked", "draft");
        let tool = make_tool(tmp.path());
        let mut ctx = test_ctx(ws.path());

        let out = tool.execute(serde_json::json!({"name": "half-baked"}), &mut ctx).await.unwrap();
        assert!(out.is_error, "a draft must NOT activate on a bare call: {:?}", out.content);
        assert!(out.content.contains("draft"), "the refusal names why: {}", out.content);

        // the back door exists but is explicit and honest
        let out = tool.execute(
            serde_json::json!({"name": "half-baked", "allow_draft": true}), &mut ctx,
        ).await.unwrap();
        assert!(!out.is_error, "allow_draft: true is the deliberate development act: {}", out.content);
        assert!(out.content.contains("Body of half-baked"));
    }

    #[tokio::test]
    async fn deprecated_skill_activates_with_a_visible_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "old-way", "deprecated");
        let tool = make_tool(tmp.path());
        let mut ctx = test_ctx(ws.path());
        let out = tool.execute(serde_json::json!({"name": "old-way"}), &mut ctx).await.unwrap();
        assert!(!out.is_error, "deprecated fires — blocking would strand mid-migration sessions");
        assert!(out.content.contains("DEPRECATED"), "the warning rides the activation: {}", out.content);
    }

    #[tokio::test]
    async fn approved_skill_activation_writes_no_tmp_residue() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        write_skill(tmp.path(), "solid", "approved");
        let tool = make_tool(tmp.path());
        let mut ctx = test_ctx(ws.path());
        let out = tool.execute(serde_json::json!({"name": "solid"}), &mut ctx).await.unwrap();
        assert!(!out.is_error);
        // atomic write: the tmp file never survives, the record is whole
        let opaline_dir = ws.path().join(".opaline");
        let entries: Vec<String> = std::fs::read_dir(&opaline_dir).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        assert!(!entries.iter().any(|e| e.ends_with(".tmp")),
            "no torn-write residue: {entries:?}");
        let slugs = opaline_skills::activated_slugs(ws.path());
        assert_eq!(slugs, vec!["solid"]);
    }
}
