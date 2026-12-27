//! O3-15 — shared loopback egress proxy. The sandboxed command's only
//! network path in filtered-online mode: it accepts HTTP CONNECT and
//! plain proxy-style HTTP on loopback, decides from the effective egress
//! targets computed by O3-13/14, and connects to the DNS-verified IP
//! while the application-layer identity (SNI, Host) stays with the
//! domain — the anti-rebinding/anti-TOCTOU shape the spec requires.
//!
//! Threat model, stated plainly:
//! - the allowlist decision is about HOSTS, the resolution guard is
//!   about IPS: an allowlisted domain may not resolve into loopback,
//!   RFC1918, link-local, ULA, CGNAT, multicast or unspecified space —
//!   otherwise a poisoned or rebinded answer turns this proxy into an
//!   SSRF oracle for cloud metadata (169.254.169.254) and host services;
//! - the one exemption is an IP literal the user explicitly allowlisted
//!   as a Network target: naming the exact bytes is an informed choice,
//!   unlike a wildcard or a domain whose resolution can change;
//! - the proxy logs host, port and verdict ONLY — never request bodies,
//!   never headers (Authorization is a header).

use crate::sandbox_policy::EgressTarget;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// One connection decision, emitted per connection — never per byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyLog {
    pub host: String,
    pub port: u16,
    pub verdict: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    DenyNotAllowlisted,
    DenyPort,
    DenyForbiddenIp,
    DenyBadTarget,
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::Allow => "allow",
            Verdict::DenyNotAllowlisted => "deny-not-allowlisted",
            Verdict::DenyPort => "deny-port",
            Verdict::DenyForbiddenIp => "deny-forbidden-ip",
            Verdict::DenyBadTarget => "deny-bad-target",
        }
    }
}

/// One allowlist entry with its port surface. Ports are per-entry because
/// the O3-14 security scope grants them per target: an engagement against
/// `lab.example.com:8080` must not silently become `lab.example.com:any`
/// at the enforcement layer. The web defaults 80/443 are what a plain
/// user-allowlist entry resolves to — the same surface kern's own
/// filtering proxy enforces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyEntry {
    pub target: EgressTarget,
    pub ports: Vec<u16>,
}

/// A live credential the proxy substitutes for. Constructed from the
/// per-execution SentinelRegistry and shared by Arc — cloning is
/// deliberately impossible outside the Arc so the real secret exists in
/// exactly one allocation, zeroized when the registry drops.
pub struct ProxyCredential {
    pub label: String,
    pub sentinel: String,
    pub real: zeroize::Zeroizing<String>,
    /// Normalized hosts this credential may be substituted toward.
    pub inject_hosts: Vec<String>,
}

pub struct ProxyConfig {
    /// Effective egress entries — host matching plus the ports each
    /// target actually grants.
    pub entries: Vec<ProxyEntry>,
    /// Credentials active for this execution. Empty in the common case —
    /// and when empty the proxy keeps its plain streaming relay shape
    /// with zero buffering cost.
    pub credentials: Vec<ProxyCredential>,
    /// Optional structured log sink for tests and evidence.
    pub log: Option<tokio::sync::mpsc::UnboundedSender<ProxyLog>>,
}

/// The port surface a plain allowlist entry carries: HTTP(S) only, the
/// same enforcement kern's filtering proxy documents.
pub const DEFAULT_PROXY_PORTS: [u16; 2] = [80, 443];

/// Normalize a host name for matching: lowercase, trailing dot stripped,
/// IDNA rendered to punycode ASCII. IP literals pass through normalized
/// (IPv6 without brackets). Rejects empty and whitespace/control-laden
/// input — a host string is about to become a network decision, so its
/// shape is security input.
pub fn normalize_host(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return Err("empty host".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("invalid characters in host {raw:?}"));
    }
    // IP literals normalize through the parser — canonical form, no DNS.
    let bare = trimmed.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    // url::Host::parse applies the WHATWG domain-to-ASCII pipeline —
    // lowercasing and IDNA/punycode — the same normalization DNS sees.
    match url::Host::parse(trimmed) {
        Ok(url::Host::Domain(d)) => Ok(d.trim_end_matches('.').to_string()),
        Ok(url::Host::Ipv4(ip)) => Ok(ip.to_string()),
        Ok(url::Host::Ipv6(ip)) => Ok(ip.to_string()),
        Err(e) => Err(format!("invalid host {raw:?}: {e}")),
    }
}

