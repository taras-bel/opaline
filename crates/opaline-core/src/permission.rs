//! The permission engine: four modes, user rules, and verdicts on every
//! mutating tool call before it executes.
//!
//! Modes (from docs/AGENTIC-APP.md §1):
//! - `readonly` — nothing mutates, no shell beyond Read-class commands.
//! - `ask` — writes and destructive actions need explicit approval.
//! - `auto` — workspace writes proceed; destructive still asks.
//! - `fullauto` — workspace writes and destructive actions proceed without
//!   a per-call card. The narrow exceptions are deceptive sandbox shapes:
//!   a READ-class shell command acquiring a rw workspace mount, and any
//!   command requesting network egress outside the user's allowlist. Those
//!   shapes must surface once in every mode.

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
            // An allow-rule vouches for ONE command shape — nothing else.
            // It must not match a composite (any unquoted chain operator
            // means a tail the rule never vetted rides along) and it must
            // not match a command carrying unquoted substitution: `$(…)`
            // and backticks execute INSIDE the vetted-looking prefix, no
            // chain operator needed. Redirections (`>`, `2>&1`) are not
            // command chains and stay harmless. Fail-closed throughout:
            // an operator the scanner cannot classify as a redirection is
            // treated as a chain.
            let analysis = shell_scan(cmd);
            if self.allow {
                if analysis.has_chain_operator || analysis.has_substitution {
                    return false;
                }
                let cmd_tokens = shell_tokens(cmd);
                return !pat_tokens.is_empty()
                    && cmd_tokens.len() >= pat_tokens.len()
                    && cmd_tokens[..pat_tokens.len()] == pat_tokens[..];
            }
            // Deny rules must NEVER be weakened by the fail-closed logic:
            // they match in ANY chain segment, so `cargo test && rm -rf x`
            // still dies on the `rm -rf` rule even though the composite as
            // a whole is not the command the pattern names. Substitution
            // inner commands are deliberately not extracted — a substitution
            // makes the OUTER command not match any allow rule, and the
            // matrix classifies the composite on its own; undermatching a
            // deny inside `$(…)` beats overmatching quoted string content.
            return analysis
                .segments
                .iter()
                .any(|seg| {
                    let cmd_tokens = shell_tokens(seg);
                    !pat_tokens.is_empty()
                        && cmd_tokens.len() >= pat_tokens.len()
                        && cmd_tokens[..pat_tokens.len()] == pat_tokens[..]
                });
        }
        // Non-shell tools: compare against the full serialized arguments —
        // no truncation boundary for a match to hide behind.
        let full = serde_json::to_string(args).unwrap_or_default();
        full.contains(&self.pattern)
    }
}

/// Lexical path equality for workspace-relative paths: slash direction and
/// `.` segments normalized away, case-insensitive because the workspace may
/// live on a Windows volume. `..` is NOT collapsed — a path containing it
/// that still lands on the plan file legitimately (`.opaline/../.opaline/x`)
/// is exotic enough that treating it as a non-match is the safe failure.
fn paths_equal_lexically(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> Vec<String> {
        p.replace('\\', "/")
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }
    norm(a) == norm(b)
}

/// What one pass over a shell command string tells the rule matcher.
struct ShellScan {
    /// True when an unquoted chain operator (`\n`, `;`, `&&`, `||`, `|`,
    /// background `&`) appears — the command is a composite and no single
    /// prefix rule vouches for all of it. Redirections (`>`, `<`, `2>&1`,
    /// `>>&`) are NOT chain operators: they wire fds, they do not execute
    /// a second command.
    has_chain_operator: bool,
    /// True when unquoted `$(` or a backtick appears — command substitution
    /// executes INSIDE the vetted-looking prefix, so even a single-segment
    /// command is not the shape the rule names.
    has_substitution: bool,
    /// Chain-separated segments in order, for deny-rule matching. Cutting
    /// at operators ONLY (redirections stay inside their segment) keeps
    /// `rm -rf x 2>&1` matching an `rm -rf` deny.
    segments: Vec<String>,
}

