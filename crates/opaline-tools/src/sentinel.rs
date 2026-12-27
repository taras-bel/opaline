//! O3-16 parts 2–3 — the sentinel registry and structural masking.
//!
//! The mechanism in one paragraph: a credential the user explicitly
//! allows into the sandbox never travels as itself. The child process
//! env carries a random sentinel of the same byte length — preserving
//! Content-Length arithmetic downstream — while the real value exists
//! only inside this registry, in RAM, zeroized on drop. The egress proxy
//! (O3-15) is the only place sentinel→real substitution may happen, and
//! only toward the credential's own `inject_hosts`. TLS-blindness is not
//! a weakening of the invariant: the real secret is physically absent
//! from the sandboxed process, so the worst any tunnel can carry out is
//! the fake.
//!
//! What this module deliberately never does: log or serialize a real
//! secret, persist a registry anywhere, or treat masking as isolation —
//! masking without `sandbox=true` is forbidden by the spec because an
//! unisolated process reads the real value some other way.

use zeroize::Zeroizing;

/// User-facing shape of one credential grant (the `security.credentials`
/// config entries deserialize into this). The label is the only piece
/// that may ever appear in logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialSpec {
    /// Stable label for logs and audit — never the secret itself.
    pub name: String,
    /// Environment variable the sandboxed child reads.
    pub env: String,
    /// Optional extraction regex with exactly one capture group marking
    /// the secret span inside a composite value (the password inside a
    /// postgres URL). Absent means the whole value is the secret.
    pub extract_pattern: Option<String>,
    /// Hosts the proxy may substitute the real secret toward. Anything
    /// else carrying the sentinel is a wrong-destination 403.
    pub inject_hosts: Vec<String>,
    /// mask (default): sentinel in the sandbox, substitution at the
    /// proxy. deny: the variable never exists inside. allow: pass the
    /// real value — the user's explicit downgrade, rendered honestly.
    pub mode: CredentialMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialMode {
    Mask,
    Deny,
    Allow,
}

/// One live credential inside the registry. `real_secret` never leaves
/// the proxy substitution path; there is deliberately no accessor beyond
/// the crate-visible one the proxy uses.
pub struct SentinelEntry {
    pub label: String,
    pub sentinel: String,
    pub(crate) real_secret: Zeroizing<String>,
    pub inject_hosts: Vec<String>,
}

/// RAM-only registry, one per sandboxed execution. Drop zeroizes the
/// secrets through Zeroizing; the sentinels themselves are not secret —
/// they are literally what the attacker already sees.
pub struct SentinelRegistry {
    entries: Vec<SentinelEntry>,
}

impl SentinelRegistry {
    pub fn new() -> Self {
        SentinelRegistry { entries: Vec::new() }
    }

    pub fn entries(&self) -> &[SentinelEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn push(&mut self, entry: SentinelEntry) {
        self.entries.push(entry);
    }
}

impl Default for SentinelRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// The sentinel alphabet: hex for the random core, `[a-z0-9_-]` for
/// length padding — URL- and form-safe so the sentinel survives any
/// encoding context the real credential would have survived.
const PAD_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_-";
const BASE_PREFIX: &str = "opaline_fake_";

/// Mint a sentinel of exactly `real_len` bytes when the secret is at
/// least base-shaped; shorter secrets still get the full 128-bit base —
/// truncation below it would both weaken the recognizable shape and risk
/// false-positive collisions when scanning ordinary bodies. The length
/// consequence is honest: substitution of a same-length pair leaves
/// Content-Length untouched, and the proxy rewrites Content-Length in
/// the short-secret case — framing correctness is the proxy's explicit
/// job, never a padding accident.
pub fn mint_sentinel(real_len: usize) -> String {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).expect("system RNG unavailable — refusing to mint weak sentinels");
    let mut sentinel = String::with_capacity(real_len.max(BASE_PREFIX.len() + 32));
    sentinel.push_str(BASE_PREFIX);
    for byte in raw {
        sentinel.push_str(&format!("{byte:02x}"));
    }
    if real_len > sentinel.len() {
        let need = real_len - sentinel.len();
        let mut pad_bytes = vec![0u8; need];
        getrandom::fill(&mut pad_bytes).expect("system RNG unavailable");
        for b in pad_bytes {
            sentinel.push(PAD_ALPHABET[(b as usize) % PAD_ALPHABET.len()] as char);
        }
    }
    sentinel
}

/// The result of masking one credential value.
pub enum MaskOutcome {
    /// `masked_value` goes into the child env; the registry gains the
    /// real secret with its inject hosts.
    Masked { masked_value: String },
    /// Fail-closed degradation: the extract pattern did not match, so
    /// the variable is UNSET rather than passed through. The real value
    /// never survives this path — that is the entire point.
    Degraded,
}