/// Is this IP outside the globally-routable space a sandboxed command
/// has any business reaching? Comprehensive rather than minimal: the
/// cost of over-blocking is a visible 403, the cost of under-blocking
/// is cloud-metadata theft.
pub fn forbidden_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => forbidden_v4(v4),
        IpAddr::V6(v6) => forbidden_v6(v6),
    }
}

fn forbidden_v4(ip: &Ipv4Addr) -> bool {
    if ip.is_loopback()           // 127/8
        || ip.is_private()        // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local()     // 169.254/16 — includes cloud metadata
        || ip.is_multicast() || ip.is_broadcast() || ip.is_unspecified()
        || ip.is_documentation()  // 192.0.2/24, 198.51.100/24, 203.0.113/24
    {
        return true;
    }
    let o = ip.octets();
    // 100.64/10 carrier-grade NAT, 192.0.0/24 protocol assignments,
    // 240/4 reserved — none of these are legitimate egress targets.
    (o[0] == 100 && (o[1] & 0xc0) == 64) || (o[0] == 192 && o[1] == 0 && o[2] == 0) || o[0] >= 240
}

fn forbidden_v6(ip: &Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    let seg = ip.segments();
    // fc00/7 unique-local, fe80/10 link-local.
    (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfe80
}

/// Does the allowlist cover this host? Domains match exactly or as a
/// parent suffix (`pypi.org` covers `files.pypi.org` — wait, NO: it
/// covers subdomains of itself, so `x.pypi.org` matches `pypi.org`, and
/// crucially `evilpypi.org` and `pypi.org.evil.com` do not). IP literals
/// match by network containment.
pub fn target_matches(host: &str, targets: &[EgressTarget]) -> bool {
    for target in targets {
        match target {
            EgressTarget::Any => return true,
            EgressTarget::Domain(d) => {
                if host == d || (host.len() > d.len() + 1 && host.ends_with(d.as_str()) && host.as_bytes()[host.len() - d.len() - 1] == b'.') {
                    return true;
                }
            }
            EgressTarget::Network(net) => {
                if let Ok(ip) = host.parse::<IpAddr>() {
                    if net.contains(&ip) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Host-only match against one target — extracted so port logic never
/// entangles itself into the suffix rules.
fn host_matches_target(host: &str, target: &EgressTarget) -> bool {
    match target {
        EgressTarget::Any => true,
        EgressTarget::Domain(d) => {
            host == d
                || (host.len() > d.len() + 1
                    && host.ends_with(d.as_str())
                    && host.as_bytes()[host.len() - d.len() - 1] == b'.')
        }
        EgressTarget::Network(net) => host.parse::<IpAddr>().map(|ip| net.contains(&ip)).unwrap_or(false),
    }
}

/// Is this IP covered by a Network entry that ALSO grants the port? The
/// explicit-listing exemption is meaningless without the port — an
/// allowlisted loopback on :8080 is not consent to loopback on :22.
fn explicitly_allowlisted(ip: &IpAddr, port: u16, entries: &[ProxyEntry]) -> bool {
    entries.iter().any(|e| {
        e.ports.contains(&port) && matches!(&e.target, EgressTarget::Network(net) if net.contains(ip))
    })
}

/// The pure decision for one connection. `host` must already be
/// normalized. Resolution results are passed in explicitly so the pure
/// core never touches the network — the network layer resolves and then
/// re-checks through this same function shape.
pub fn verdict_precheck(host: &str, port: u16, entries: &[ProxyEntry]) -> Verdict {
    let matched: Vec<&ProxyEntry> = entries.iter().filter(|e| host_matches_target(host, &e.target)).collect();
    if matched.is_empty() {
        return Verdict::DenyNotAllowlisted;
    }
    if !matched.iter().any(|e| e.ports.contains(&port)) {
        return Verdict::DenyPort;
    }
    // Literal-IP targets skip DNS entirely: the guard applies here.
    if let Ok(ip) = host.parse::<IpAddr>() {
        if forbidden_ip(&ip) && !explicitly_allowlisted(&ip, port, entries) {
            return Verdict::DenyForbiddenIp;
        }
    }
    Verdict::Allow
}

/// Every resolved IP must pass the guard — checking only the one we
/// happen to dial first would let a rebinder order the answers.
pub fn resolution_verdict(ips: &[IpAddr], entries: &[ProxyEntry], port: u16) -> Verdict {
    if ips.is_empty() {
        return Verdict::DenyBadTarget;
    }
    for ip in ips {
        if forbidden_ip(ip) && !explicitly_allowlisted(ip, port, entries) {
            return Verdict::DenyForbiddenIp;
        }
    }
    Verdict::Allow
}

// ---------- credential substitution ----------

/// Body size ceiling for substitution. Scanning requires the whole
/// body in memory; beyond the ceiling substitution is impossible and
/// the spec's answer is refusal, never forward-and-hope.
pub const SUBSTITUTION_BODY_CAP: usize = 1024 * 1024;

pub enum SubstScan {
    /// Nothing found, nothing substituted.
    Clean,
    /// Substitutions performed — the bytes differ from the input.
    Substituted(Vec<u8>),
    /// A sentinel appeared where it must never go: wrong destination.
    /// Carries the label only — never the sentinel, never the secret.
    WrongDestination(String),
}

/// Scan-and-substitute plaintext bytes for one connection's host. The
/// wrong-destination rule fires on detection alone: the sentinel has no
/// legitimate reason to exist anywhere outside its own inject hosts.
/// Byte-level replacement: sentinel and secret are opaque byte strings
/// here. No UTF-8 assumption anywhere — lossy decoding would corrupt
/// binary bodies even when the substitution itself is legitimate.
fn replace_all(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut pos = 0;
    while pos + needle.len() <= haystack.len() {
        if haystack[pos..pos + needle.len()] == *needle {
            out.extend_from_slice(replacement);
            pos += needle.len();
        } else {
            out.push(haystack[pos]);
            pos += 1;
        }
    }
    out.extend_from_slice(&haystack[pos.min(haystack.len())..]);
    out
}

fn scan_plaintext(buf: &[u8], host: &str, creds: &[ProxyCredential]) -> SubstScan {
    let mut work: Option<Vec<u8>> = None;
    for cred in creds {
        let sentinel = cred.sentinel.as_bytes();
        let current: &[u8] = work.as_deref().unwrap_or(buf);
        if !current.windows(sentinel.len()).any(|w| w == sentinel) {
            continue;
        }
        if !cred.inject_hosts.iter().any(|h| h == host) {
            return SubstScan::WrongDestination(cred.label.clone());
        }
        work = Some(replace_all(current, sentinel, cred.real.as_bytes()));
    }
    match work {
        Some(bytes) => SubstScan::Substituted(bytes),
        None => SubstScan::Clean,
    }
}

/// Rewrite Content-Length in an otherwise finished head. Substitution of
/// short secrets changes body length; the padding trick covers long ones.
/// The head is small and already parsed — correctness over cleverness.
fn rewrite_content_length(head: &[u8], new_len: usize) -> Vec<u8> {
    // Splice, never rejoin: splitting and rejoining heads corrupts their
    // exact byte shape. Find the header line case-insensitively and
    // replace just the digit span.
    let lower: Vec<u8> = head.iter().map(|b| b.to_ascii_lowercase()).collect();
    let needle = b"content-length:";
    let Some(pos) = lower.windows(needle.len()).position(|w| w == needle) else {
        return head.to_vec();
    };
    let val_start = pos + needle.len();
    let mut digits_end = val_start;
    while digits_end < head.len() && head[digits_end] != b'\r' {
        digits_end += 1;
    }
    let mut out = Vec::with_capacity(head.len());
    out.extend_from_slice(&head[..val_start]);
    out.extend_from_slice(format!(" {new_len}").as_bytes());
    out.extend_from_slice(&head[digits_end..]);
    out
}

// ---------- network plumbing ----------

/// Bind the proxy on an ephemeral loopback port. Returns the listener
/// and the port the sandbox should point its proxy env at.
pub async fn bind() -> std::io::Result<(tokio::net::TcpListener, u16)> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

fn emit(config: &ProxyConfig, host: &str, port: u16, verdict: Verdict) {
    if let Some(tx) = &config.log {
        let _ = tx.send(ProxyLog { host: host.to_string(), port, verdict: verdict.as_str() });
    }
    eprintln!("[egress-proxy] {host}:{port} {}", verdict.as_str());
}

/// Serve connections until the listener is dropped. Each connection is
/// one decision; failures inside a connection never take the proxy down.
pub async fn serve(listener: tokio::net::TcpListener, config: std::sync::Arc<ProxyConfig>) {
    loop {
        let Ok((stream, _peer)) = listener.accept().await else {
            continue;
        };
        let config = config.clone();
        tokio::spawn(async move {
            let _ = handle_connection(stream, config).await;
        });
    }
}

/// Parse host:port from a CONNECT authority or a Host header. IPv6
/// literals arrive bracketed per RFC — stripping happens in normalize.
fn split_host_port(authority: &str, default_port: u16) -> Result<(String, u16), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(format!("malformed bracketed host {authority:?}"));
        };
        let host = &rest[..end];
        let tail = &rest[end + 1..];
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| format!("bad port in {authority:?}"))?,
            None if tail.is_empty() => default_port,
            None => return Err(format!("garbage after bracket in {authority:?}")),
        };
        return Ok((format!("[{host}]"), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            let port = port.parse::<u16>().map_err(|_| format!("bad port in {authority:?}"))?;
            Ok((host.to_string(), port))
        }
        // No colon at all means the default port; multiple colons mean a
        // bare IPv6 literal without brackets — invalid per RFC 3986, but
        // treat the whole thing as the host rather than guessing.
        _ => Ok((authority.to_string(), default_port)),
    }
}

/// Returns (head-including-terminator, remainder). The split is load
/// bearing: a read() can slurp bytes past the header terminator in the
/// same chunk, and those bytes are the start of a request body or an
/// early TLS ClientHello. Losing them corrupts the protocol; treating
/// them as header text corrupts binary bodies.
async fn read_head(stream: &mut tokio::net::TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    // The head is metadata — bounded in size and time. A client that
    // trickles forever is not a client worth waiting for.
    let deadline = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) => return None,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let remainder = buf.split_off(pos + 4);
                        return Some((buf, remainder));
                    }
                    if buf.len() > 16384 {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
    })
    .await
    .ok()?;
    deadline
}

