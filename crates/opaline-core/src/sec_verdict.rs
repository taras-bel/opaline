//! Verifier verdict parsing and prompt construction (O5-09): the wire
//! shapes of the adversarial verification step. The prompt gives the
//! verifier ONLY the hypothesis locator and the quoted code — never the
//! finder's rationale, never sibling votes — and the parser degrades
//! broken JSON into `uncertain` with the parse-error flag, never into
//! exploitable. Both are pure and table-tested.

use crate::sec_triage::Verdict;

/// One parsed verifier reply.
#[derive(Debug, Clone)]
pub struct VerdictReply {
    pub verdict: Verdict,
    pub evidence_refs: Vec<String>,
    pub disproof_attempts: Vec<String>,
    pub threat_model_conflict: Option<String>,
    pub confidence_note: String,
    /// True when the JSON was broken — the verdict is forced Uncertain
    /// and the raw text (truncated) rides raw_excerpt for the report
    /// appendix. A malfunctioning verifier never launders a finding.
    pub parse_error: bool,
    pub raw_excerpt: String,
}

/// Parse the verifier's structured reply. Schema-validated: the verdict
/// field must be one of the three literals, everything else degrades.
pub fn parse_verdict_reply(raw: &str) -> VerdictReply {
    let excerpt: String = raw.chars().take(2048).collect();
    // the model may wrap the JSON in prose or fences — find the object
    let json_str = extract_json_object(raw);
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(json_str.as_deref().unwrap_or(raw));
    let value = match parsed {
        Ok(v) => v,
        Err(_) => {
            return VerdictReply {
                verdict: Verdict::Uncertain,
                evidence_refs: vec![],
                disproof_attempts: vec![],
                threat_model_conflict: None,
                confidence_note: String::new(),
                parse_error: true,
                raw_excerpt: excerpt,
            }
        }
    };
    let verdict = match value.get("verdict").and_then(|v| v.as_str()) {
        Some("exploitable") => Verdict::Exploitable,
        Some("false_positive") => Verdict::FalsePositive,
        // "uncertain", missing, or anything unrecognized — uncertain is
        // the fail-closed reading, never a silent exploit pass
        _ => Verdict::Uncertain,
    };
    let parse_error = !matches!(value.get("verdict").and_then(|v| v.as_str()), Some("exploitable" | "false_positive" | "uncertain"));
    let strings = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|i| i.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };
    VerdictReply {
        verdict,
        evidence_refs: strings("evidence_refs"),
        disproof_attempts: strings("disproof_attempts"),
        threat_model_conflict: value
            .get("threat_model_conflict")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        confidence_note: value.get("confidence_note").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        parse_error,
        raw_excerpt: excerpt,
    }
}

