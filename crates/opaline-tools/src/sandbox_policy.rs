//! Sandbox policy and the single shell-profile computation shared by
//! permission decisions and sandbox execution (O3-13).
//!
//! The security invariant is monotonicity: sandboxing never lowers the
//! command's own risk, and options that widen the workspace mount or the
//! network can only raise the effective risk. The model may request an
//! egress list, but the list that reaches kern is derived from the user's
//! policy — never from the model's raw string.

use crate::framework::RiskClass;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::IpAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxEgressPolicy {
    /// No network unless the model asks for hosts AND those hosts intersect
    /// the user's allowlist. This is the safe default.
    #[default]
    DenyByDefault,
    /// The user's allowlist is available by default; a model request can
    /// only narrow it further.
    UserAllowlist,
    /// The user explicitly accepts unrestricted outbound network. A model
    /// request may still narrow that grant.
    Unrestricted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxPolicy {
    #[serde(default)]
    pub egress_policy: SandboxEgressPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress_allow: Vec<String>,
    /// O3-15: which sandbox backend runs sandboxed commands —
    /// "auto" (Windows → kern, macOS → sandbox-exec, Linux → bubblewrap),
    /// "kern" or "native". Absent means auto. Validated at selection time,
    /// never here — a typo must fail closed at the execution boundary with
    /// a useful message, not silently disappear into a default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_backend: Option<String>,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        SandboxPolicy {
            egress_policy: SandboxEgressPolicy::DenyByDefault,
            egress_allow: Vec::new(),
            sandbox_backend: None,
        }
    }
}