async fn handle_connection(mut stream: tokio::net::TcpStream, config: std::sync::Arc<ProxyConfig>) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let Some((head, remainder)) = read_head(&mut stream).await else {
        return Ok(());
    };
    let head_text = String::from_utf8_lossy(&head).to_string();
    let mut lines = head_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return Ok(());
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), _) = (parts.next(), parts.next(), parts.next()) else {
        return Ok(());
    };

    if method.eq_ignore_ascii_case("CONNECT") {
        let Ok((raw_host, port)) = split_host_port(target, 443) else {
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
            return Ok(());
        };
        return handle_connect(stream, config, remainder, raw_host, port).await;
    }

    // Plain proxy-style HTTP: absolute-form in the request line, or
    // origin-form with a Host header. Either way the host identity the
    // decision is about must be extracted — and never logged beyond
    // host/port/verdict.
    let hostport = if target.starts_with("http://") {
        url::Url::parse(target).ok().and_then(|u| {
            let host = u.host_str()?.to_string();
            let port = u.port().unwrap_or(80);
            Some(format_hostport(&host, port))
        })
    } else {
        lines
            .clone()
            .find_map(|line| line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host")).map(|(_, v)| v.trim().to_string()))
    };
    let Some(hostport) = hostport else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    };
    let Ok((raw_host, port)) = split_host_port(&hostport, 80) else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    };
    forward_plain_http(stream, config, head, remainder, raw_host, port).await
}