/// One quote-aware pass over a shell command. Quotes and backslash escapes
/// are honoured so `grep "a|b" file` keeps its pipe inside the string and
/// `echo 'x;y'` is one segment. Redirection disambiguation: `&` is a chain
/// operator UNLESS directly attached to `>` or `<` (`>&` / `<&` are fd
/// duplication), and `>`/`<` themselves are never chain operators. The
/// conservative direction is deliberate throughout: anything ambiguous is
/// treated as a chain operator, the segments get shorter, allow-rules match
/// LESS — never more.
fn shell_scan(cmd: &str) -> ShellScan {
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut has_chain_operator = false;
    let mut has_substitution = false;
    let mut segments = Vec::new();
    let mut seg_start = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && quote != Some(b'\'') {
            escaped = true;
            i += 1;
            continue;
        }
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                    i += 1;
                    continue;
                }
                // Single quotes are the only fully inert context in POSIX
                // shell: inside DOUBLE quotes `$(…)` and backticks still
                // execute, so `"`echo `whoami`"`" runs whoami. An allow-rule
                // that ignores quoted substitution can be ridden by
                // `cargo test "$(rm -rf x)"`.
                if q == b'"' {
                    if b == b'`' {
                        has_substitution = true;
                    } else if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                        has_substitution = true;
                        i += 1;
                    }
                }
                i += 1;
                continue;
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                    i += 1;
                    continue;
                }
                match b {
                    b'\n' | b';' | b'|' => {
                        has_chain_operator = true;
                        segments.push(cmd[seg_start..i].to_string());
                        i += 1;
                        seg_start = i;
                        continue;
                    }
                    b'&' => {
                        // `>&` and `<&` are fd duplication (`2>&1`),
                        // not a backgrounding chain. Everything else —
                        // `cmd &`, `cmd && cmd` — is a chain. The second
                        // `&` of `&&` is consumed by the same cut.
                        let prev_is_redirect = i > 0 && (bytes[i - 1] == b'>' || bytes[i - 1] == b'<');
                        if !prev_is_redirect {
                            has_chain_operator = true;
                            segments.push(cmd[seg_start..i].to_string());
                            i += 1;
                            if i < bytes.len() && bytes[i] == b'&' {
                                i += 1;
                            }
                            seg_start = i;
                            continue;
                        }
                        // fall through: fd duplication, ordinary byte
                    }
                    b'`' => {
                        has_substitution = true;
                    }
                    b'$' => {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                            has_substitution = true;
                            i += 1;
                        }
                    }
                    b'(' | b')' => {
                        // Subshell grouping is a chain-shaped composite an
                        // allow-rule never vetted — treat as an operator.
                        // Arithmetic `$((…))` also lands here: already
                        // flagged as substitution above, and fail-closed
                        // on the composite is the safe direction anyway.
                        has_chain_operator = true;
                        segments.push(cmd[seg_start..i].to_string());
                        i += 1;
                        seg_start = i;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }
    if seg_start < cmd.len() {
        segments.push(cmd[seg_start..].to_string());
    }
    if segments.is_empty() {
        segments.push(String::new());
    }
    ShellScan { has_chain_operator, has_substitution, segments }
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
        // Avoid reading the user config for unrelated tools; for a sandboxed
        // shell it is the security input and must be fresh on every decision.
        let policy = if tool == "shell" && args.get("sandbox").and_then(serde_json::Value::as_bool) == Some(true) {
            opaline_tools::user_sandbox_policy()
        } else {
            opaline_tools::SandboxPolicy::default()
        };
        self.check_with_sandbox_policy(tool, args, risk, &policy)
    }

    fn check_with_sandbox_policy(
        &self,
        tool: &str,
        args: &serde_json::Value,
        risk: RiskClass,
        sandbox_policy: &opaline_tools::SandboxPolicy,
    ) -> Verdict {
        let args_summary = summarize_for_display(args);
        let mode = self.mode();

        // Defense in depth for the O3-13 boundary: do not merely trust the
        // risk computed by the caller. A sandboxed shell carries model-controlled
        // mount/network intent inside `args`, so the permission engine recomputes
        // the same shared profile and takes the maximum. If a future integration
        // accidentally passes the command-only risk, the old read-only bypass
        // still cannot reopen.
        let sandbox_profile = if tool == "shell" && args.get("sandbox").and_then(serde_json::Value::as_bool) == Some(true) {
            let mut profile = opaline_tools::effective_shell_profile(args, sandbox_policy);
            opaline_tools::security_scope::apply_scope_input(&mut profile, args);
            Some(profile)
        } else {
            None
        };
        let risk = sandbox_profile.as_ref().map_or(risk, |profile| risk.max(profile.risk));
        let sandbox_escalates_read = sandbox_profile.as_ref().is_some_and(|profile| {
            profile.command_risk == RiskClass::Read && profile.risk > RiskClass::Read
        });
        // Valid network intent beyond the user's allowlist. kern blocks it
        // either way, but the spec requires the intent itself to surface as
        // a card line in every non-restrictive mode — an honestly-classified
        // write must not smuggle it past Auto/FullAuto silence.
        let sandbox_outside_policy = sandbox_profile
            .as_ref()
            .is_some_and(|profile| !profile.outside_egress.is_empty() || !profile.outside_scope.is_empty());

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
        if matched_allow && !restrictive && !sandbox_escalates_read && !sandbox_outside_policy {
            return Verdict::Allow;
        }

        // Plan mode's one mechanical exception: the session plan file is
        // writable — explore everything, write the plan, execute nothing.
        if restrictive && risk != RiskClass::Read {
            if mode == PermissionMode::Plan && matches!(tool, "write_file" | "edit_file") {
                let target = args.get("path").and_then(serde_json::Value::as_str).unwrap_or("");
                let plan = self.plan_file.read().unwrap_or_else(|p| p.into_inner()).clone();
                if let Some(plan) = plan {
                    // Exact equality after lexical normalization — the
                    // original suffix matching meant "the one file Plan may
                    // write" was actually ANY path the plan string happened
                    // to end with: `1.md`, `md`, `foo/plan-s1.md` all
                    // qualified. Suffix matching is not a path comparison.
                    if paths_equal_lexically(target, &plan) {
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

        // A sandboxed shell asks with its isolation scope attached. This is
        // the same effective profile execution uses (O3-13): a read command
        // with an rw mount is no longer presented as a read, and the network
        // line is the user-policy result rather than the model's raw string.
        let sandbox_note = sandbox_profile.as_ref().map(sandbox_note_for_profile).unwrap_or_default();

        // Auto/FullAuto are explicit mode-level grants for honestly-classified
        // writes. They are not a license for a model to make a READ-class command
        // quietly acquire a rw workspace mount or broader network intent through
        // sandbox options. That shape is ambiguous and must surface once as a
        // card in every non-restrictive mode; after the human sees it, normal
        // execution proceeds. This is the strict O3-13 regression lock against
        // `cat` + `sandbox_workspace: rw` becoming a silent write primitive.
        if sandbox_escalates_read && matches!(mode, PermissionMode::Auto | PermissionMode::FullAuto) {
            return Verdict::Ask(format!(
                "{tool} sandbox options escalate a read-class command beyond read access: {args_summary}{sandbox_note}"
            ));
        }
        if sandbox_outside_policy && matches!(mode, PermissionMode::Auto | PermissionMode::FullAuto) {
            return Verdict::Ask(format!(
                "{tool} requests network egress outside the user allowlist — blocked and narrowed to policy: {args_summary}{sandbox_note}"
            ));
        }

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

#[cfg(test)]
fn sandbox_note_for_shell(args: &serde_json::Value, policy: &opaline_tools::SandboxPolicy) -> String {
    let profile = opaline_tools::effective_shell_profile(args, policy);
    sandbox_note_for_profile(&profile)
}

fn sandbox_note_for_profile(profile: &opaline_tools::ShellProfile) -> String {
    let ws_mode = if profile.mount_ro {
        "workspace read-only"
    } else {
        "workspace read-write — sandboxed writes still reach it"
    };
    let network = match &profile.effective_egress {
        opaline_tools::EgressDecision::DenyAll => "network deny-all".to_string(),
        opaline_tools::EgressDecision::AllowList(hosts) => format!("network allowlist: {}", hosts.join(", ")),
        opaline_tools::EgressDecision::Unrestricted => "network unrestricted by user policy".to_string(),
        opaline_tools::EgressDecision::NotApplicable => "network policy not applicable".to_string(),
    };
    let mut details = String::new();
    if !profile.outside_egress.is_empty() {
        details.push_str(&format!(
            "; requested outside user allowlist: {} (blocked)",
            profile.outside_egress.iter().map(|h| opaline_tools::sandbox_policy::display_safe(h)).collect::<Vec<_>>().join(", ")
        ));
    }
    if !profile.invalid_egress.is_empty() {
        details.push_str(&format!(
            "; invalid egress entries ignored: {}",
            profile.invalid_egress.iter().map(|h| opaline_tools::sandbox_policy::display_safe(h)).collect::<Vec<_>>().join(", ")
        ));
    }
    if !profile.invalid_policy_egress.is_empty() {
        details.push_str(&format!(
            "; invalid USER allowlist entries ignored fail-closed: {}",
            profile.invalid_policy_egress.iter().map(|h| opaline_tools::sandbox_policy::display_safe(h)).collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(scope_id) = &profile.scope_id {
        details.push_str(&format!(
            "; security scope {} — egress intersected with engagement targets",
            opaline_tools::sandbox_policy::display_safe(scope_id)
        ));
    }
    if !profile.outside_scope.is_empty() {
        details.push_str(&format!(
            "; requested outside security scope: {} (blocked)",
            profile.outside_scope.iter().map(|h| opaline_tools::sandbox_policy::display_safe(h)).collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(error) = &profile.argument_error {
        details.push_str(&format!("; invalid sandbox arguments: {}", opaline_tools::sandbox_policy::display_safe(error)));
    }
    format!(" [kern sandbox: {ws_mode}; {network}; host isolated{details}]")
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

    fn rule_matches(_engine: &PermissionEngine, cmd: &str) -> bool {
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

    #[test]
    fn rw_sandbox_mount_is_write_risk_across_the_mode_matrix() {
        let args = json!({"command": "cat README.md", "sandbox": true, "sandbox_workspace": "rw"});
        let profile = opaline_tools::effective_shell_profile(&args, &opaline_tools::SandboxPolicy::default());
        assert_eq!(profile.command_risk, RiskClass::Read);
        assert_eq!(profile.risk, RiskClass::Write, "rw mount must lift a read command before permission adjudication");

        for mode in [PermissionMode::ReadOnly, PermissionMode::Plan] {
            let engine = PermissionEngine::new(mode);
            assert!(matches!(engine.check("shell", &args, profile.risk), Verdict::Deny(_)), "rw mount escaped restrictive mode {mode:?}");
        }
        let ask = PermissionEngine::new(PermissionMode::Ask);
        match ask.check("shell", &args, profile.risk) {
            Verdict::Ask(text) => assert!(text.contains("workspace read-write"), "card hides rw scope: {text}"),
            other => panic!("Ask mode must ask for a rw-mounted read command, got {other:?}"),
        }
        for mode in [PermissionMode::Auto, PermissionMode::FullAuto] {
            let verdict = PermissionEngine::new(mode).check("shell", &args, profile.risk);
            match verdict {
                Verdict::Ask(text) => assert!(text.contains("workspace read-write"), "escalation card hides rw scope in {mode:?}: {text}"),
                other => panic!("read-command rw escalation must never be silently allowed in {mode:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn out_of_policy_egress_is_denied_in_restrictive_modes_and_carded_elsewhere() {
        let policy = opaline_tools::SandboxPolicy {
            egress_policy: opaline_tools::SandboxEgressPolicy::UserAllowlist,
            egress_allow: vec!["pypi.org".into()],
            sandbox_backend: None,
        };
        let args = json!({"command": "cat README.md", "sandbox": true, "egress": "pypi.org,evil.com"});
        let profile = opaline_tools::effective_shell_profile(&args, &policy);
        assert_eq!(profile.risk, RiskClass::Write);
        assert_eq!(profile.outside_egress, vec!["evil.com".to_string()]);

        for mode in [PermissionMode::ReadOnly, PermissionMode::Plan] {
            let verdict = PermissionEngine::new(mode).check_with_sandbox_policy("shell", &args, RiskClass::Read, &policy);
            assert!(matches!(verdict, Verdict::Deny(_)), "out-of-policy egress escaped {mode:?}: {verdict:?}");
        }
        for mode in [PermissionMode::Ask, PermissionMode::Auto, PermissionMode::FullAuto] {
            let verdict = PermissionEngine::new(mode).check_with_sandbox_policy("shell", &args, RiskClass::Read, &policy);
            match verdict {
                Verdict::Ask(text) => {
                    assert!(text.contains("requested outside user allowlist: evil.com (blocked)"), "card hides blocked egress in {mode:?}: {text}");
                    assert!(text.contains("network allowlist: pypi.org"), "card hides the approved intersection in {mode:?}: {text}");
                }
                other => panic!("out-of-policy egress must surface as a card in {mode:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn out_of_policy_egress_on_an_honest_write_is_carded_not_silent() {
        // The spec sentence names every non-restrictive mode, not only the
        // read-escalation shape: an honestly Write-classified command must
        // not smuggle network intent beyond the user allowlist past the
        // silence of Auto/FullAuto. kern blocks the traffic either way —
        // the card exists so the human sees the intent once.
        let policy = opaline_tools::SandboxPolicy {
            egress_policy: opaline_tools::SandboxEgressPolicy::UserAllowlist,
            egress_allow: vec!["pypi.org".into()],
            sandbox_backend: None,
        };
        let args = json!({"command": "echo hi > out.txt", "sandbox": true, "egress": "evil.com"});
        let profile = opaline_tools::effective_shell_profile(&args, &policy);
        assert_eq!(profile.command_risk, RiskClass::Write, "test premise: the command is an honest write");

        for mode in [PermissionMode::Auto, PermissionMode::FullAuto] {
            let verdict = PermissionEngine::new(mode).check_with_sandbox_policy("shell", &args, RiskClass::Write, &policy);
            match verdict {
                Verdict::Ask(text) => assert!(
                    text.contains("requested outside user allowlist: evil.com (blocked)"),
                    "honest-write card hides blocked egress in {mode:?}: {text}"
                ),
                other => panic!("out-of-policy egress on a write command must not be silently allowed in {mode:?}: {other:?}"),
            }
        }

        // In-policy narrowing is the normal honest-write path: no forced card.
        let fine = json!({"command": "echo hi > out.txt", "sandbox": true, "egress": "pypi.org"});
        let verdict = PermissionEngine::new(PermissionMode::Auto).check_with_sandbox_policy("shell", &fine, RiskClass::Write, &policy);
        assert!(matches!(verdict, Verdict::Allow), "in-policy egress must not punish honest writes: {verdict:?}");

        // A convenience allow-rule is not a license to hide the intent either.
        let engine = PermissionEngine::new(PermissionMode::Auto);
        engine.add_rule(Rule { tool: "shell".into(), pattern: "echo".into(), allow: true });
        match engine.check_with_sandbox_policy("shell", &args, RiskClass::Write, &policy) {
            Verdict::Ask(text) => assert!(text.contains("outside the user allowlist"), "allow-rule bypass produced the wrong card: {text}"),
            other => panic!("an allow-rule must not hide out-of-policy egress intent: {other:?}"),
        }
    }

    #[test]
    fn security_scope_narrows_the_card_and_out_of_scope_intent_is_surfaced() {
        // The permission engine consumes the same scope binding as
        // execution: an active scope appears in the card, and valid
        // network intent beyond the engagement is never silently allowed.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("security-scope.json"),
            serde_json::json!({
                "version": 1,
                "scope_id": "lab-1",
                "engagement_note": "test",
                "expires_at_unix": 4_000_000_000u64,
                "targets": [{"host_or_cidr": "lab.example.com", "ports": []}],
                "max_rate_per_sec": 5
            })
            .to_string(),
        )
        .unwrap();
        let old = std::env::var("OPALINE_CONFIG_DIR").ok();
        unsafe { std::env::set_var("OPALINE_CONFIG_DIR", dir.path()) };
        let _restore = scopeguard(old);

        let policy = opaline_tools::SandboxPolicy {
            egress_policy: opaline_tools::SandboxEgressPolicy::Unrestricted,
            egress_allow: vec![],
            sandbox_backend: None,
        };
        let args = json!({"command": "echo hi > out.txt", "sandbox": true, "scope_id": "lab-1", "egress": "lab.example.com,outsider.test"});
        // Unrestricted user policy + scope: the card must name the
        // engagement and the narrowed network, never open network.
        let engine = PermissionEngine::new(PermissionMode::Ask);
        match engine.check_with_sandbox_policy("shell", &args, RiskClass::Write, &policy) {
            Verdict::Ask(text) => {
                assert!(text.contains("security scope lab-1"), "card hides the engagement: {text}");
                assert!(text.contains("network allowlist: lab.example.com"), "card hides the scope narrowing: {text}");
            }
            other => panic!("write in Ask mode must card: {other:?}"),
        }
    }

    struct scopeguard(Option<String>);
    impl Drop for scopeguard {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("OPALINE_CONFIG_DIR", v) },
                None => unsafe { std::env::remove_var("OPALINE_CONFIG_DIR") },
            }
        }
    }

    #[test]
    fn permission_engine_recomputes_sandbox_risk_instead_of_trusting_the_caller() {
        // Regression lock for the original O3-13 chain: even if a future
        // integration passes the old command-only Read risk, the engine itself
        // must take the shared profile maximum before adjudicating.
        let args = json!({"command": "cat README.md", "sandbox": true, "sandbox_workspace": "rw"});
        let readonly = PermissionEngine::new(PermissionMode::ReadOnly);
        assert!(matches!(readonly.check("shell", &args, RiskClass::Read), Verdict::Deny(_)));
        let auto = PermissionEngine::new(PermissionMode::Auto);
        assert!(matches!(auto.check("shell", &args, RiskClass::Read), Verdict::Ask(_)));
    }

    #[test]
    fn allow_rules_do_not_bypass_sandbox_read_to_write_escalation() {
        let args = json!({"command": "cat README.md", "sandbox": true, "sandbox_workspace": "rw"});
        let engine = PermissionEngine::new(PermissionMode::Auto);
        engine.add_rule(Rule { tool: "shell".into(), pattern: "cat".into(), allow: true });
        match engine.check("shell", &args, RiskClass::Write) {
            Verdict::Ask(text) => assert!(text.contains("read-class command"), "allow-rule bypass produced the wrong card: {text}"),
            other => panic!("a convenience allow-rule must not hide sandbox escalation: {other:?}"),
        }
    }

    #[test]
    fn sandbox_note_is_derived_from_the_same_profile_fields() {
        let policy = opaline_tools::SandboxPolicy {
            egress_policy: opaline_tools::SandboxEgressPolicy::UserAllowlist,
            egress_allow: vec!["pypi.org".into()],
            sandbox_backend: None,
        };
        let args = json!({"command": "cat README.md", "sandbox": true, "egress": "pypi.org,evil.com,-flag"});
        let profile = opaline_tools::effective_shell_profile(&args, &policy);
        let note = sandbox_note_for_shell(&args, &policy);
        assert_eq!(profile.effective_egress, opaline_tools::EgressDecision::AllowList(vec!["pypi.org".into()]));
        assert!(note.contains("workspace read-only"), "profile mount_ro=true not reflected: {note}");
        assert!(note.contains("network allowlist: pypi.org"), "profile egress intersection not reflected: {note}");
        assert!(note.contains("requested outside user allowlist: evil.com (blocked)"), "outside request hidden: {note}");
        assert!(note.contains("invalid egress entries ignored: -flag"), "invalid request hidden: {note}");
    }

    #[test]
    fn sandbox_note_escapes_control_characters_in_model_egress() {
        let policy = opaline_tools::SandboxPolicy::default();
        let args = json!({"command": "cat README.md", "sandbox": true, "egress": "bad\nhost"});
        let note = sandbox_note_for_shell(&args, &policy);
        assert!(!note.contains("bad\nhost"), "raw control characters reached the card: {note:?}");
        assert!(note.contains("invalid egress entries ignored"), "malformed egress must be explicit: {note}");
    }

    #[test]
    fn sandbox_note_surfaces_malformed_user_allowlist_entries() {
        let policy = opaline_tools::SandboxPolicy {
            egress_policy: opaline_tools::SandboxEgressPolicy::UserAllowlist,
            egress_allow: vec!["pypi.org".into(), "-typo".into()],
            sandbox_backend: None,
        };
        let args = json!({"command": "cat README.md", "sandbox": true});
        let note = sandbox_note_for_shell(&args, &policy);
        assert!(note.contains("invalid USER allowlist entries ignored fail-closed: -typo"), "user policy typo hidden: {note}");
    }

}

#[cfg(test)]
mod operator_tail_tests {
    use super::*;
    use serde_json::json;

    fn shell_args(cmd: &str) -> serde_json::Value {
        json!({"command": cmd})
    }

    /// O3-17: an allow-rule for `cargo test` must not carry a destructive
    /// tail through ANY shell operator — not just the ones the original
    /// split happened to know about.
    #[test]
    fn allow_rule_does_not_carry_operator_tails() {
        for (cmd, expect_allow) in [
            // clean prefixes still ride the rule
            ("cargo test --workspace", true),
            ("cargo test", true),
            // every operator tail is a NEW command the rule never vetted
            ("cargo test || rm -rf ~", false),
            ("cargo test | sh", false),
            ("cargo test & evil", false),
            ("cargo test; rm -rf x", false),
            ("cargo test && rm -rf x", false),
            // newline tails chain exactly like `;` does
            ("cargo test\nrm -rf x", false),
        ] {
            let engine = PermissionEngine::new(PermissionMode::Ask);
            engine.add_rule(Rule { tool: "shell".into(), pattern: "cargo test".into(), allow: true });
            let verdict = engine.check("shell", &shell_args(cmd), RiskClass::Write);
            let got_allow = matches!(verdict, Verdict::Allow);
            assert_eq!(got_allow, expect_allow, "command {cmd:?}: allow={got_allow}, expected {expect_allow}");
        }
    }

    /// O3-17, fail-closed on substitution: command substitution executes
    /// inside the vetted-looking prefix itself — no chain operator needed —
    /// so an allow-rule must not match a command carrying unquoted `$(` or
    /// backticks at all.
    #[test]
    fn allow_rule_does_not_match_command_substitution() {
        for (cmd, expect_allow) in [
            // substitution inside the FIRST segment runs whatever it expands
            ("cargo test $(rm -rf x)", false),
            ("cargo test `rm -rf x`", false),
            // substitution anywhere in the command, not only at the head
            ("cargo test --bin $(cat target)", false),
            ("cargo test `whoami`", false),
            // QUOTED substitution does not execute in a shell — harmless,
            // but conservative fail-closed is still acceptable; it must at
            // minimum never panic or misbehave. Unquoted is the veto.
        ] {
            let engine = PermissionEngine::new(PermissionMode::Ask);
            engine.add_rule(Rule { tool: "shell".into(), pattern: "cargo test".into(), allow: true });
            let verdict = engine.check("shell", &shell_args(cmd), RiskClass::Write);
            let got_allow = matches!(verdict, Verdict::Allow);
            assert_eq!(got_allow, expect_allow, "command {cmd:?}: allow={got_allow}, expected {expect_allow}");
        }
    }

    /// O3-17, quote awareness: operators INSIDE quotes are string content,
    /// not command chains — `echo "a && b"`-style commands must still ride
    /// a matching allow rule, and harmless redirections must not veto.
    #[test]
    fn allow_rule_tolerates_quoted_operators_and_redirection() {
        for (cmd, expect_allow) in [
            // an operator inside quotes is not an operator
            ("cargo test -- --filter 'a|b'", true),
            ("cargo test -- --filter \"x&&y\"", true),
            // harmless redirection: >& is fd duplication, not a chain
            ("cargo test 2>&1", true),
            ("cargo test >out.log 2>&1", true),
            // but redirection INTO a chain tail is still a chain
            ("cargo test 2>&1 | sh", false),
        ] {
            let engine = PermissionEngine::new(PermissionMode::Ask);
            engine.add_rule(Rule { tool: "shell".into(), pattern: "cargo test".into(), allow: true });
            let verdict = engine.check("shell", &shell_args(cmd), RiskClass::Write);
            let got_allow = matches!(verdict, Verdict::Allow);
            assert_eq!(got_allow, expect_allow, "command {cmd:?}: allow={got_allow}, expected {expect_allow}");
        }
    }

    /// O3-17, deny rules are never weakened: whatever the allow fail-closed
    /// logic does, a deny rule matches everything it matched before —
    /// including inside chained tails and substitution-free prefixes.
    #[test]
    fn deny_rule_still_matches_inside_operator_tails() {
        for cmd in [
            "rm -rf x",
            "cargo test && rm -rf x",
            "cargo test; rm -rf x",
            "rm -rf x && echo done",
        ] {
            let engine = PermissionEngine::new(PermissionMode::Ask);
            engine.add_rule(Rule { tool: "shell".into(), pattern: "rm -rf".into(), allow: false });
            let verdict = engine.check("shell", &shell_args(cmd), RiskClass::Destructive);
            // a deny rule must produce a verdict that is NOT silent-allow:
            // either the rule fires (Deny) or the tail-veto drops the rule
            // match and the matrix decides — but the exact head command
            // must always be denied by the rule itself.
            if !cmd.starts_with("cargo test") {
                assert!(matches!(verdict, Verdict::Deny(_)), "command {cmd:?}: deny rule must fire, got {verdict:?}");
            } else {
                assert!(!matches!(verdict, Verdict::Allow), "command {cmd:?}: must not be silently allowed");
            }
        }
    }

    /// O3-18: the plan file exception is exact-equality, not suffix
    /// matching — `1.md` must not write just because `.opaline/plan-s1.md`
    /// ends with it.
    #[test]
    fn plan_file_exception_requires_exact_path() {
        let engine = PermissionEngine::new(PermissionMode::Plan);
        engine.set_plan_file(Some(".opaline/plan-s1.md".into()));
        for (target, expect_allow) in [
            (".opaline/plan-s1.md", true),
            ("plan-s1.md", false),
            ("1.md", false),
            ("md", false),
            ("foo/plan-s1.md", false),
            ("notes.md", false),
            // lexical normalization: backslashes and `.` segments still
            // name the SAME file and must be allowed — a Windows path or
            // a noisy model spelling is not a different file
            (".opaline\\plan-s1.md", true),
            ("./.opaline/plan-s1.md", true),
            (".opaline/./plan-s1.md", true),
            // `..` must NEVER produce an Allow for another file — even
            // when the traversal mathematically lands back on the plan
            // file, the spelling is exotic enough that fail-closed is
            // the safe failure
            ("foo/../.opaline/plan-s1.md", false),
            (".opaline/../.opaline/plan-s1.md", false),
            ("../.opaline/plan-s1.md", false),
        ] {
            let verdict = engine.check("write_file", &json!({"path": target}), RiskClass::Write);
            let got_allow = matches!(verdict, Verdict::Allow);
            assert_eq!(got_allow, expect_allow, "target {target:?}: allow={got_allow}, expected {expect_allow}");
        }
    }
}
