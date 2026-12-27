//! Child-process environment hygiene (O3-16). The leak being closed: a
//! shell command or MCP stdio server inherits opaline's whole environment
//! by default — provider keys included — and any script the agent runs
//! (a downloaded test, a compromised postinstall) prints `env` into
//! stdout, which flows into the model's context and onward to the cloud
//! provider, or POSTs it anywhere. No permission prompt ever sees this:
//! the command being approved is `npm test`, not the exfiltration.
//!
//! The default is scrubbing, not enumeration of what to keep: a blacklist
//! cannot know every variable a user needs (`PATH`, `SystemRoot`, locale,
//! proxy settings), so everything not secret-shaped survives. What the
//! policy removes is exact-name and suffix-matched credential material —
//! never substring matching, because `KEYBOARD_LAYOUT`, `PATHEXT` and
//! `TOKENIZER_PATH` are not secrets.
//!
//! Values are never serialized anywhere: the decision carries removed
//! NAMES only, and those names are all the journal or UI ever sees.

/// Exact names that are always credential material, whoever set them.
const KNOWN_SECRETS: &[&str] = &[
    "OPALINE_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "MOONSHOT_API_KEY",
    "KIMI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "HF_TOKEN",
    "HUGGINGFACE_HUB_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "DATABASE_URL",
    "REDIS_URL",
    "NPM_TOKEN",
];

/// Suffixes that mark credential material whoever owns the prefix —
/// `FOO_API_KEY` is a key no matter what FOO is. Deliberately suffixes,
/// never substrings: `API_KEY_NAME` describes a key, `TOKENIZER_PATH` is
/// a model path, and neither is credential material.
const SECRET_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_AUTH_TOKEN",
    "_ACCESS_TOKEN",
    "_REFRESH_TOKEN",
    "_PRIVATE_KEY",
    "_CLIENT_SECRET",
];