fn format_hostport(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn forbidden(stream: &mut tokio::net::TcpStream, config: &ProxyConfig, host: &str, port: u16, verdict: Verdict) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    emit(config, host, port, verdict);
    // 403 without ever connecting — the refusal must not even probe the
    // target network, because the probe itself is a disclosure channel.
    stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await
}

async fn resolve_checked(host: &str, port: u16, config: &ProxyConfig) -> Result<std::net::IpAddr, Verdict> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Ok(ip);
    }
    let resolved = match tokio::net::lookup_host((host, port)).await {
        Ok(iter) => iter.map(|a| a.ip()).collect::<Vec<_>>(),
        Err(_) => return Err(Verdict::DenyBadTarget),
    };
    match resolution_verdict(&resolved, &config.entries, port) {
        Verdict::Allow => Ok(resolved[0]),
        other => Err(other),
    }
}

async fn handle_connect(
    mut stream: tokio::net::TcpStream,
    config: std::sync::Arc<ProxyConfig>,
    remainder: Vec<u8>,
    raw_host: String,
    port: u16,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let host = match normalize_host(&raw_host) {
        Ok(h) => h,
        Err(_) => return forbidden(&mut stream, &config, &raw_host, port, Verdict::DenyBadTarget).await,
    };
    let precheck = verdict_precheck(&host, port, &config.entries);
    if precheck != Verdict::Allow {
        return forbidden(&mut stream, &config, &host, port, precheck).await;
    }
    let ip = match resolve_checked(&host, port, &config).await {
        Ok(ip) => ip,
        Err(verdict) => return forbidden(&mut stream, &config, &host, port, verdict).await,
    };
    let upstream = match tokio::net::TcpStream::connect((ip, port)).await {
        Ok(u) => u,
        Err(_) => {
            emit(&config, &host, port, Verdict::DenyBadTarget);
            return stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").await;
        }
    };
    emit(&config, &host, port, Verdict::Allow);
    stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    relay_with_remainder(stream, upstream, remainder).await
}

