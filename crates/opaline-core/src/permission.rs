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
    /// Substring match against the serialized arguments. Simple on purpose:
    /// precise matching is the classifier's job, rules are coarse overrides.
    pub pattern: String,
    pub allow: bool,
}

/// The mode lives behind a shared cell so the GUI (or any controller) can
/// switch it mid-session: clones of the engine all observe the same mode.
#[derive(Clone)]
pub struct PermissionEngine {
    mode: std::sync::Arc<std::sync::RwLock<PermissionMode>>,
    pub rules: Vec<Rule>,
}

impl PermissionEngine {
    pub fn new(mode: PermissionMode) -> Self {
        PermissionEngine { mode: std::sync::Arc::new(std::sync::RwLock::new(mode)), rules: Vec::new() }
    }

    pub fn mode(&self) -> PermissionMode {
        *self.mode.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_mode(&self, mode: PermissionMode) {
        *self.mode.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = mode;
    }

    /// Decide what happens with one concrete tool call.
    pub fn check(&self, tool: &str, args_summary: &str, risk: RiskClass) -> Verdict {
        // Standing user rules beat mode defaults, deny rules beat allow rules.
        let mut matched_allow = false;
        for rule in &self.rules {
            if rule.tool == tool && args_summary.contains(&rule.pattern) {
                if !rule.allow {
                    return Verdict::Deny(format!("denied by rule: {} '{}'", rule.tool, rule.pattern));
                }
                matched_allow = true;
            }
        }
        if matched_allow {
            return Verdict::Allow;
        }

        match (self.mode(), risk) {
            (PermissionMode::ReadOnly, RiskClass::Read) => Verdict::Allow,
            (PermissionMode::ReadOnly, _) => Verdict::Deny(format!(
                "{tool} requires {} permissions but the session is read-only",
                risk_name(risk)
            )),
            (PermissionMode::Plan, RiskClass::Read) => Verdict::Allow,
            (PermissionMode::Plan, _) => Verdict::Deny(format!(
                "{tool} requires {} permissions but the session is in plan mode — explore read-only and write the plan as your answer instead",
                risk_name(risk)
            )),
            (_, RiskClass::Read) => Verdict::Allow,
            (PermissionMode::Ask, RiskClass::Write) => {
                Verdict::Ask(format!("{tool} wants to write: {args_summary}"))
            }
            (PermissionMode::Ask, RiskClass::Destructive) => {
                Verdict::Ask(format!("{tool} wants to run a destructive action: {args_summary}"))
            }
            (PermissionMode::Auto, RiskClass::Write) => Verdict::Allow,
            (PermissionMode::Auto, RiskClass::Destructive) => {
                Verdict::Ask(format!("{tool} wants to run a destructive action: {args_summary}"))
            }
            (PermissionMode::FullAuto, RiskClass::Write) => Verdict::Allow,
            (PermissionMode::FullAuto, RiskClass::Destructive) => {
                Verdict::Ask(format!("destructive action in full-auto mode: {args_summary}"))
            }
        }
    }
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

    #[test]
    fn readonly_denies_writes() {
        let engine = PermissionEngine::new(PermissionMode::ReadOnly);
        assert!(matches!(engine.check("write_file", "path x", RiskClass::Write), Verdict::Deny(_)));
        assert!(matches!(engine.check("read_file", "path x", RiskClass::Read), Verdict::Allow));
    }

    #[test]
    fn ask_prompts_on_write_and_destructive() {
        let engine = PermissionEngine::new(PermissionMode::Ask);
        assert!(matches!(engine.check("write_file", "x", RiskClass::Write), Verdict::Ask(_)));
        assert!(matches!(engine.check("shell", "rm -rf x", RiskClass::Destructive), Verdict::Ask(_)));
    }

    #[test]
    fn auto_allows_write_but_asks_destructive() {
        let engine = PermissionEngine::new(PermissionMode::Auto);
        assert!(matches!(engine.check("write_file", "x", RiskClass::Write), Verdict::Allow));
        assert!(matches!(engine.check("shell", "rm -rf x", RiskClass::Destructive), Verdict::Ask(_)));
    }

    #[test]
    fn deny_rule_wins_over_allow_everything() {
        let mut engine = PermissionEngine::new(PermissionMode::FullAuto);
        engine.rules.push(Rule { tool: "shell".into(), pattern: "rm".into(), allow: true });
        engine.rules.push(Rule { tool: "shell".into(), pattern: "rm -rf".into(), allow: false });
        assert!(matches!(
            engine.check("shell", "rm -rf x", RiskClass::Destructive),
            Verdict::Deny(_)
        ));
        assert!(matches!(engine.check("shell", "rm x", RiskClass::Write), Verdict::Allow));
    }
}
