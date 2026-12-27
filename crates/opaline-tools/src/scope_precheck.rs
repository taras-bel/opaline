//! Static pre-check of directly-addressed targets in shell commands (O3-14).
//!
//! This is the EARLY REFUSAL layer, not the enforcement boundary: kern's
//! filtering proxy mediates the actual traffic, and this module exists so
//! an out-of-scope command dies before launch with a readable reason. Its
//! documented blind spot is addresses computed at runtime or hidden inside
//! scripts — the spec is explicit that only the socket-level proxy is the
//! real mechanism.
//!
//! Canonicalization is the security content here: inet_aton weird forms
//! (`2130706433`, `0x7f000001`, `0177.0.0.1`), URL userinfo, trailing-dot
//! FQDNs and bracketed IPv6 all normalize before the scope comparison, or
//! the pre-check would be theatre against trivial encodings.

use crate::sandbox_policy::{parse_egress_target, EgressTarget};
use crate::security_scope::ActiveScope;

pub enum PreCheck {
    Clean,
    /// Human-readable refusal reason. Never contains secrets — just the
    /// normalized target and why it is outside the engagement.
    Violation(String),
}

/// Network-directed tools whose arguments get full paranoid parsing.
/// A bare number is a legitimate echo argument but a perfectly good
/// inet_aton-encoded target for these — the precision/recall balance
/// lives in this distinction.
const NETWORK_TOOLS: &[&str] = &[
    "curl", "wget", "nc", "ncat", "netcat", "nmap", "ping", "ping6", "dig", "host", "nslookup", "ssh", "scp", "sftp",
    "telnet", "openssl", "nuclei", "nikto", "sqlmap", "hydra", "masscan", "zmap", "hping3", "traceroute", "mtr",
];

/// inet_aton normalization: 1–4 numeric parts, each decimal, octal
/// (leading 0) or hex (0x). Fewer than four parts means the last part
/// fills the remaining bytes — `2130706433`, `127.1` and `0177.0.0.1`
/// all name 127.0.0.1 and the pre-check must see through every one.
pub fn inet_aton_normalize(s: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let parse_part = |part: &str| -> Option<u64> {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            if hex.is_empty() {
                return None;
            }
            u64::from_str_radix(hex, 16).ok()
        } else if part.len() > 1 && part.starts_with('0') {
            u64::from_str_radix(&part[1..], 8).ok()
        } else {
            part.parse::<u64>().ok()
        }
    };
    let mut values = Vec::new();
    for part in &parts {
        values.push(parse_part(part)?);
    }
    let bytes = match values.len() {
        1 => {
            let v = values[0];
            if v > u32::MAX as u64 {
                return None;
            }
            [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8]
        }
        2 => {
            if values[0] > 0xff || values[1] > 0xff_ffff {
                return None;
            }
            [values[0] as u8, (values[1] >> 16) as u8, (values[1] >> 8) as u8, values[1] as u8]
        }
        3 => {
            if values[0] > 0xff || values[1] > 0xff || values[2] > 0xff_ff {
                return None;
            }
            [values[0] as u8, values[1] as u8, (values[2] >> 8) as u8, values[2] as u8]
        }
        4 => {
            if values.iter().any(|v| *v > 0xff) {
                return None;
            }
            [values[0] as u8, values[1] as u8, values[2] as u8, values[3] as u8]
        }
        _ => return None,
    };
    Some(std::net::Ipv4Addr::from(bytes))
}

struct Addressed {
    target: EgressTarget,
    port: Option<u16>,
    /// What the token looked like before normalization — for the refusal
    /// message, so the human sees the obfuscation next to its meaning.
    surface: String,
}

/// Strip userinfo the way the consumer would: the real host is what
/// follows the LAST '@'. `user@host` and `user:pw@host` both yield host.
fn strip_userinfo(token: &str) -> &str {
    token.rsplit('@').next().unwrap_or(token)
}

fn parse_bare_target(token: &str) -> Option<(String, Option<u16>)> {
    let token = strip_userinfo(token);
    // Bracketed IPv6, optionally with a port: [::1]:8080 / [::1]
    if token.starts_with('[') {
        let rest = &token[1..];
        let end = rest.find(']')?;
        let v6 = rest[..end].parse::<std::net::Ipv6Addr>().ok()?;
        let after = &rest[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            Some(p.parse::<u16>().ok()?)
        } else if after.is_empty() {
            None
        } else {
            return None;
        };
        return Some((v6.to_string(), port));
    }
    // Path fragments never belong to the host part: scp's host:/path and
    // bare host:port/path both resolve to the host before them.
    let token = token.split('/').next().unwrap_or(token);
    // host:port — the port must be all digits, or scp's host:path syntax
    // and bare colons in text would false-positive.
    let (host, port) = match token.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            (h, Some(p.parse::<u16>().ok()?))
        }
        Some((h, _)) if !h.contains(':') => (h, None),
        _ => (token, None),
    };
    if host.is_empty() {
        return None;
    }
    Some((host.trim_end_matches('.').to_ascii_lowercase(), port))
}

