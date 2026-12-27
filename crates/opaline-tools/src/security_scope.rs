//! User-owned security-testing scope (O3-14). The model may name a
//! `scope_id`, but the targets, ports, rate and expiry always come from
//! the user's own file — never from model-controlled input. The scope
//! exists for authorized defensive testing: own lab infrastructure, CTF
//! fixtures, and targets the user has written consent for.
//!
//! Failure direction is always closed: a missing, malformed or expired
//! file means "no scope", and no scope means no active testing surface.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::sandbox_policy::{parse_egress_target, EgressTarget};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeTarget {
    /// Hostname, IP or CIDR in the same normalized form as sandbox egress
    /// targets. Parsing reuses the O3-13 validator, so flag-shaped or
    /// control-character entries are impossible here too.
    pub host_or_cidr: String,
    /// Ports the user authorizes for active checks on this target.
    /// Interpretation of an empty list is deliberately restrictive (spec
    /// ambiguity resolved fail-closed): only the kern-mediated web defaults
    /// 80/443 pass the static pre-check. A non-empty list is exhaustive —
    /// never a silent any-port wildcard.
    #[serde(default)]
    pub ports: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityScope {
    pub version: u32,
    pub scope_id: String,
    pub engagement_note: String,
    pub expires_at_unix: u64,
    #[serde(default)]
    pub targets: Vec<ScopeTarget>,
    pub max_rate_per_sec: u32,
}

/// A scope file that parsed, validated, and is within its expiry — the
/// only shape enforcement code ever consumes.
#[derive(Debug, Clone)]
pub struct ActiveScope {
    pub scope_id: String,
    pub engagement_note: String,
    pub targets: Vec<(EgressTarget, Vec<u16>)>,
    pub max_rate_per_sec: u32,
}

impl ActiveScope {
    /// Does this scope cover the normalized target at all (host dimension
    /// only — ports are the static pre-check's business)?
    pub fn covers(&self, target: &EgressTarget) -> bool {
        self.targets.iter().any(|(scope_target, _)| target_within(target, scope_target))
    }

    /// Port check for the static pre-check. Empty user port lists admit
    /// only the kern-mediated web defaults; non-empty lists are exhaustive.
    pub fn port_allowed(&self, target: &EgressTarget, port: u16) -> bool {
        for (scope_target, ports) in &self.targets {
            if target_within(target, scope_target) {
                if ports.is_empty() {
                    return port == 80 || port == 443;
                }
                return ports.contains(&port);
            }
        }
        false
    }
}

fn target_within(target: &EgressTarget, scope: &EgressTarget) -> bool {
    match (target, scope) {
        (EgressTarget::Domain(t), EgressTarget::Domain(s)) => {
            t == s || t.strip_suffix(s.as_str()).is_some_and(|prefix| prefix.ends_with('.'))
        }
        (EgressTarget::Network(t), EgressTarget::Network(s)) => t == s || s.contains(t),
        // A request for "any host" is never inside a concrete scope.
        (EgressTarget::Any, _) => false,
        // A user-scoped wildcard covers everything — explicit user choice.
        (_, EgressTarget::Any) => true,
        _ => false,
    }
}

pub enum ScopeLoad {
    Active(ActiveScope),
    /// No usable scope: absent, malformed, expired, or id mismatch. The
    /// string is a human-readable reason for diagnostics — never a secret.
    Unavailable(String),
}

/// The path the model must never write. Exposed so the permission layer
/// can deny write_file/edit_file against it in every mode, and so tests
/// assert the real location rather than a copy of the logic.
pub fn security_scope_path() -> PathBuf {
    let dir = if let Ok(dir) = std::env::var("OPALINE_CONFIG_DIR") {
        PathBuf::from(dir)
    } else {
        home().join(".opaline")
    };
    dir.join("security-scope.json")
}

fn home() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
    }
}

/// Read and validate the scope file fresh on every call. The spec permits
/// an (mtime, len)-keyed cache, but the file is small and calls are rare;
/// a fresh read has no cache-invalidation failure mode at all. `requested_id`
/// is the model-supplied scope id: it must match the file exactly, or the
/// model could invent ids to bypass the user's engagement boundary.
pub fn load_active_scope(requested_id: &str, now_unix: u64) -> ScopeLoad {
    load_active_scope_from(&security_scope_path(), requested_id, now_unix)
}