impl SandboxPolicy {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressTarget {
    Any,
    Domain(String),
    Network(IpNet),
}

impl EgressTarget {
    pub fn render(&self) -> String {
        match self {
            EgressTarget::Any => "*".to_string(),
            EgressTarget::Domain(domain) => domain.clone(),
            EgressTarget::Network(net) => net.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressDecision {
    /// The call is not sandboxed; sandbox egress policy does not apply.
    NotApplicable,
    /// Pass `--net none` to kern: loopback-only namespace, no outbound.
    DenyAll,
    /// Pass exactly these normalized targets to kern's filtering proxy.
    AllowList(Vec<String>),
    /// The user explicitly permits unrestricted outbound network.
    Unrestricted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellProfile {
    pub command_risk: RiskClass,
    pub sandbox: bool,
    pub mount_ro: bool,
    pub requested_egress: Option<Vec<String>>,
    pub effective_egress: EgressDecision,
    pub risk: RiskClass,
    /// Valid model-requested targets outside the user's policy. They are
    /// blocked even when the rest of the intersection is allowed.
    pub outside_egress: Vec<String>,
    /// Malformed/argument-injection-shaped entries. They never reach argv.
    pub invalid_egress: Vec<String>,
    /// Malformed entries in the USER's configured allowlist. They are
    /// rejected fail-closed (ignored, never widened into network access),
    /// but surfaced so a typo cannot silently change the user's policy.
    pub invalid_policy_egress: Vec<String>,
    /// Active security-testing scope id (O3-14), present only when the
    /// user's scope file validated and the egress decision was intersected
    /// with the engagement targets.
    pub scope_id: Option<String>,
    /// Valid model-requested targets outside the active security scope.
    /// Same surfacing class as outside_egress: blocked, but the intent is
    /// shown to the human.
    pub outside_scope: Vec<String>,
    pub argument_error: Option<String>,
}

fn valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && label.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && label.chars().last().is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

/// Normalize one user/model egress entry. Anything malformed is an error
/// rather than a kern argument: a target is data, never command-line syntax.
pub fn parse_egress_target(raw: &str) -> Result<EgressTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty egress target".into());
    }
    if trimmed.starts_with('-') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || c == ',') {
        return Err(format!("invalid characters in egress target {trimmed:?}"));
    }
    let normalized = trimmed.trim_end_matches('.').to_ascii_lowercase();
    if normalized == "*" {
        return Ok(EgressTarget::Any);
    }
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return Ok(EgressTarget::Network(IpNet::from(ip)));
    }
    if normalized.contains('/') {
        if let Ok(net) = normalized.parse::<IpNet>() {
            return Ok(EgressTarget::Network(net));
        }
        return Err(format!("invalid CIDR egress target {trimmed:?}"));
    }
    if valid_domain(&normalized) {
        return Ok(EgressTarget::Domain(normalized));
    }
    Err(format!("invalid hostname egress target {trimmed:?}"))
}

fn domain_within(child: &str, parent: &str) -> bool {
    child == parent || child.strip_suffix(parent).is_some_and(|prefix| prefix.ends_with('.'))
}

fn network_within(child: &IpNet, parent: &IpNet) -> bool {
    child == parent || parent.contains(child)
}

pub(crate) fn intersect_target(user: &EgressTarget, requested: &EgressTarget) -> Option<EgressTarget> {
    match (user, requested) {
        (EgressTarget::Any, other) | (other, EgressTarget::Any) => Some(other.clone()),
        (EgressTarget::Domain(user_domain), EgressTarget::Domain(requested_domain)) => {
            if domain_within(requested_domain, user_domain) {
                Some(EgressTarget::Domain(requested_domain.clone()))
            } else if domain_within(user_domain, requested_domain) {
                Some(EgressTarget::Domain(user_domain.clone()))
            } else {
                None
            }
        }
        (EgressTarget::Network(user_net), EgressTarget::Network(requested_net)) => {
            if network_within(requested_net, user_net) {
                Some(EgressTarget::Network(requested_net.clone()))
            } else if network_within(user_net, requested_net) {
                Some(EgressTarget::Network(user_net.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_target_list(raw: &str) -> (Vec<EgressTarget>, Vec<String>) {
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match parse_egress_target(part) {
            Ok(target) => {
                let rendered = target.render();
                if !valid.iter().any(|existing: &EgressTarget| existing.render() == rendered) {
                    valid.push(target);
                }
            }
            Err(_) => invalid.push(display_safe(part)),
        }
    }
    (valid, invalid)
}

fn parse_policy_targets(policy: &SandboxPolicy) -> (Vec<EgressTarget>, Vec<String>) {
    let mut out = Vec::new();
    let mut invalid = Vec::new();
    for raw in &policy.egress_allow {
        // Config entries may be one item per array element or a convenience
        // comma-list inside one element. Both normalize to the same targets.
        let (valid, bad) = parse_target_list(raw);
        for target in valid {
            if !out.iter().any(|existing: &EgressTarget| existing.render() == target.render()) {
                out.push(target);
            }
        }
        invalid.extend(bad);
    }
    (out, invalid)
}

fn render_targets(targets: &[EgressTarget]) -> Vec<String> {
    targets.iter().map(EgressTarget::render).collect()
}

fn intersect_requested(user: &[EgressTarget], requested: &[EgressTarget]) -> (Vec<EgressTarget>, Vec<String>) {
    let mut allowed = Vec::new();
    let mut outside = Vec::new();
    for request in requested {
        let mut intersection = None;
        for user_target in user {
            if let Some(hit) = intersect_target(user_target, request) {
                intersection = Some(hit);
                break;
            }
        }
        if let Some(hit) = intersection {
            if !allowed.iter().any(|existing: &EgressTarget| existing.render() == hit.render()) {
                allowed.push(hit);
            }
        } else {
            outside.push(request.render());
        }
    }
    (allowed, outside)
}

/// The single source of truth consumed by `Shell::risk`, permission-card
/// text, and sandbox argv construction. `policy` is user-controlled input;
/// `args` is model-controlled input. Every model-controlled egress string
/// is normalized and intersected before it can influence execution.
pub fn effective_shell_profile(args: &Value, policy: &SandboxPolicy) -> ShellProfile {
    let command = args.get("command").and_then(Value::as_str).unwrap_or("");
    let command_risk = if command.is_empty() { RiskClass::Write } else { crate::shell::classify_command(command) };
    let sandbox = args.get("sandbox").and_then(Value::as_bool).unwrap_or(false);
    let mode_arg = args.get("sandbox_workspace").and_then(Value::as_str);
    let mut argument_errors = Vec::new();

    if !sandbox && args.get("sandbox_workspace").is_some() {
        argument_errors.push("sandbox_workspace requires sandbox=true".to_string());
    }
    if !sandbox && args.get("egress").is_some() {
        argument_errors.push("egress requires sandbox=true".to_string());
    }

    let mount_ro = match mode_arg {
        Some("ro") => true,
        Some("rw") => false,
        Some(other) => {
            argument_errors.push(format!("sandbox_workspace must be \"ro\" or \"rw\", got {}", display_safe(other)));
            false
        }
        None => command_risk == RiskClass::Read,
    };

    let requested_raw = args.get("egress").and_then(Value::as_str).unwrap_or("");
    let (requested_targets, invalid_egress) = if sandbox && !requested_raw.trim().is_empty() {
        parse_target_list(requested_raw)
    } else {
        (Vec::new(), Vec::new())
    };
    let requested_egress = if sandbox && !requested_raw.trim().is_empty() {
        Some(render_targets(&requested_targets))
    } else {
        None
    };
    let (user_targets, invalid_policy_egress) = parse_policy_targets(policy);

    let mut outside_egress = Vec::new();
    let effective_egress = if !sandbox {
        EgressDecision::NotApplicable
    } else {
        match policy.egress_policy {
            SandboxEgressPolicy::Unrestricted => {
                if requested_targets.is_empty() {
                    EgressDecision::Unrestricted
                } else {
                    EgressDecision::AllowList(render_targets(&requested_targets))
                }
            }
            SandboxEgressPolicy::DenyByDefault | SandboxEgressPolicy::UserAllowlist => {
                if requested_targets.is_empty() && requested_raw.trim().is_empty() {
                    match policy.egress_policy {
                        SandboxEgressPolicy::UserAllowlist if !user_targets.is_empty() => {
                            EgressDecision::AllowList(render_targets(&user_targets))
                        }
                        _ => EgressDecision::DenyAll,
                    }
                } else {
                    let (intersection, outside) = intersect_requested(&user_targets, &requested_targets);
                    outside_egress = outside;
                    if intersection.is_empty() {
                        EgressDecision::DenyAll
                    } else {
                        EgressDecision::AllowList(render_targets(&intersection))
                    }
                }
            }
        }
    };

    let mut risk = command_risk;
    if sandbox && !mount_ro {
        risk = risk.max(RiskClass::Write);
    }
    if !outside_egress.is_empty() || !invalid_egress.is_empty() || mode_arg.is_some_and(|m| !matches!(m, "ro" | "rw")) {
        risk = risk.max(RiskClass::Write);
    }

    ShellProfile {
        command_risk,
        sandbox,
        mount_ro,
        requested_egress,
        effective_egress,
        risk,
        outside_egress,
        invalid_egress,
        invalid_policy_egress,
        scope_id: None,
        outside_scope: Vec::new(),
        argument_error: if argument_errors.is_empty() { None } else { Some(argument_errors.join("; ")) },
    }
}

/// Escape model-controlled text before putting it in a permission card or
/// diagnostic: control characters must not redraw the user's terminal/UI.
pub fn display_safe(raw: &str) -> String {
    raw.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_unicode().collect::<Vec<char>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

pub fn home() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
    }
}

pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("OPALINE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    home().join(".opaline")
}

/// Load the user-level sandbox policy. The canonical editor/schema lives in
/// opaline-core's config; this small read mirror exists here because tools
/// are a lower dependency layer and must enforce the policy even when used
/// without the core config loader. Missing/corrupt policy fails closed to
/// deny-by-default. Parent-environment overrides are deliberate test/operator
/// channels; a child process cannot use them to mutate the already-running
/// parent policy.
pub fn user_sandbox_policy() -> SandboxPolicy {
    let path = config_dir().join("config.json");
    let mut policy = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|root| root.get("sandbox").cloned())
        .and_then(|sandbox| serde_json::from_value::<SandboxPolicy>(sandbox).ok())
        .unwrap_or_default();

    if let Ok(backend) = std::env::var("OPALINE_SANDBOX_BACKEND") {
        policy.sandbox_backend = Some(backend);
    }

    if let Ok(mode) = std::env::var("OPALINE_SANDBOX_EGRESS_POLICY") {
        policy.egress_policy = match mode.as_str() {
            "deny-by-default" => SandboxEgressPolicy::DenyByDefault,
            "user-allowlist" => SandboxEgressPolicy::UserAllowlist,
            "unrestricted" => SandboxEgressPolicy::Unrestricted,
            _ => SandboxEgressPolicy::DenyByDefault,
        };
    }
    if let Ok(allow) = std::env::var("OPALINE_SANDBOX_EGRESS_ALLOW") {
        policy.egress_allow = allow
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    policy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(mode: SandboxEgressPolicy, allow: &[&str]) -> SandboxPolicy {
        SandboxPolicy {
            egress_policy: mode,
            egress_allow: allow.iter().map(|s| s.to_string()).collect(),
            sandbox_backend: None,
        }
    }

    #[test]
    fn domain_validation_accepts_boundaries_and_rejects_argument_injection() {
        assert!(matches!(parse_egress_target("pypi.org"), Ok(EgressTarget::Domain(ref d)) if d == "pypi.org"));
        assert!(matches!(parse_egress_target("PyPI.ORG."), Ok(EgressTarget::Domain(ref d)) if d == "pypi.org"));
        assert!(matches!(parse_egress_target("10.1.2.0/24"), Ok(EgressTarget::Network(_))));
        assert!(parse_egress_target("-flag").is_err());
        assert!(parse_egress_target("pypi.org --evil").is_err());
        assert!(parse_egress_target("evil\npypi.org").is_err());
        assert!(parse_egress_target("-pypi.org").is_err());
        assert!(parse_egress_target("bad..org").is_err());
    }

    #[test]
    fn egress_intersection_uses_domain_boundaries_not_substrings() {
        let args = serde_json::json!({
            "command": "cat README.md",
            "sandbox": true,
            "egress": "pypi.org, evil.com, pypi.org.evil.tld, -flag"
        });
        let profile = effective_shell_profile(&args, &policy(SandboxEgressPolicy::DenyByDefault, &["pypi.org", "files.pythonhosted.org"]));
        assert_eq!(profile.effective_egress, EgressDecision::AllowList(vec!["pypi.org".into()]));
        assert_eq!(profile.outside_egress, vec!["evil.com".to_string(), "pypi.org.evil.tld".to_string()]);
        assert_eq!(profile.invalid_egress, vec!["-flag".to_string()]);
        assert_eq!(profile.risk, RiskClass::Write);
    }

    #[test]
    fn narrower_domain_in_either_direction_is_the_intersection() {
        let user = parse_egress_target("files.pypi.org").unwrap();
        let requested = parse_egress_target("pypi.org").unwrap();
        assert_eq!(intersect_target(&user, &requested), Some(EgressTarget::Domain("files.pypi.org".into())));
        assert_eq!(intersect_target(&requested, &user), Some(EgressTarget::Domain("files.pypi.org".into())));
    }

    #[test]
    fn cidr_containment_uses_the_narrower_network() {
        let user = parse_egress_target("10.0.0.0/8").unwrap();
        let requested = parse_egress_target("10.1.2.0/24").unwrap();
        assert_eq!(intersect_target(&user, &requested), Some(requested.clone()));
        assert_eq!(intersect_target(&requested, &user), Some(requested));
    }

    #[test]
    fn rw_mount_raises_read_commands_to_write() {
        let args = serde_json::json!({"command": "cat README.md", "sandbox": true, "sandbox_workspace": "rw"});
        let profile = effective_shell_profile(&args, &SandboxPolicy::default());
        assert_eq!(profile.command_risk, RiskClass::Read);
        assert!(!profile.mount_ro);
        assert_eq!(profile.risk, RiskClass::Write);
    }

    #[test]
    fn nonsense_mount_mode_is_an_error_and_never_a_silent_default() {
        let args = serde_json::json!({"command": "cat README.md", "sandbox": true, "sandbox_workspace": "garbage"});
        let profile = effective_shell_profile(&args, &SandboxPolicy::default());
        assert!(profile.argument_error.as_deref().unwrap().contains("sandbox_workspace"));
        assert_eq!(profile.risk, RiskClass::Write);
    }

    #[test]
    fn sandbox_only_flags_are_rejected_on_host_execution() {
        let args = serde_json::json!({"command": "cat README.md", "sandbox_workspace": "ro", "egress": "pypi.org"});
        let profile = effective_shell_profile(&args, &SandboxPolicy::default());
        let error = profile.argument_error.unwrap();
        assert!(error.contains("sandbox_workspace requires sandbox=true"));
        assert!(error.contains("egress requires sandbox=true"));
    }

    #[test]
    fn policy_modes_have_distinct_defaults() {
        let args = serde_json::json!({"command": "cat README.md", "sandbox": true});
        assert_eq!(effective_shell_profile(&args, &policy(SandboxEgressPolicy::DenyByDefault, &["pypi.org"])).effective_egress, EgressDecision::DenyAll);
        assert_eq!(effective_shell_profile(&args, &policy(SandboxEgressPolicy::UserAllowlist, &["pypi.org"])).effective_egress, EgressDecision::AllowList(vec!["pypi.org".into()]));
        assert_eq!(effective_shell_profile(&args, &policy(SandboxEgressPolicy::Unrestricted, &[])).effective_egress, EgressDecision::Unrestricted);
    }

    #[test]
    fn malformed_user_allowlist_entries_are_rejected_fail_closed_but_visible() {
        let args = serde_json::json!({"command": "cat README.md", "sandbox": true});
        let profile = effective_shell_profile(
            &args,
            &policy(SandboxEgressPolicy::UserAllowlist, &["pypi.org", "-bad", "evil\nhost"]),
        );
        assert_eq!(profile.effective_egress, EgressDecision::AllowList(vec!["pypi.org".into()]));
        assert_eq!(profile.invalid_policy_egress, vec!["-bad".to_string(), "evil\\u{a}host".to_string()]);
    }
}