/// Apply the mask decision for one credential. Errors and degradations
/// are distinguished: a malformed user-side regex is a configuration
/// error worth a loud failure; a pattern that compiles but does not
/// match is degradation to unset.
pub fn apply_mask(
    registry: &mut SentinelRegistry,
    spec: &CredentialSpec,
    real_value: &str,
) -> Result<MaskOutcome, String> {
    let (secret_span, composite) = match &spec.extract_pattern {
        None => (real_value.to_string(), false),
        Some(pattern) => {
            let re = regex::Regex::new(pattern)
                .map_err(|e| format!("credential {} extract_pattern does not compile: {e}", spec.name))?;
            let Some(caps) = re.captures(real_value) else {
                return Ok(MaskOutcome::Degraded);
            };
            let Some(m) = caps.get(1) else {
                return Err(format!(
                    "credential {} extract_pattern has no capture group 1 — the secret span must be explicit",
                    spec.name
                ));
            };
            (m.as_str().to_string(), true)
        }
    };
    let sentinel = mint_sentinel(secret_span.len());
    let masked_value = if composite {
        real_value.replacen(&secret_span, &sentinel, 1)
    } else {
        sentinel.clone()
    };
    registry.push(SentinelEntry {
        label: spec.name.clone(),
        sentinel,
        real_secret: Zeroizing::new(secret_span),
        inject_hosts: spec.inject_hosts.clone(),
    });
    Ok(MaskOutcome::Masked { masked_value })
}

// ---------- user configuration ----------

fn config_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("OPALINE_CONFIG_DIR") {
        return std::path::PathBuf::from(dir);
    }
    crate::sandbox_policy::home().join(".opaline")
}

/// Read mirror of `security.credentials` in `config.json` — same
/// layering argument as the sandbox-policy mirror: tools enforce without
/// depending on the core config loader. The object is keyed by env var
/// name; a corrupt section fails closed to EMPTY (everything stays
/// scrubbed), never to exposure.
pub fn user_credential_specs() -> Vec<CredentialSpec> {
    let Ok(text) = std::fs::read_to_string(config_dir().join("config.json")) else { return Vec::new() };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let Some(creds) = root.get("security").and_then(|s| s.get("credentials")).and_then(|c| c.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (env, spec) in creds {
        let mode = match spec.get("mode").and_then(|m| m.as_str()) {
            // mask is NOT the absent-mode default on purpose: a half-
            // written entry degrades to deny, which is the scrubbed
            // behavior the user already had — never to exposure and
            // never to a substitution they did not ask for.
            Some("mask") => CredentialMode::Mask,
            Some("allow") => CredentialMode::Allow,
            _ => CredentialMode::Deny,
        };
        let inject_hosts = spec
            .get("inject_hosts")
            .and_then(|h| h.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|h| h.as_str())
                    .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
                    .filter(|h| !h.is_empty() && !h.contains('/') && !h.contains(':'))
                    .collect()
            })
            .unwrap_or_default();
        let extract_pattern = spec.get("extract_pattern").and_then(|p| p.as_str()).map(str::to_string);
        out.push(CredentialSpec {
            name: env.clone(),
            env: env.clone(),
            extract_pattern,
            inject_hosts,
            mode,
        });
    }
    out
}

/// The masking decision for one execution, computed once. `masked_env`
/// carries sentinel values for the child; `allow_env` carries real
/// values the user explicitly downgraded to passthrough — rendered
/// honestly in diagnostics either way.
pub struct MaskingPlan {
    pub registry: SentinelRegistry,
    pub masked_env: Vec<(String, String)>,
    pub allow_env: Vec<(String, String)>,
    pub diagnostics: Vec<String>,
}

/// Build the plan. `substitution_possible` is the backend/egress truth
/// the caller computed — a sentinel with no substitution path is a
/// useless env var, so the credential degrades to absent instead.
/// Host execution never reaches this function with masking intent:
/// the caller gates on `sandbox=true` first, because masking without
/// isolation is forbidden by the spec outright.
pub fn plan_masking(substitution_possible: bool) -> MaskingPlan {
    plan_masking_with(&user_credential_specs(), substitution_possible)
}