fn classify_host(host: &str, port: Option<u16>, surface: &str, paranoid: bool, certain_host: bool) -> Option<Addressed> {
    // Canonical IPv4 / IPv6 parse first.
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Some(Addressed { target: EgressTarget::Network(ipnet::IpNet::from(ip)), port, surface: surface.to_string() });
    }
    // inet_aton weird forms — only in paranoid mode (network-tool args),
    // or innocent numbers in text become false positives.
    if paranoid && host.chars().all(|c| c.is_ascii_digit() || c == '.' || c == 'x' || c == 'X' || c.is_ascii_hexdigit()) {
        if let Some(v4) = inet_aton_normalize(host) {
            return Some(Addressed { target: EgressTarget::Network(ipnet::IpNet::from(std::net::IpAddr::V4(v4))), port, surface: surface.to_string() });
        }
    }
    // Domain-shaped tokens. In paranoid contexts (network-tool arguments,
    // URL hosts) any validator-accepted name counts — single-label intranet
    // names are real targets there. Elsewhere require the shape of a public
    // name (a dot and a letter) so ordinary filenames in text commands do
    // not false-positive.
    if let Ok(EgressTarget::Domain(domain)) = parse_egress_target(host) {
        let plausible = certain_host
            || host == "localhost"
            || (host.contains('.') && host.chars().any(|c| c.is_ascii_alphabetic()));
        if plausible {
            return Some(Addressed { target: EgressTarget::Domain(domain), port, surface: surface.to_string() });
        }
    }
    None
}

fn extract_from_token(token: &str, paranoid: bool) -> Option<Addressed> {
    let token = token.trim_matches(|c| c == '"' || c == '\'');
    if token.is_empty() || token.starts_with('-') {
        return None;
    }
    // Explicit scheme URLs parse through the real url crate — userinfo,
    // trailing dots, case and default ports are its correctness, not ours.
    if let Some(scheme_pos) = token.find("://") {
        if scheme_pos > 0 && token[..scheme_pos].chars().all(|c| c.is_ascii_alphabetic()) {
            if let Ok(url) = url::Url::parse(token) {
                // host_str is the SERIALIZED form: IPv6 keeps its brackets
                // (`[::1]`), which neither IpAddr nor the domain validator
                // accepts — strip them before canonicalization.
                let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
                let port = url.port_or_known_default();
                // The url crate already resolved userinfo and brackets;
                // still run weird-form canonicalization for numeric hosts
                // it accepted literally.
                return classify_host(&host, port, token, true, true);
            }
        }
    }
    // Bare tokens are checked only in network-tool argument position.
    // A dotted string anywhere else is far more often a filename or a
    // version than an address (`echo plain.txt`, `echo 1.2.3.4` as a version
    // string), and the spec's own honesty boundary applies: addresses hidden
    // inside scripts are the proxy's problem, not this layer's. Scheme URLs
    // above are unambiguous network targets and are checked everywhere.
    if !paranoid {
        return None;
    }
    let (host, port) = parse_bare_target(token)?;
    classify_host(&host, port, token, paranoid, false)
}

