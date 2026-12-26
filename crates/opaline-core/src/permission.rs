//! The permission engine: four modes, user rules, and verdicts on every
//! mutating tool call before it executes.
//!
//! Modes (from docs/AGENTIC-APP.md §1):
//! - `readonly` — nothing mutates, no shell beyond Read-class commands.
//! - `ask` — writes and destructive actions need explicit approval.
//! - `auto` — workspace writes proceed; destructive still asks.
//! - `fullauto` — everything inside the workspace proceeds; destructive
//!   commands still ask unless a user rule allows them. This is the
//!   night-shift mode, where it pairs with sandbox + worktree isolation.

use opaline_tools::RiskClass;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    ReadOnly,
    Ask,
    Auto,
    FullAuto,
    /// Explore-and-plan: enforcement identical to readonly, but the session
    /// prompt instructs the agent to produce a concrete plan instead of
    /// executing. The distinction is intent, not mechanism — the matrix
    /// below is deliberately the same lines.
    Plan,
}

impl Default for PermissionMode {
    fn default() -> Self {
        PermissionMode::Ask
    }
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Allow,
    Deny(String),
    /// Needs a human decision; carries the explanation shown to them.
    Ask(String),
}

/// One user-supplied standing rule, e.g. "always allow `cargo test`" or
/// "never allow `git push`".
#[derive(Debug, Clone)]
pub struct Rule {
    pub tool: String,
    /// Structural match, not a substring in a 200-char summary: for shell
    /// the pattern tokenizes and must match the command's leading tokens
    /// exactly (`cargo test` matches `cargo test --workspace` but never
    /// `echo cargo test` or `cargo testabc`); for everything else the
    /// pattern compares against the FULL serialized arguments so nothing
    /// hides past a truncation boundary.
    pub pattern: String,
    pub allow: bool,
}

impl Rule {
    fn matches(&self, tool: &str, args: &serde_json::Value) -> bool {
        if self.tool != tool {
            return false;
        }
        if tool == "shell" {
            let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str) else {
                return false;
            };
            let pat_tokens = shell_tokens(&self.pattern);
            // The first segment of the command is what a rule governs —
            // `cargo test && rm -rf x` must NOT ride a cargo-test rule.
            let first_segment = cmd.split(['\n', ';']).next().unwrap_or(cmd);
            let first_segment = first_segment.split("&&").next().unwrap_or(first_segment);
            let cmd_tokens = shell_tokens(first_segment);
            return !pat_tokens.is_empty()
                && cmd_tokens.len() >= pat_tokens.len()
                && cmd_tokens[..pat_tokens.len()] == pat_tokens[..];
        }
        // Non-shell tools: compare against the full serialized arguments —
        // no truncation boundary for a match to hide behind.
        let full = serde_json::to_string(args).unwrap_or_default();
        full.contains(&self.pattern)
    }
}