/// Extract the first balanced {...} object from prose-wrapped output.
pub fn extract_json_object(raw: &str) -> Option<String> {
    let start = raw.find('{')?;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    for (i, c) in raw.char_indices().skip_while(|(i, _)| *i < start) {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' if in_string => escape = true,
            '"' => in_string = !in_string,
            '{' if !in_string => depth += 1,
            '}' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return Some(raw[start..=i].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// The verifier prompt. Per the spec the verifier sees ONLY:
/// (1) the hypothesis text + path:line locator + the quoted problem lines
/// (2) the threat-model trust section + fp_rules when present
/// It must NEVER see the finder agent's reasoning, its "why this is
/// definitely a bug", or other votes on the same finding — independence
/// is the entire value of the vote.
pub fn build_verifier_prompt(
    hypothesis_redacted: &str,
    path: &str,
    line: u32,
    quoted_lines: &str,
    threat_model_trust_section: Option<&str>,
    fp_rules: Option<&str>,
) -> String {
    let mut p = String::new();
    p.push_str(
        "You are an ADVERSARIAL security verifier. Your job is to DISPROVE the finding below, not confirm it.\n\
         Assume it is false until you find code that refutes falsity. Hunt specifically for:\n\
         - upstream validation before the sink\n\
         - authorization or role checks on the path\n\
         - type or contract constraints of the function that make the input safe\n\
         - unreachability of the path from any real entry point\n\
         - compensating checks elsewhere in the call chain\n\n\
         HARD RULES — enforced by your toolset, not by goodwill: you have read-only file tools. \
         No shell, no running the target code, no dependency installation, no network requests.\n\n\
         THE FINDING UNDER EXAMINATION:\n",
    );
    p.push_str(&format!("Location: {path}:{line}\n"));
    p.push_str(&format!("Claim: {hypothesis_redacted}\n\n"));
    p.push_str(&format!("Quoted problem lines (verify them against the real file — they may be stale):\n```\n{quoted_lines}\n```\n\n"));
    if let Some(tm) = threat_model_trust_section {
        p.push_str(&format!("TRUST CONTEXT from the project THREAT_MODEL.md — inputs described here as trusted are NOT attacker-controlled:\n{tm}\n\n"));
    }
    if let Some(fp) = fp_rules {
        p.push_str(&format!("PROJECT FALSE-POSITIVE RULES — findings matching these are excluded by owner decision:\n{fp}\n\n"));
    }
    p.push_str(
        "Reply with EXACTLY one JSON object, no prose around it:\n\
         {\"verdict\": \"exploitable\" | \"false_positive\" | \"uncertain\",\n\
         \x20\"evidence_refs\": [\"path:line\", ...],\n\
         \x20\"disproof_attempts\": [\"what you tried to disprove and what you found\", ...],\n\
         \x20\"threat_model_conflict\": null or \"why the input is trusted per the threat model\",\n\
         \x20\"confidence_note\": \"one sentence\"}\n\
         Set threat_model_conflict when the bug technically exists BUT the input is explicitly trusted — \
         that is a different outcome from false_positive and must not be blended with it.",
    );
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_json_never_counts_as_exploitable() {
        for broken in [
            "not json at all",
            "{\"verdict\":",
            "",
            "{\"verdict\": \"definitely exploitable trust me\"}",
            "I think this is exploitable! Here's why...",
        ] {
            let reply = parse_verdict_reply(broken);
            assert_ne!(reply.verdict, Verdict::Exploitable, "broken input '{broken}' must never confirm");
            assert!(reply.parse_error, "the degradation is flagged: '{broken}'");
            assert!(reply.raw_excerpt.len() <= 2048, "the raw excerpt is bounded");
        }
    }

    #[test]
    fn valid_verdicts_parse_with_their_parts() {
        let good = r#"{"verdict": "false_positive", "evidence_refs": ["src/a.rs:12"], "disproof_attempts": ["tried x"], "threat_model_conflict": null, "confidence_note": "validated upstream"}"#;
        let reply = parse_verdict_reply(good);
        assert_eq!(reply.verdict, Verdict::FalsePositive);
        assert!(!reply.parse_error);
        assert_eq!(reply.evidence_refs, vec!["src/a.rs:12"]);

        // prose-wrapped JSON still parses — models rarely stay bare
        let wrapped = format!("Let me analyze...\n\n{good}\n\nThat concludes my review.");
        let reply = parse_verdict_reply(&wrapped);
        assert_eq!(reply.verdict, Verdict::FalsePositive, "extraction finds the object inside prose");
    }

    #[test]
    fn unrecognized_verdict_strings_degrade_closed() {
        let reply = parse_verdict_reply(r#"{"verdict": "probably_fine"}"#);
        assert_eq!(reply.verdict, Verdict::Uncertain);
        assert!(reply.parse_error);
    }

    #[test]
    fn prompt_carries_only_what_independence_allows() {
        let p = build_verifier_prompt(
            "sql injection in query builder",
            "src/db.rs",
            42,
            "let q = format!(\"SELECT {}\", input);",
            Some("admin config is trusted"),
            Some("fp-1: raw sql in migrations is fine"),
        );
        assert!(p.contains("src/db.rs:42"), "locator present");
        assert!(p.contains("DISPROVE"), "adversarial frame present");
        assert!(p.contains("admin config is trusted"), "trust section rides");
        assert!(p.contains("fp-1"), "fp rules ride");
        // and critically — nothing of the finder's process leaks in:
        // the prompt builder's signature has NO parameter for finder
        // rationale or sibling votes, so leaking them is unrepresentable
    }
}