/// Path-explicit core of `load_active_scope` — tests exercise this without
/// touching process-wide environment state.
pub fn load_active_scope_from(path: &std::path::Path, requested_id: &str, now_unix: u64) -> ScopeLoad {
    if requested_id.trim().is_empty() {
        return ScopeLoad::Unavailable("empty scope_id requested".into());
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return ScopeLoad::Unavailable(format!("no security-scope.json at {}", path.display())),
    };
    let scope: SecurityScope = match serde_json::from_str(&text) {
        Ok(scope) => scope,
        Err(e) => return ScopeLoad::Unavailable(format!("security-scope.json is malformed: {e}")),
    };
    if scope.version != 1 {
        return ScopeLoad::Unavailable(format!("unsupported scope version {}", scope.version));
    }
    if scope.scope_id != requested_id {
        return ScopeLoad::Unavailable("requested scope_id does not match the user's file".into());
    }
    if scope.expires_at_unix <= now_unix {
        return ScopeLoad::Unavailable("security scope expired".into());
    }
    if scope.max_rate_per_sec == 0 {
        return ScopeLoad::Unavailable("max_rate_per_sec must be positive".into());
    }
    let mut targets = Vec::new();
    for target in &scope.targets {
        match parse_egress_target(&target.host_or_cidr) {
            Ok(parsed) => targets.push((parsed, target.ports.clone())),
            Err(e) => return ScopeLoad::Unavailable(format!("invalid scope target {:?}: {e}", target.host_or_cidr)),
        }
    }
    if targets.is_empty() {
        return ScopeLoad::Unavailable("scope has no targets".into());
    }
    ScopeLoad::Active(ActiveScope {
        scope_id: scope.scope_id,
        engagement_note: scope.engagement_note,
        targets,
        max_rate_per_sec: scope.max_rate_per_sec,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_scope(dir: &tempfile::TempDir, body: &str) -> PathBuf {
        let path = dir.path().join("security-scope.json");
        std::fs::write(&path, body).unwrap();
        path
    }

    fn valid_scope_json() -> String {
        serde_json::json!({
            "version": 1,
            "scope_id": "lab-engagement-1",
            "engagement_note": "own lab, written consent on file",
            "expires_at_unix": 4_000_000_000u64,
            "targets": [
                {"host_or_cidr": "lab.example.com", "ports": [80, 443, 8080]},
                {"host_or_cidr": "10.0.0.0/24", "ports": []}
            ],
            "max_rate_per_sec": 10
        })
        .to_string()
    }

    #[test]
    fn valid_scope_loads_and_matches_targets() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_scope(&dir, &valid_scope_json());
        let ScopeLoad::Active(scope) = load_active_scope_from(&path, "lab-engagement-1", 1_000_000) else {
            panic!("valid scope must load");
        };
        assert!(scope.covers(&EgressTarget::Domain("lab.example.com".into())));
        assert!(scope.covers(&EgressTarget::Domain("www.lab.example.com".into())), "subdomains of a scoped host are inside");
        assert!(!scope.covers(&EgressTarget::Domain("evil-lab.example.com".into())), "suffix without dot boundary is outside");
        assert!(!scope.covers(&EgressTarget::Domain("lab.example.com.evil.tld".into())));
        let inside_net: ipnet::IpNet = "10.0.0.5".parse::<std::net::IpAddr>().unwrap().into();
        let outside_net: ipnet::IpNet = "10.0.1.5".parse::<std::net::IpAddr>().unwrap().into();
        assert!(scope.covers(&EgressTarget::Network(inside_net)));
        assert!(!scope.covers(&EgressTarget::Network(outside_net)));
        assert!(scope.port_allowed(&EgressTarget::Domain("lab.example.com".into()), 8080));
        assert!(!scope.port_allowed(&EgressTarget::Domain("lab.example.com".into()), 22));
        // Empty user port list: kern-mediated web defaults only, never any-port.
        assert!(scope.port_allowed(&EgressTarget::Network(inside_net), 443));
        assert!(scope.port_allowed(&EgressTarget::Network(inside_net), 80));
        assert!(!scope.port_allowed(&EgressTarget::Network(inside_net), 22));
    }

    #[test]
    fn expired_wrong_id_malformed_and_unknown_fields_all_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_scope(&dir, &valid_scope_json());

        assert!(
            matches!(load_active_scope_from(&path, "lab-engagement-1", 5_000_000_000), ScopeLoad::Unavailable(_)),
            "expired scope must close"
        );
        assert!(
            matches!(load_active_scope_from(&path, "invented-by-model", 1_000), ScopeLoad::Unavailable(_)),
            "model-invented id must close"
        );
        assert!(
            matches!(load_active_scope_from(&path, "", 1_000), ScopeLoad::Unavailable(_)),
            "empty id must close"
        );

        std::fs::write(&path, "{not json").unwrap();
        assert!(matches!(load_active_scope_from(&path, "lab-engagement-1", 1_000), ScopeLoad::Unavailable(_)));

        let mut v: serde_json::Value = serde_json::from_str(&valid_scope_json()).unwrap();
        v["stealth"] = serde_json::json!(true);
        std::fs::write(&path, v.to_string()).unwrap();
        assert!(
            matches!(load_active_scope_from(&path, "lab-engagement-1", 1_000), ScopeLoad::Unavailable(_)),
            "unknown fields rejected, not ignored"
        );

        let mut v: serde_json::Value = serde_json::from_str(&valid_scope_json()).unwrap();
        v["targets"][0]["host_or_cidr"] = serde_json::json!("-flag-shaped");
        std::fs::write(&path, v.to_string()).unwrap();
        assert!(
            matches!(load_active_scope_from(&path, "lab-engagement-1", 1_000), ScopeLoad::Unavailable(_)),
            "flag-shaped target rejected"
        );

        let mut v: serde_json::Value = serde_json::from_str(&valid_scope_json()).unwrap();
        v["version"] = serde_json::json!(2);
        std::fs::write(&path, v.to_string()).unwrap();
        assert!(matches!(load_active_scope_from(&path, "lab-engagement-1", 1_000), ScopeLoad::Unavailable(_)), "unknown version closed");
    }

    #[test]
    fn absent_file_is_unavailable_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("security-scope.json");
        assert!(matches!(load_active_scope_from(&path, "anything", 1), ScopeLoad::Unavailable(_)));
    }
}