/// Inspect a shell command string for directly-addressed targets and
/// refuse when any of them is outside the engagement. Tokenization is a
/// documented approximation — the enforcement boundary is kern's proxy;
/// this layer exists for early, readable refusal.
pub fn scope_static_precheck(command: &str, scope: &ActiveScope) -> PreCheck {
    let mut tokens = command.split_whitespace().peekable();
    let mut paranoid = false;
    let mut first = true;
    // netcat-style tools take the port as a SEPARATE positional argument.
    // Track the most recent target so a bare numeric token in a network
    // command is checked as that target's port rather than mistaken for a
    // single-number inet_aton host.
    let mut last_target: Option<EgressTarget> = None;
    while let Some(token) = tokens.next() {
        if first {
            first = false;
            let program = token.rsplit(['/', '\\']).next().unwrap_or(token);
            paranoid = NETWORK_TOOLS.contains(&program);
            last_target = None;
            // The program token itself is never a target.
            continue;
        }
        // Shell operators end the argument region of this simple parser;
        // the next command restarts program-position logic.
        if matches!(token, "|" | "&&" | "||" | ";" | "&") || token.ends_with(';') {
            first = true;
            continue;
        }
        let clean_token = token.trim_matches(|c| c == '"' || c == '\'');
        if paranoid {
            if let Ok(port) = clean_token.parse::<u16>() {
                if clean_token.chars().all(|c| c.is_ascii_digit()) {
                    if let Some(target) = &last_target {
                        if !scope.port_allowed(target, port) {
                            return PreCheck::Violation(format!(
                                "port {port} on {} is outside security scope '{}'",
                                target.render(),
                                scope.scope_id
                            ));
                        }
                        continue;
                    }
                    // No target seen yet: a small bare number is far more
                    // likely a port/version than a single-number inet_aton
                    // host, which would render as the nonsensical 0.0.x.x.
                    continue;
                }
            }
        }
        let Some(addressed) = extract_from_token(token, paranoid) else {
            continue;
        };
        if !scope.covers(&addressed.target) {
            return PreCheck::Violation(format!(
                "{} (normalized {}) is outside security scope '{}'",
                addressed.surface,
                addressed.target.render(),
                scope.scope_id
            ));
        }
        if let Some(port) = addressed.port {
            if !scope.port_allowed(&addressed.target, port) {
                return PreCheck::Violation(format!(
                    "port {port} on {} is outside security scope '{}'",
                    addressed.target.render(),
                    scope.scope_id
                ));
            }
        }
        last_target = Some(addressed.target);
    }
    PreCheck::Clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inet_aton_weird_forms_all_normalize_to_loopback() {
        assert_eq!(inet_aton_normalize("2130706433"), Some(std::net::Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(inet_aton_normalize("0x7f000001"), Some(std::net::Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(inet_aton_normalize("0177.0.0.1"), Some(std::net::Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(inet_aton_normalize("127.1"), Some(std::net::Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(inet_aton_normalize("127.0.0.1"), Some(std::net::Ipv4Addr::new(127, 0, 0, 1)));
        // Out-of-range and malformed forms are not addresses at all.
        assert_eq!(inet_aton_normalize("300.1.2.3"), None);
        assert_eq!(inet_aton_normalize("1.2.3.4.5"), None);
    }

    fn scope() -> ActiveScope {
        ActiveScope {
            scope_id: "lab".into(),
            engagement_note: "t".into(),
            targets: vec![(EgressTarget::Domain("lab.example.com".into()), vec![443]), (EgressTarget::Network("10.0.0.0/24".parse().unwrap()), vec![])],
            max_rate_per_sec: 1,
        }
    }

    fn violation(cmd: &str) -> Option<String> {
        match scope_static_precheck(cmd, &scope()) {
            PreCheck::Clean => None,
            PreCheck::Violation(v) => Some(v),
        }
    }

    #[test]
    fn urls_extract_real_host_past_userinfo() {
        // userinfo must not fool the check: the real host is after the @.
        assert!(violation("curl http://lab.example.com@evil.test/").is_some(), "userinfo smuggling escaped");
        assert!(violation("curl https://user@lab.example.com/").is_none(), "honest userinfo on a scoped host is fine");
    }

    #[test]
    fn weird_ipv4_forms_are_seen_through_for_network_tools() {
        // 10.0.0.5 is inside the scoped /24 — every encoding of it passes.
        for form in ["10.0.0.5", "167772165", "0xa000005", "012.0.0.5"] {
            assert!(violation(&format!("nc {form} 80")).is_none(), "in-scope form {form} refused");
        }
        // 10.0.1.5 is outside the /24 — every encoding of it is caught.
        for form in ["10.0.1.5", "167772421", "0xa000105"] {
            assert!(violation(&format!("nc {form} 80")).is_some(), "out-of-scope form {form} escaped");
        }
    }

    #[test]
    fn non_network_commands_are_not_false_positive_noise() {
        assert!(violation("echo 167837445").is_none(), "echo of a number is not a network target");
        assert!(violation("echo 1.2.3.4").is_none(), "a version-shaped echo is not addressing anything");
        assert!(violation("cat release-notes.txt").is_none(), "filenames with dots are not network targets");
        // But a scheme URL is an unambiguous network indicator anywhere.
        assert!(violation("echo http://evil.test/").is_some(), "a scheme URL outside scope escaped");
    }

    #[test]
    fn ipv6_brackets_and_trailing_dots_normalize() {
        // ::1 is never in this scope.
        assert!(violation("nc [::1] 80").is_some());
        assert!(violation("curl http://[::1]:8080/").is_some());
        // trailing dot on a scoped host is the same host.
        assert!(violation("curl https://lab.example.com./").is_none(), "trailing-dot form of a scoped host refused");
    }

    #[test]
    fn ports_are_checked_against_the_engagement() {
        // lab.example.com allows only 443.
        assert!(violation("curl http://lab.example.com:8080/").is_some(), "unlisted port escaped");
        assert!(violation("curl https://lab.example.com/").is_none(), "443 must pass for lab.example.com");
        // The /24 target has an empty port list: web defaults only.
        assert!(violation("nc 10.0.0.5 22").is_some(), "ssh port on empty-port-list target escaped");
        assert!(violation("nc 10.0.0.5 443").is_none());
    }

    #[test]
    fn scp_userhost_and_second_commands_are_seen() {
        assert!(violation("scp file user@lab.example.com:/tmp/").is_none(), "scp path syntax false-positived");
        assert!(violation("echo hi && curl http://evil.test/").is_some(), "second command in a chain escaped");
        assert!(violation("echo hi; wget http://10.0.0.9/").is_none(), "in-scope chained target refused");
    }
}