/// The pure core, specs injected — unit tests exercise the matrix
/// without touching the config file or holding env locks.
pub fn plan_masking_with(specs: &[CredentialSpec], substitution_possible: bool) -> MaskingPlan {
    let mut plan = MaskingPlan {
        registry: SentinelRegistry::new(),
        masked_env: Vec::new(),
        allow_env: Vec::new(),
        diagnostics: Vec::new(),
    };
    for spec in specs {
        let Ok(real) = std::env::var(&spec.env) else { continue };
        match spec.mode {
            CredentialMode::Deny => {}
            CredentialMode::Allow => {
                plan.diagnostics.push(format!(
                    "credential {} passed through in cleartext by explicit user downgrade",
                    spec.name
                ));
                plan.allow_env.push((spec.env.clone(), real));
            }
            CredentialMode::Mask => {
                if !substitution_possible {
                    plan.diagnostics.push(format!(
                        "credential {} degraded to unset (no substitution path in this backend/egress posture)",
                        spec.name
                    ));
                    continue;
                }
                match apply_mask(&mut plan.registry, &spec, &real) {
                    Ok(MaskOutcome::Masked { masked_value }) => {
                        plan.masked_env.push((spec.env.clone(), masked_value));
                    }
                    Ok(MaskOutcome::Degraded) => {
                        plan.diagnostics.push(format!(
                            "credential {} degraded to unset (pattern mismatch)",
                            spec.name
                        ));
                    }
                    Err(error) => {
                        plan.diagnostics.push(error);
                    }
                }
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, extract: Option<&str>) -> CredentialSpec {
        CredentialSpec {
            name: name.into(),
            env: "TEST_CRED".into(),
            extract_pattern: extract.map(str::to_string),
            inject_hosts: vec!["api.example.com".into()],
            mode: CredentialMode::Mask,
        }
    }

    #[test]
    fn sentinels_are_distinct_and_carry_no_secret_substring() {
        let real = "sk-test-REAL-987654321";
        let a = mint_sentinel(real.len());
        let b = mint_sentinel(real.len());
        assert_ne!(a, b, "two mints must differ — 128 bits make collision a non-event");
        assert!(a.starts_with("opaline_fake_"), "the shape is recognizable: {a}");
        assert!(!a.contains("sk-test") && !a.contains("REAL") && !a.contains("987654321"), "no secret substring leaks into the sentinel");
    }

    #[test]
    fn sentinel_byte_length_matches_the_real_value() {
        // An 80-byte secret yields an exactly-80-byte sentinel: Content-
        // Length arithmetic downstream must not shift — that is the whole
        // reason the padding exists.
        let s = mint_sentinel(80);
        assert_eq!(s.len(), 80, "byte length preserved, got {}", s.len());
        let short = mint_sentinel(10);
        assert_eq!(short.len(), 45, "short secrets still get the full-strength base (13+32): {}", short.len());
    }

    #[test]
    fn extract_masks_only_the_secret_span_in_a_composite_url() {
        let mut registry = SentinelRegistry::new();
        let spec = spec("pg", Some("postgres://([^:]+):([^@]+)@"));
        // Capture group 1 is the USER here — wrong shape on purpose? No:
        // the test pattern targets the password as group 1 below.
        let spec = CredentialSpec { extract_pattern: Some("postgres://user:([^@]+)@".into()), ..spec };
        let real = "postgres://user:realpw@127.0.0.1:5432/db";
        let outcome = apply_mask(&mut registry, &spec, real).unwrap();
        let MaskOutcome::Masked { masked_value } = outcome else {
            panic!("expected masking, got degradation");
        };
        assert!(!masked_value.contains("realpw"), "the password span is gone: {masked_value}");
        assert!(masked_value.starts_with("postgres://user:opaline_fake_"), "URL structure survives: {masked_value}");
        assert!(masked_value.contains("@127.0.0.1:5432/db"), "the rest of the URL is untouched: {masked_value}");
        // The URL stays parseable — the structural point of span masking.
        assert!(url::Url::parse(&masked_value).is_ok(), "masked composite must stay syntactically valid");
        let entry = &registry.entries()[0];
        assert_eq!(entry.real_secret.as_str(), "realpw", "the registry holds exactly the extracted span");
        assert!(entry.sentinel.len() >= 45, "short spans still mint the full base — substitution corrects framing at the proxy");
    }

    #[test]
    fn pattern_mismatch_degrades_to_unset_never_passthrough() {
        let mut registry = SentinelRegistry::new();
        let spec = CredentialSpec {
            extract_pattern: Some("postgres://user:([^@]+)@".into()),
            ..spec("pg", None)
        };
        // The value does not match the pattern at all — fail-closed.
        let outcome = apply_mask(&mut registry, &spec, "mysql://other-shape entirely").unwrap();
        assert!(matches!(outcome, MaskOutcome::Degraded), "mismatch must degrade");
        assert!(registry.entries().is_empty(), "a degraded credential never enters the registry");
    }

    #[test]
    fn whole_token_masking_replaces_everything() {
        let mut registry = SentinelRegistry::new();
        let outcome = apply_mask(&mut registry, &spec("tok", None), "sk-live-secretvalue").unwrap();
        let MaskOutcome::Masked { masked_value } = outcome else {
            panic!("expected masking");
        };
        assert_eq!(masked_value.len(), 45.max("sk-live-secretvalue".len()), "length rule: exact when longer than base, floored otherwise");
        assert!(!masked_value.contains("live"), "nothing of the real token survives");
        assert_eq!(registry.entries()[0].real_secret.as_str(), "sk-live-secretvalue");
    }

    #[test]
    fn uncompilable_pattern_is_a_config_error_not_a_degradation() {
        let mut registry = SentinelRegistry::new();
        let spec = CredentialSpec { extract_pattern: Some("([unclosed".into()), ..spec("bad", None) };
        assert!(apply_mask(&mut registry, &spec, "anything").is_err(), "a broken regex is the user's config bug — loud, not silent");
    }

    // ---------- plan matrix ----------

    fn matrix_spec(env: &str, mode: CredentialMode) -> CredentialSpec {
        CredentialSpec {
            name: env.into(),
            env: env.into(),
            extract_pattern: None,
            inject_hosts: vec!["api.example.com".into()],
            mode,
        }
    }

    #[test]
    fn mask_without_a_substitution_path_degrades_to_unset() {
        // The unique env name keeps parallel tests isolated.
        let env = "OPALINE_TMASK_DEGRADE_X7Z";
        unsafe { std::env::set_var(env, "sk-test-REAL-degrade") };
        let plan = plan_masking_with(&[matrix_spec(env, CredentialMode::Mask)], false);
        assert!(plan.masked_env.is_empty(), "no useless sentinel is ever shipped");
        assert!(plan.registry.is_empty(), "nothing enters the registry either");
        assert!(
            plan.diagnostics.iter().any(|d| d.contains(env) && d.contains("degraded to unset (no substitution path")),
            "the diagnostic names the credential and the reason: {:?}",
            plan.diagnostics
        );
        unsafe { std::env::remove_var(env) };
    }

    #[test]
    fn mask_with_substitution_ships_sentinel_never_secret() {
        let env = "OPALINE_TMASK_ACTIVE_X7Z";
        let real = "sk-test-REAL-987654321";
        unsafe { std::env::set_var(env, real) };
        let plan = plan_masking_with(&[matrix_spec(env, CredentialMode::Mask)], true);
        assert_eq!(plan.masked_env.len(), 1);
        let (name, value) = &plan.masked_env[0];
        assert_eq!(name, env);
        assert!(value.starts_with("opaline_fake_"), "the child-visible value is the sentinel");
        assert!(!value.contains("sk-test") && !value.contains(real), "no secret substring in the child env value");
        assert_eq!(plan.registry.entries().len(), 1, "the registry holds the substitution material");
        assert_eq!(plan.registry.entries()[0].inject_hosts, vec!["api.example.com"], "inject hosts ride along");
        unsafe { std::env::remove_var(env) };
    }

    #[test]
    fn deny_mode_never_ships_anything_and_allow_is_a_loud_downgrade() {
        let env_deny = "OPALINE_TMASK_DENY_X7Z";
        let env_allow = "OPALINE_TMASK_ALLOW_X7Z";
        unsafe {
            std::env::set_var(env_deny, "sk-test-deny");
            std::env::set_var(env_allow, "sk-test-allow");
        }
        let plan = plan_masking_with(
            &[matrix_spec(env_deny, CredentialMode::Deny), matrix_spec(env_allow, CredentialMode::Allow)],
            true,
        );
        assert!(plan.masked_env.is_empty(), "deny masks nothing");
        assert_eq!(plan.allow_env.len(), 1, "allow passes the real value — the user's explicit downgrade");
        assert_eq!(plan.allow_env[0].1, "sk-test-allow");
        assert!(
            plan.diagnostics.iter().any(|d| d.contains("explicit user downgrade")),
            "the downgrade is loud in diagnostics: {:?}",
            plan.diagnostics
        );
        unsafe {
            std::env::remove_var(env_deny);
            std::env::remove_var(env_allow);
        }
    }

    #[test]
    fn absent_env_var_is_a_non_event() {
        let plan = plan_masking_with(&[matrix_spec("OPALINE_TMASK_NOPE_X7Z", CredentialMode::Mask)], true);
        assert!(plan.masked_env.is_empty() && plan.diagnostics.is_empty(), "a credential the parent does not have is simply nothing");
    }
}