async fn forward_plain_http(
    mut stream: tokio::net::TcpStream,
    config: std::sync::Arc<ProxyConfig>,
    head: Vec<u8>,
    remainder: Vec<u8>,
    raw_host: String,
    port: u16,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let host = match normalize_host(&raw_host) {
        Ok(h) => h,
        Err(_) => return forbidden(&mut stream, &config, &raw_host, port, Verdict::DenyBadTarget).await,
    };
    let precheck = verdict_precheck(&host, port, &config.entries);
    if precheck != Verdict::Allow {
        return forbidden(&mut stream, &config, &host, port, precheck).await;
    }
    let ip = match resolve_checked(&host, port, &config).await {
        Ok(ip) => ip,
        Err(verdict) => return forbidden(&mut stream, &config, &host, port, verdict).await,
    };
    if config.credentials.is_empty() {
        let mut upstream = match tokio::net::TcpStream::connect((ip, port)).await {
            Ok(u) => u,
            Err(_) => {
                emit(&config, &host, port, Verdict::DenyBadTarget);
                return stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").await;
            }
        };
        emit(&config, &host, port, Verdict::Allow);
        // The head is forwarded byte-identically except proxy-control
        // lines are meaningless end-to-end. Zero credential registrations
        // means zero buffering cost — the streaming relay shape.
        upstream.write_all(&strip_proxy_headers(&head)).await?;
        if !remainder.is_empty() {
            upstream.write_all(&remainder).await?;
        }
        return relay(stream, upstream).await;
    }
    // The substitution path decides EVERYTHING before the upstream
    // connection exists: a wrong-destination refusal must mean the
    // receiver never sees even a TCP handshake — a completed connect
    // already leaks presence, timing and the fact a credential-bearing
    // client is live. Decision first, connect second.
    match prepare_substitution(&mut stream, &config, head, remainder, &host).await {
        SubstDecision::Refuse(response) => stream.write_all(&response).await,
        SubstDecision::Forward { head, body } => {
            let mut upstream = match tokio::net::TcpStream::connect((ip, port)).await {
                Ok(u) => u,
                Err(_) => {
                    emit(&config, &host, port, Verdict::DenyBadTarget);
                    return stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").await;
                }
            };
            emit(&config, &host, port, Verdict::Allow);
            upstream.write_all(&head).await?;
            if !body.is_empty() {
                upstream.write_all(&body).await?;
            }
            relay(stream, upstream).await
        }
    }
}