/// Whether a variable name is credential-shaped under the policy.
/// Case-sensitive on purpose: environment names are case-sensitive on
/// unix and effectively case-preserving on Windows, and lowering the bar
/// would scrub legitimate lookalikes.
pub fn is_secret_name(name: &str) -> bool {
    KNOWN_SECRETS.contains(&name) || SECRET_SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// The outcome of the policy: what the child gets and what was removed.
/// `set` carries values because the child needs them; `removed_labels`
/// is names-only by construction — nothing in this module ever puts a
/// removed VALUE into a return type.
pub struct ChildEnvDecision {
    pub set: Vec<(String, String)>,
    pub removed_labels: Vec<String>,
}

/// Pure policy core (O3-16 part 1): parent environment in, scrubbed
/// environment out. `allow` is the user's explicit opt-in list — names
/// in it survive even when secret-shaped, because the user said so; the
/// UI surfaces exactly those names as "passed through deliberately".
/// Variables with empty names or embedded '=' are malformed entries the
/// OS would reject anyway — they drop silently.
pub fn child_env_policy(parent: &[(String, String)], allow: &[String]) -> ChildEnvDecision {
    let mut set = Vec::new();
    let mut removed_labels = Vec::new();
    for (name, value) in parent {
        if name.is_empty() || name.contains('=') {
            continue;
        }
        if is_secret_name(name) && !allow.iter().any(|a| a == name) {
            removed_labels.push(name.clone());
            continue;
        }
        set.push((name.clone(), value.clone()));
    }
    ChildEnvDecision { set, removed_labels }
}

/// The user's pass-through list, read once per process from the PARENT
/// environment — a channel the agent cannot influence from inside the
/// session, exactly like the config-file variant it stands in for until
/// the `security.child_env` config schema lands. Comma-separated names.
pub fn allow_list() -> Vec<String> {
    static ALLOW: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ALLOW.get_or_init(|| {
        std::env::var("OPALINE_CHILD_ENV_ALLOW")
            .map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default()
    })
    .clone()
}

/// Apply the scrubbed environment to a command about to spawn. Returns
/// the removed names so the caller can surface them (journal, UI hint) —
/// values never leave this function. `env_clear` + selective re-add is
/// correct here even on Windows: the scrubbed set carries SystemRoot and
/// everything else non-secret the parent had, so nothing a process needs
/// to merely start is lost.
pub fn apply_scrubbed_env(cmd: &mut tokio::process::Command) -> Vec<String> {
    let parent: Vec<(String, String)> = std::env::vars().collect();
    let decision = child_env_policy(&parent, &allow_list());
    cmd.env_clear();
    for (k, v) in &decision.set {
        cmd.env(k, v);
    }
    decision.removed_labels
}

/// The MCP stdio policy (O3-16): stricter than shell scrubbing because
/// an MCP server is a long-lived privileged peer, not a one-shot script.
/// The server gets base system variables, whatever `mcp.json` declares
/// in `spec.env` (user-authored, intentional), and nothing else — no
/// undeclared provider keys ride along merely because the user exported
/// them for opaline itself.
pub fn mcp_child_env(spec_env: &[(String, String)]) -> Vec<(String, String)> {
    const BASE: &[&str] = &[
        "PATH", "HOME", "USER", "TEMP", "TMP", "SystemRoot", "LANG", "SHELL",
        "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PATHEXT", "COMSPEC", "SYSTEMROOT",
        "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMDATA", "TMPDIR",
    ];
    let mut out: Vec<(String, String)> = Vec::new();
    for base in BASE {
        if let Ok(v) = std::env::var(base) {
            out.push((base.to_string(), v));
        }
    }
    // spec.env wins over base on collision — the user declared it for
    // this server specifically.
    for (k, v) in spec_env {
        out.retain(|(ek, _)| ek != k);
        out.push((k.clone(), v.clone()));
    }
    // explicit user pass-through, same channel as the shell policy
    for name in allow_list() {
        if out.iter().any(|(k, _)| k == &name) {
            continue;
        }
        if let Ok(v) = std::env::var(&name) {
            out.push((name, v));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parent(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn secrets_are_scrubbed_and_infrastructure_survives() {
        let decision = child_env_policy(
            &parent(&[
                ("PATH", "/usr/bin"),
                ("PATHEXT", ".EXE;.CMD"),
                ("KEYBOARD_LAYOUT", "US"),
                ("TOKENIZER_PATH", "/models/tok"),
                ("API_KEY_NAME", "which-key-to-use"),
                ("USER", "dev"),
                ("TEMP", "/tmp"),
                ("SystemRoot", "C:/Windows"),
                ("OPENAI_API_KEY", "sk-real"),
                ("OPALINE_API_KEY", "op-real"),
                ("FOO_API_KEY", "custom-vendor-key"),
                ("GITHUB_TOKEN", "ghp-real"),
                ("AWS_SECRET_ACCESS_KEY", "aws-real"),
                ("DATABASE_URL", "postgres://u:pw@host/db"),
                ("MY_CLIENT_SECRET", "oauth-secret"),
                ("SOME_REFRESH_TOKEN", "refresh"),
            ]),
            &[],
        );
        let names: Vec<&str> = decision.set.iter().map(|(k, _)| k.as_str()).collect();
        for survivor in ["PATH", "PATHEXT", "KEYBOARD_LAYOUT", "TOKENIZER_PATH", "API_KEY_NAME", "USER", "TEMP", "SystemRoot"] {
            assert!(names.contains(&survivor), "{survivor} must survive — it is not credential material");
        }
        for scrubbed in ["OPENAI_API_KEY", "OPALINE_API_KEY", "FOO_API_KEY", "GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY", "DATABASE_URL", "MY_CLIENT_SECRET", "SOME_REFRESH_TOKEN"] {
            assert!(!names.contains(&scrubbed), "{scrubbed} must be scrubbed");
        }
        // removed labels are names only — scanning them for any secret
        // VALUE must find nothing, or the journal becomes the leak
        let joined = decision.removed_labels.join(",");
        for value in ["sk-real", "op-real", "custom-vendor-key", "ghp-real", "aws-real", "postgres://u:pw@host/db", "oauth-secret", "refresh"] {
            assert!(!joined.contains(value), "removed labels carry no values");
        }
        assert_eq!(decision.removed_labels.len(), 8);
    }

    #[test]
    fn allow_list_returns_exact_named_keys() {
        let decision = child_env_policy(
            &parent(&[("OPENAI_API_KEY", "sk-real"), ("FOO_API_KEY", "other")]),
            &["OPENAI_API_KEY".to_string()],
        );
        let names: Vec<&str> = decision.set.iter().map(|(k, _)| k.as_str()).collect();
        assert!(names.contains(&"OPENAI_API_KEY"), "explicitly allowed passes through");
        assert!(!names.contains(&"FOO_API_KEY"), "allow is per-name, not a blanket");
    }

    #[test]
    fn malformed_entries_drop_silently() {
        let decision = child_env_policy(&parent(&[("", "x"), ("A=B", "y"), ("OK", "fine")]), &[]);
        assert_eq!(decision.set.len(), 1);
    }

    #[test]
    fn mcp_env_is_whitelist_not_inheritance() {
        unsafe { std::env::set_var("OPALINE_TEST_MCPLEAK_API_KEY", "leak-me-not") };
        let env = mcp_child_env(&[("DECLARED".into(), "yes".into())]);
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert!(!names.contains(&"OPALINE_TEST_MCPLEAK_API_KEY"), "undeclared provider keys never ride along");
        assert!(names.contains(&"DECLARED"), "spec.env passes");
        unsafe { std::env::remove_var("OPALINE_TEST_MCPLEAK_API_KEY") };
    }
}