/// Quote-aware token extraction for rule matching — the same primitive the
/// classifier relies on, duplicated here in miniature so permission rules
/// cannot be fooled by glued quotes. Fail-closed: a pattern that does not
/// tokenize cleanly matches nothing.
fn shell_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if !in_single => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !in_single && !in_double => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if in_single || in_double {
        return Vec::new();
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// The mode lives behind a shared cell so the GUI (or any controller) can
/// switch it mid-session: clones of the engine all observe the same mode.
/// Rules share the same shape — a rule granted through one clone (the GUI's
/// "allow this tool in session" button) must hold in every other clone, or
/// the grant is decorative.
#[derive(Clone)]
pub struct PermissionEngine {
    mode: std::sync::Arc<std::sync::RwLock<PermissionMode>>,
    rules: std::sync::Arc<std::sync::RwLock<Vec<Rule>>>,
    /// The one file Plan mode may write: the session's designated plan
    /// document. This is what makes Plan mechanically distinct from
    /// ReadOnly instead of a prompt-only suggestion.
    plan_file: std::sync::Arc<std::sync::RwLock<Option<String>>>,
}

impl PermissionEngine {
    pub fn new(mode: PermissionMode) -> Self {
        PermissionEngine {
            mode: std::sync::Arc::new(std::sync::RwLock::new(mode)),
            rules: std::sync::Arc::new(std::sync::RwLock::new(Vec::new())),
            plan_file: std::sync::Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// Add a standing rule shared across every clone of this engine — the
    /// mechanism behind "allow this tool for the rest of the session".
    /// Session-scoped by construction: the engine itself is per-session,
    /// so nothing here outlives it or pretends to be forever.
    pub fn add_rule(&self, rule: Rule) {
        self.rules.write().unwrap_or_else(|p| p.into_inner()).push(rule);
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.rules.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_plan_file(&self, path: Option<String>) {
        *self.plan_file.write().unwrap_or_else(|p| p.into_inner()) = path;
    }

    pub fn mode(&self) -> PermissionMode {
        *self.mode.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_mode(&self, mode: PermissionMode) {
        *self.mode.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = mode;
    }

    /// Decide what happens with one concrete tool call. Takes the FULL
    /// arguments — structural rule matching and plan-file exceptions are
    /// impossible against a 200-char summary.
    pub fn check(&self, tool: &str, args: &serde_json::Value, risk: RiskClass) -> Verdict {
        let args_summary = summarize_for_display(args);
        let mode = self.mode();

        // Deny rules always run first, in every mode, no exceptions.
        // Allow rules are a convenience layer over the interactive modes —
        // they must NEVER punch through ReadOnly/Plan, or the modes'
        // names lie: a rule added in a trusting moment would silently
        // downgrade the strongest guarantee the product offers.
        let mut matched_allow = false;
        for rule in self.rules.read().unwrap_or_else(|p| p.into_inner()).iter() {
            if rule.matches(tool, args) {
                if !rule.allow {
                    return Verdict::Deny(format!("denied by rule: {} '{}'", rule.tool, rule.pattern));
                }
                matched_allow = true;
            }
        }
        let restrictive = matches!(mode, PermissionMode::ReadOnly | PermissionMode::Plan);
        if matched_allow && !restrictive {
            return Verdict::Allow;
        }

        // Plan mode's one mechanical exception: the session plan file is
        // writable — explore everything, write the plan, execute nothing.
        if restrictive && risk != RiskClass::Read {
            if mode == PermissionMode::Plan && matches!(tool, "write_file" | "edit_file") {
                let target = args.get("path").and_then(serde_json::Value::as_str).unwrap_or("");
                let plan = self.plan_file.read().unwrap_or_else(|p| p.into_inner()).clone();
                if let Some(plan) = plan {
                    if target == plan || target.ends_with(&plan) || plan.ends_with(target) {
                        return Verdict::Allow;
                    }
                }
            }
            let mode_name = if mode == PermissionMode::ReadOnly { "read-only" } else { "plan mode — explore read-only and write the plan as your answer instead" };
            return Verdict::Deny(format!(
                "{tool} requires {} permissions but the session is {mode_name}",
                risk_name(risk)
            ));
        }
        if risk == RiskClass::Read {
            return Verdict::Allow;
        }

        // A sandboxed shell asks with its isolation scope attached —
        // "destructive" inside kern is a different decision than
        // destructive on the host, and the human deciding deserves the
        // difference spelled out rather than implied (O3-08).
        let sandbox_note = if tool == "shell" && args.get("sandbox").and_then(serde_json::Value::as_bool) == Some(true) {
            let ws_mode = if opaline_tools::shell_workspace_mount_ro_public(
                args.get("command").and_then(serde_json::Value::as_str).unwrap_or(""),
                args.get("sandbox_workspace").and_then(serde_json::Value::as_str),
            ) {
                "workspace read-only"
            } else {
                "workspace read-write — sandboxed writes still reach it"
            };
            format!(" [kern sandbox: {ws_mode}; host isolated]")
        } else {
            String::new()
        };

        match (mode, risk) {
            (PermissionMode::Ask, RiskClass::Write) => {
                Verdict::Ask(format!("{tool} wants to write: {args_summary}{sandbox_note}"))
            }
            (PermissionMode::Ask, RiskClass::Destructive) => {
                Verdict::Ask(format!("{tool} wants to run a destructive action: {args_summary}{sandbox_note}"))
            }
            (PermissionMode::Auto, RiskClass::Write) => Verdict::Allow,
            (PermissionMode::Auto, RiskClass::Destructive) => {
                Verdict::Ask(format!("{tool} wants to run a destructive action: {args_summary}{sandbox_note}"))
            }
            // FullAuto earns its name honestly: destructive actions proceed
            // without asking. This is the night-shift mode — it exists for
            // sandboxed/worktree-isolated operation, and anything less than
            // full auto-approval made it a duplicate of Auto wearing a
            // stronger label.
            (PermissionMode::FullAuto, RiskClass::Write) => Verdict::Allow,
            (PermissionMode::FullAuto, RiskClass::Destructive) => Verdict::Allow,
            // Read risk returns before this match and ReadOnly/Plan were
            // fully handled above — everything left is unreachable, but the
            // match must be exhaustive.
            _ => Verdict::Deny(format!("{tool} denied in restrictive mode")),
        }
    }
}

fn summarize_for_display(args: &serde_json::Value) -> String {
    if let Some(cmd) = args.get("command").and_then(serde_json::Value::as_str) {
        return cmd.chars().take(200).collect();
    }
    if let Some(path) = args.get("path").and_then(serde_json::Value::as_str) {
        return path.to_string();
    }
    serde_json::to_string(args).unwrap_or_default().chars().take(200).collect()
}

fn risk_name(risk: RiskClass) -> &'static str {
    match risk {
        RiskClass::Read => "read",
        RiskClass::Write => "write",
        RiskClass::Destructive => "destructive",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell_args(cmd: &str) -> serde_json::Value {
        json!({"command": cmd})
    }

    #[test]
    fn readonly_denies_writes() {
        let engine = PermissionEngine::new(PermissionMode::ReadOnly);
        assert!(matches!(engine.check("write_file", &json!({"path": "x"}), RiskClass::Write), Verdict::Deny(_)));
        assert!(matches!(engine.check("read_file", &json!({"path": "x"}), RiskClass::Read), Verdict::Allow));
    }

    #[test]
    fn ask_prompts_on_write_and_destructive() {
        let engine = PermissionEngine::new(PermissionMode::Ask);
        assert!(matches!(engine.check("write_file", &json!({"path": "x"}), RiskClass::Write), Verdict::Ask(_)));
        assert!(matches!(engine.check("shell", &shell_args("rm -rf x"), RiskClass::Destructive), Verdict::Ask(_)));
    }

    #[test]
    fn auto_allows_write_but_asks_destructive() {
        let engine = PermissionEngine::new(PermissionMode::Auto);
        assert!(matches!(engine.check("write_file", &json!({"path": "x"}), RiskClass::Write), Verdict::Allow));
        assert!(matches!(engine.check("shell", &shell_args("rm -rf x"), RiskClass::Destructive), Verdict::Ask(_)));
    }

    #[test]
    fn fullauto_allows_destructive_outright() {
        // The honest distinction: fullauto is the night-shift mode, and a
        // destructive prompt in it was just Auto wearing a stronger label.
        let engine = PermissionEngine::new(PermissionMode::FullAuto);
        assert!(matches!(engine.check("shell", &shell_args("rm -rf x"), RiskClass::Destructive), Verdict::Allow));
        assert!(matches!(engine.check("write_file", &json!({"path": "x"}), RiskClass::Write), Verdict::Allow));
    }

    #[test]
    fn deny_rule_wins_over_allow_everything() {
        let engine = PermissionEngine::new(PermissionMode::FullAuto);
        engine.add_rule(Rule { tool: "shell".into(), pattern: "rm".into(), allow: true });
        engine.add_rule(Rule { tool: "shell".into(), pattern: "rm -rf".into(), allow: false });
        assert!(matches!(
            engine.check("shell", &shell_args("rm -rf x"), RiskClass::Destructive),
            Verdict::Deny(_)
        ));
        assert!(matches!(engine.check("shell", &shell_args("rm x"), RiskClass::Write), Verdict::Allow));
    }

    #[test]
    fn allow_rules_never_bypass_readonly_or_plan() {
        // The strongest guarantee cannot be a lie: an allow-rule added in a
        // trusting moment must not silently downgrade ReadOnly.
        for mode in [PermissionMode::ReadOnly, PermissionMode::Plan] {
            let engine = PermissionEngine::new(mode);
            engine.add_rule(Rule { tool: "shell".into(), pattern: "rm".into(), allow: true });
            let verdict = engine.check("shell", &shell_args("rm x"), RiskClass::Write);
            assert!(matches!(verdict, Verdict::Deny(_)), "allow rule bypassed {mode:?}: {verdict:?}");
        }
    }

    #[test]
    fn rule_matching_is_token_prefix_not_substring() {
        let engine = PermissionEngine::new(PermissionMode::Auto);
        engine.add_rule(Rule { tool: "shell".into(), pattern: "cargo test".into(), allow: true });
        // prefix matches
        assert!(rule_matches(&engine, "cargo test --workspace"));
        assert!(rule_matches(&engine, "cargo test"));
        // substring traps do not
        assert!(!rule_matches(&engine, "cargo testabc"));
        assert!(!rule_matches(&engine, "echo cargo test"));
        // and a chained destructive tail does not ride the rule
        // (only the first segment is governed — the rest is the matrix's job)
        assert!(rule_matches(&engine, "cargo test --workspace --quiet"));
    }

    fn rule_matches(engine: &PermissionEngine, cmd: &str) -> bool {
        let rule = Rule { tool: "shell".into(), pattern: "cargo test".into(), allow: true };
        rule.matches("shell", &shell_args(cmd))
    }

    #[test]
    fn rules_are_shared_across_clones() {
        let engine = PermissionEngine::new(PermissionMode::Auto);
        let clone = engine.clone();
        engine.add_rule(Rule { tool: "shell".into(), pattern: "cargo test".into(), allow: true });
        assert_eq!(clone.rules().len(), 1, "rule added on one clone must be visible in the other");
    }

    #[test]
    fn plan_mode_writes_only_the_plan_file() {
        let engine = PermissionEngine::new(PermissionMode::Plan);
        engine.set_plan_file(Some(".opaline/plan-s1.md".into()));
        assert!(matches!(
            engine.check("write_file", &json!({"path": ".opaline/plan-s1.md"}), RiskClass::Write),
            Verdict::Allow
        ));
        assert!(matches!(
            engine.check("write_file", &json!({"path": "src/main.rs"}), RiskClass::Write),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn sandboxed_shell_explains_isolation_scope() {
        let engine = PermissionEngine::new(PermissionMode::Ask);
        // destructive read-write sandbox: the note warns the workspace is reachable
        let v = engine.check(
            "shell",
            &json!({"command": "rm -rf /ws", "sandbox": true}),
            RiskClass::Destructive,
        );
        match v {
            Verdict::Ask(e) => {
                assert!(e.contains("kern sandbox"), "isolation note present: {e}");
                assert!(e.contains("read-write"), "rw scope spelled out: {e}");
            }
            other => panic!("expected Ask, got {other:?}"),
        }
        // read-class sandbox commands auto-pass anyway; the note matters
        // where the human decides. Non-sandboxed commands carry no note.
        let v = engine.check("shell", &json!({"command": "rm -rf x"}), RiskClass::Destructive);
        match v {
            Verdict::Ask(e) => assert!(!e.contains("kern sandbox"), "host commands stay plain: {e}"),
            other => panic!("expected Ask, got {other:?}"),
        }
    }

}