/// The outcome of the pre-connect substitution decision.
enum SubstDecision {
    /// A complete refusal response to write back — upstream untouched.
    Refuse(Vec<u8>),
    /// The request may proceed: rewritten head plus the body bytes to
    /// forward (empty for bodyless requests).
    Forward { head: Vec<u8>, body: Vec<u8> },
}

/// Scan and decide before any upstream byte exists: plaintext head
/// parts always; the body buffered and scanned when its framing allows,
/// refused when substitution would be impossible. v1 boundary, stated
/// honestly: only the first request on a connection is substitution-
/// processed — the post-forward relay is raw, which can degrade
/// substitution fidelity for pipelined requests but can never leak the
/// real secret (it is not in the sandbox to begin with), and wrong-
/// destination beyond the first request is impossible because the
/// upstream host is fixed at connect time.
async fn prepare_substitution(
    stream: &mut tokio::net::TcpStream,
    config: &ProxyConfig,
    head: Vec<u8>,
    remainder: Vec<u8>,
    host: &str,
) -> SubstDecision {
    use tokio::io::AsyncReadExt;
    const FORBIDDEN: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const UNSUPPORTED: &[u8] = b"HTTP/1.1 422 credential substitution unsupported for body encoding/size\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    // 1) Head scan: request-target (query lives there) and headers.
    let stripped = strip_proxy_headers(&head);
    let head = match scan_plaintext(&stripped, host, &config.credentials) {
        SubstScan::Clean => stripped,
        SubstScan::Substituted(bytes) => bytes,
        SubstScan::WrongDestination(label) => {
            emit_wrong_destination(config, &label);
            return SubstDecision::Refuse(FORBIDDEN.to_vec());
        }
    };
    // 2) Body framing decision.
    let head_text = String::from_utf8_lossy(&head);
    let content_length = head_text
        .split("\r\n")
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse::<usize>().ok()))
        .flatten();
    let has_encoding = head_text
        .split("\r\n")
        .any(|l| l.to_ascii_lowercase().starts_with("content-encoding:"));
    if has_encoding {
        // A compressed body cannot be scanned — neither for substitution
        // nor to rule out sentinel presence. Fail closed, per spec.
        return SubstDecision::Refuse(UNSUPPORTED.to_vec());
    }
    match content_length {
        None => {
            // No declared body: forward the scanned head and whatever
            // pipelined bytes already arrived. Chunked framing honestly
            // out of substitution scope in v1 — documented above.
            SubstDecision::Forward { head, body: remainder }
        }
        Some(len) if len > SUBSTITUTION_BODY_CAP => SubstDecision::Refuse(UNSUPPORTED.to_vec()),
        Some(len) => {
            let mut body = remainder;
            while body.len() < len {
                let mut chunk = [0u8; 8192];
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                }
            }
            let body = match scan_plaintext(&body, host, &config.credentials) {
                SubstScan::Clean => body,
                SubstScan::Substituted(bytes) => bytes,
                SubstScan::WrongDestination(label) => {
                    emit_wrong_destination(config, &label);
                    return SubstDecision::Refuse(FORBIDDEN.to_vec());
                }
            };
            let head = rewrite_content_length(&head, body.len());
            SubstDecision::Forward { head, body }
        }
    }
}

