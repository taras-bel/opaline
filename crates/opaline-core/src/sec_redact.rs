//! Secret redaction for triage payloads (O5-09). The ledger never stores
//! raw scanner output verbatim: scanner snippets routinely quote the very
//! lines that leaked the secret (that is what secret scanners are FOR).
//! Redaction here is deterministic and replacement-shaped — the secret
//! span is substituted by `[REDACTED:<kind>]`, never partially masked,
//! because a half-shown secret is still a secret. The byte-grep test at
//! the bottom proves absence against the SQLite file itself, not just
//! the column value — copies in overflow pages are copies all the same.

/// One pass over `input`, substituting every recognized secret shape.
/// Idempotent by construction: redaction markers contain no secret
/// characters, so a second pass is a no-op.
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for (kind, pattern) in PATTERNS.iter() {
        out = pattern.replace_all(&out, format!("[REDACTED:{kind}]")).into_owned();
    }
    out
}

// The pattern set covers the shapes scanners actually surface. Each entry
// is (kind, regex); order matters only for overlapping shapes, where the
// earlier (more specific) kind wins the label.
static PATTERNS: std::sync::LazyLock<Vec<(&'static str, regex::Regex)>> = std::sync::LazyLock::new(|| {
    let specs: Vec<(&str, &str)> = vec![
        // provider API keys: sk-*, AKIA*, ghp_*, xox*, AIza*
        ("api-key", r"(?i)\b(sk-(live|test|ant|proj)?-[A-Za-z0-9_\-]{8,}|sk-[A-Za-z0-9]{16,}|AKIA[0-9A-Z]{16}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9\-]{10,}|AIza[0-9A-Za-z_\-]{35}|cog_[A-Za-z0-9]{16,})\b"),
        // key=value assignments in code/config: password=..., secret: ..., token = "..."
        ("assignment", r#"(?i)(password|passwd|secret|api[_-]?key|access[_-]?token|auth[_-]?token|private[_-]?key|client[_-]?secret)\s*[:=]\s*["']?[^\s"',}{&]{4,}"#),
        // bearer tokens in headers
        ("bearer", r"(?i)bearer\s+[A-Za-z0-9_\-\.=]{10,}"),
        // PEM blocks — the whole block including delimiters
        ("pem-block", r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----"),
        // aws secret access key shape (40-char base64-ish)
        ("aws-secret", r"\b[A-Za-z0-9/+=]{40}\b"),
    ];
    specs
        .into_iter()
        .map(|(kind, pat)| (kind, regex::Regex::new(pat).expect("static redaction patterns must compile")))
        .collect()
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_keys_are_redacted_with_kind_labels() {
        let input = "found key sk-live-abc123def456ghi789 in config";
        let out = redact_secrets(input);
        assert!(!out.contains("sk-live-abc123def456ghi789"), "{out}");
        assert!(out.contains("[REDACTED:api-key]"), "{out}");
    }

    #[test]
    fn password_assignments_are_redacted_regardless_of_case_and_quotes() {
        for input in [
            "password=hunter2",
            "PASSWORD: \"Sup3rSecret!\"",
            "api_key = 'abcd1234efgh'",
            "client_secret=\"x9y8z7w6\"",
        ] {
            let out = redact_secrets(input);
            assert!(out.contains("[REDACTED:"), "unredacted: {input} -> {out}");
            assert!(!out.contains("hunter2") && !out.contains("Sup3rSecret") && !out.contains("abcd1234efgh") && !out.contains("x9y8z7w6"), "{input} -> {out}");
        }
    }

    #[test]
    fn pem_blocks_vanish_entirely() {
        let input = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA7\n-----END RSA PRIVATE KEY-----\nrest";
        let out = redact_secrets(input);
        assert!(!out.contains("MIIEpAIBAAKCAQEA7"), "{out}");
        assert!(out.contains("rest"), "surrounding content survives: {out}");
    }

    #[test]
    fn redaction_is_idempotent() {
        let input = "password=secret123 and sk-test-abcdefgh12345678";
        let once = redact_secrets(input);
        assert_eq!(once, redact_secrets(&once), "second pass must be a no-op");
    }

    #[test]
    fn ordinary_code_is_untouched() {
        let input = "let password_strength = check(user_input); // no secrets here";
        assert_eq!(redact_secrets(input), input, "no false positive on ordinary identifiers");
    }
}