/// The audit event for a wrong-destination sentinel. Label only — the
/// sentinel itself is the attacker's string and the real secret never
/// exists in any log path.
fn emit_wrong_destination(config: &ProxyConfig, label: &str) {
    eprintln!("[egress-proxy] credential_sentinel_wrong_destination label={label}");
    if let Some(tx) = &config.log {
        let _ = tx.send(ProxyLog {
            host: format!("credential:{label}"),
            port: 0,
            verdict: "credential-sentinel-wrong-destination",
        });
    }
}

/// The CONNECT path after the 200: bytes the client already sent past
/// the header terminator (an early TLS ClientHello is legal pipelining)
/// belong to the tunnel, not to the proxy.
async fn relay_with_remainder(
    mut client: tokio::net::TcpStream,
    mut upstream: tokio::net::TcpStream,
    remainder: Vec<u8>,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    if !remainder.is_empty() {
        upstream.write_all(&remainder).await?;
    }
    relay(client, upstream).await
}

/// Remove hop-by-hop proxy control headers. Everything else passes
/// byte-identically — this proxy is a tunnel with a decision, not an
/// HTTP rewriter (rewriting is how bodies get corrupted).
fn strip_proxy_headers(head: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let mut out = String::new();
    for (i, line) in text.split("\r\n").enumerate() {
        let lower = line.to_ascii_lowercase();
        if i != 0 && (lower.starts_with("proxy-")) {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.into_bytes()
}

async fn relay(client: tokio::net::TcpStream, upstream: tokio::net::TcpStream) -> std::io::Result<()> {
    let mut client = client;
    let mut upstream = upstream;
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox_policy::parse_egress_target;

    fn targets(entries: &[&str]) -> Vec<EgressTarget> {
        entries.iter().map(|e| parse_egress_target(e).unwrap()).collect()
    }

    fn proxy_entries(entries: &[&str]) -> Vec<ProxyEntry> {
        targets(entries)
            .into_iter()
            .map(|target| ProxyEntry { target, ports: DEFAULT_PROXY_PORTS.to_vec() })
            .collect()
    }

    #[test]
    fn normalize_lowercases_strips_dot_and_renders_idna() {
        assert_eq!(normalize_host("PyPI.ORG.").unwrap(), "pypi.org");
        assert_eq!(normalize_host("127.0.0.1").unwrap(), "127.0.0.1");
        // German sharp-s IDNA must render to punycode — the DNS-layer
        // identity, so matching happens on the same bytes DNS resolves.
        let idna = normalize_host("straße.de").unwrap();
        assert!(idna.starts_with("xn--"), "expected punycode, got {idna}");
        assert!(normalize_host("evil host.com").is_err(), "whitespace is never a host");
        assert!(normalize_host("").is_err());
    }

    #[test]
    fn forbidden_ip_covers_every_non_egress_space() {
        for bad in [
            "127.0.0.1", "10.0.0.5", "172.16.3.4", "192.168.1.1",
            "169.254.169.254", "100.64.1.1", "0.0.0.0", "255.255.255.255",
            "224.0.0.1", "192.0.0.1", "240.1.2.3", "192.0.2.1", "198.51.100.1",
            "::1", "fc00::1", "fe80::1", "ff02::1", "::",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(forbidden_ip(&ip), "{bad} must be forbidden");
        }
        for ok in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "151.101.0.223"] {
            let ip: IpAddr = ok.parse().unwrap();
            assert!(!forbidden_ip(&ip), "{ok} is ordinary egress space");
        }
    }

    #[test]
    fn domain_matching_is_exact_or_subdomain_never_suffix() {
        let t = targets(&["pypi.org"]);
        assert!(target_matches("pypi.org", &t));
        assert!(target_matches("files.pythonhosted.org", &[]) == false, "empty allowlist matches nothing");
        assert!(target_matches("x.pypi.org", &t), "subdomain matches");
        assert!(!target_matches("evilpypi.org", &t), "suffix without the dot boundary is not a subdomain");
        assert!(!target_matches("pypi.org.evil.com", &t), "the allowlisted name must be the tail");
    }

    #[test]
    fn ip_literals_match_by_containment() {
        let t = targets(&["127.0.0.1"]);
        assert!(target_matches("127.0.0.1", &t));
        let net = targets(&["10.0.0.0/8"]);
        assert!(target_matches("10.2.3.4", &net));
        assert!(!target_matches("11.0.0.1", &net));
    }

    #[test]
    fn precheck_enforces_per_entry_ports() {
        let t = proxy_entries(&["pypi.org"]);
        assert_eq!(verdict_precheck("pypi.org", 443, &t), Verdict::Allow);
        assert_eq!(verdict_precheck("pypi.org", 22, &t), Verdict::DenyPort, "ssh is not web egress");
        assert_eq!(verdict_precheck("evil.com", 443, &t), Verdict::DenyNotAllowlisted);
    }

    #[test]
    fn per_entry_ports_are_the_target_not_a_global_list() {
        // The scope shape: one target grants 8080, another only the web
        // defaults. The port verdict must follow the entry the host
        // actually matched — a global port list would leak one target's
        // grant onto every other target.
        let entries = vec![
            ProxyEntry { target: parse_egress_target("lab.example.com").unwrap(), ports: vec![8080] },
            ProxyEntry { target: parse_egress_target("pypi.org").unwrap(), ports: DEFAULT_PROXY_PORTS.to_vec() },
        ];
        assert_eq!(verdict_precheck("lab.example.com", 8080, &entries), Verdict::Allow);
        assert_eq!(verdict_precheck("lab.example.com", 443, &entries), Verdict::DenyPort, "the engagement granted 8080, not the web");
        assert_eq!(verdict_precheck("pypi.org", 8080, &entries), Verdict::DenyPort, "and the web target gains no 8080 in return");
        assert_eq!(verdict_precheck("pypi.org", 443, &entries), Verdict::Allow);
    }

    #[test]
    fn forbidden_ip_guard_applies_to_literals_and_resolution() {
        // A wildcard allowlist does NOT exempt private space — that is
        // the entire rebinding point.
        let any = proxy_entries(&["*"]);
        assert_eq!(verdict_precheck("169.254.169.254", 80, &any), Verdict::DenyForbiddenIp);
        assert_eq!(verdict_precheck("127.0.0.1", 80, &any), Verdict::DenyForbiddenIp);
        // But an explicitly allowlisted IP literal is the user's informed
        // choice about the exact bytes.
        let explicit = proxy_entries(&["127.0.0.1"]);
        assert_eq!(verdict_precheck("127.0.0.1", 80, &explicit), Verdict::Allow);
        // Port discipline applies to the exemption too: an allowlisted
        // loopback on the web ports is not consent to loopback on ssh.
        assert_eq!(verdict_precheck("127.0.0.1", 22, &explicit), Verdict::DenyPort);
        // Resolution results: every IP must pass, and only explicit
        // Network entries exempt.
        assert_eq!(
            resolution_verdict(&["8.8.8.8".parse().unwrap(), "127.0.0.1".parse().unwrap()], &any, 80),
            Verdict::DenyForbiddenIp,
            "one bad answer in the list is enough — order must not matter"
        );
        let net = proxy_entries(&["10.0.0.0/8"]);
        assert_eq!(resolution_verdict(&["10.1.2.3".parse().unwrap()], &net, 443), Verdict::Allow);
    }
}
