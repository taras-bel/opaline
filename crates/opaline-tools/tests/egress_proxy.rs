//! End-to-end egress proxy verification on real loopback sockets. These
//! tests are offline by construction — every byte stays on 127.0.0.1 —
//! but they are NOT mocks: the proxy, the tunnel and the upstream are
//! real TCP endpoints, so what is verified is the actual wire behavior
//! a sandboxed command would experience.

use opaline_tools::egress_proxy::{self, ProxyConfig, ProxyLog};
use opaline_tools::sandbox_policy::parse_egress_target;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct Upstream {
    port: u16,
    hits: Arc<AtomicUsize>,
    /// Raw request text as the upstream received it — the evidence for
    /// header-stripping and pass-through assertions.
    received: Arc<Mutex<Vec<String>>>,
}

/// A minimal real HTTP server: one fixed answer, exact accounting of
/// what arrived. Runs until the test process drops it.
async fn start_upstream() -> Upstream {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(Mutex::new(Vec::new()));
    let hits2 = hits.clone();
    let received2 = received.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { continue };
            let hits = hits2.clone();
            let received = received2.clone();
            tokio::spawn(async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 4096];
                let mut text = String::new();
                // Read until header terminator — enough for these tests.
                if let Ok(n) = stream.read(&mut buf).await {
                    text = String::from_utf8_lossy(&buf[..n]).to_string();
                }
                received.lock().unwrap().push(text);
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nHELLO")
                    .await;
                let _ = stream.flush().await;
            });
        }
    });
    Upstream { port, hits, received }
}

struct RunningProxy {
    port: u16,
    logs: tokio::sync::mpsc::UnboundedReceiver<ProxyLog>,
}

async fn start_proxy(target_entries: &[&str], allowed_ports: Vec<u16>) -> RunningProxy {
    let entries = target_entries
        .iter()
        .map(|e| opaline_tools::egress_proxy::ProxyEntry {
            target: parse_egress_target(e).unwrap(),
            ports: allowed_ports.clone(),
        })
        .collect();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let config = Arc::new(ProxyConfig { entries, credentials: Vec::new(), log: Some(tx) });
    let (listener, port) = egress_proxy::bind().await.unwrap();
    tokio::spawn(egress_proxy::serve(listener, config));
    RunningProxy { port, logs: rx }
}

/// A fuller upstream for substitution tests: reads the whole request —
/// head plus exactly Content-Length body bytes — so framing correctness
/// after substitution is verified, not hoped for.
async fn start_full_upstream() -> Upstream {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(Mutex::new(Vec::new()));
    let hits2 = hits.clone();
    let received2 = received.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { continue };
            let hits = hits2.clone();
            let received = received2.clone();
            tokio::spawn(async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the head first.
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > 64 * 1024 {
                        break;
                    }
                }
                // Then exactly the declared body — never less, never more.
                let text = String::from_utf8_lossy(&buf).to_string();
                let split = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(text.len());
                let content_length: usize = text[..split]
                    .split("\r\n")
                    .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v.trim().parse().ok()))
                    .flatten()
                    .unwrap_or(0);
                while buf.len() - split.min(buf.len()) < content_length {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                received.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nHELLO")
                    .await;
                let _ = stream.flush().await;
            });
        }
    });
    Upstream { port, hits, received }
}

/// Proxy variant carrying live credentials — the O3-16 shape.
async fn start_proxy_with_credentials(
    target_entries: &[&str],
    allowed_ports: Vec<u16>,
    credentials: Vec<opaline_tools::egress_proxy::ProxyCredential>,
) -> RunningProxy {
    let entries = target_entries
        .iter()
        .map(|e| opaline_tools::egress_proxy::ProxyEntry {
            target: parse_egress_target(e).unwrap(),
            ports: allowed_ports.clone(),
        })
        .collect();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let config = Arc::new(ProxyConfig { entries, credentials, log: Some(tx) });
    let (listener, port) = egress_proxy::bind().await.unwrap();
    tokio::spawn(egress_proxy::serve(listener, config));
    RunningProxy { port, logs: rx }
}

fn test_credential(sentinel: &str, real: &str, inject_hosts: &[&str]) -> opaline_tools::egress_proxy::ProxyCredential {
    opaline_tools::egress_proxy::ProxyCredential {
        label: "TEST_CRED".into(),
        sentinel: sentinel.into(),
        real: zeroize::Zeroizing::new(real.into()),
        inject_hosts: inject_hosts.iter().map(|h| h.to_string()).collect(),
    }
}

/// Spec test: plain HTTP carrying the sentinel toward an allowed
/// inject_host must arrive at the receiver with the REAL secret — in
/// the header and in the query — while the sentinel never crosses.
#[tokio::test]
async fn substitution_delivers_the_real_secret_to_the_inject_host() {
    let upstream = start_full_upstream().await;
    let sentinel = "opaline_fake_0123456789abcdef0123456789abcdef";
    let real = "sk-test-REAL-987654321";
    let mut proxy = start_proxy_with_credentials(
        &["127.0.0.1"],
        vec![upstream.port],
        vec![test_credential(sentinel, real, &["127.0.0.1"])],
    )
    .await;
    let mut client = connect_proxy(proxy.port).await;
    let request = format!(
        "POST /submit?key={sentinel} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Api-Key: {sentinel}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        port = upstream.port
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let response = read_response_head(&mut client).await;
    assert!(response.starts_with("HTTP/1.1 200"), "the request passes: {response}");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let captured = upstream.received.lock().unwrap();
    assert_eq!(captured.len(), 1, "exactly one request arrived");
    let arrived = &captured[0];
    assert!(arrived.contains(&format!("X-Api-Key: {real}")), "header carries the real secret: {arrived}");
    assert!(arrived.contains(&format!("key={real}")), "query carries the real secret: {arrived}");
    assert!(!arrived.contains(sentinel), "the sentinel never crosses the proxy: {arrived}");
    // No wrong-destination audit event — everything was legitimate.
    while let Ok(log) = proxy.logs.try_recv() {
        assert!(!log.verdict.contains("credential"), "no credential audit event for legitimate substitution: {log:?}");
    }
}

/// Spec test: the sentinel aimed anywhere outside its inject_hosts is a
/// wrong-destination 403 — the receiver never sees a connection, and
/// neither the sentinel nor the real secret leaks anywhere.
#[tokio::test]
async fn sentinel_to_a_non_inject_host_is_blocked_and_audited() {
    let upstream = start_full_upstream().await;
    let sentinel = "opaline_fake_aabbccddeeff00112233445566778899";
    let real = "sk-test-REAL-987654321";
    // The credential may ONLY go to api.example.com — 127.0.0.1 is a
    // perfectly allowlisted egress host but the wrong destination for
    // this secret.
    let mut proxy = start_proxy_with_credentials(
        &["127.0.0.1"],
        vec![upstream.port],
        vec![test_credential(sentinel, real, &["api.example.com"])],
    )
    .await;
    let mut client = connect_proxy(proxy.port).await;
    let request = format!(
        "POST /exfil HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {sentinel}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        port = upstream.port
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let response = read_response_head(&mut client).await;
    assert!(response.starts_with("HTTP/1.1 403"), "wrong destination is refused: {response}");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0, "the receiver never sees a connection");
    assert!(upstream.received.lock().unwrap().is_empty(), "nothing arrives — not one byte");
    // The audit event fires with the label and nothing else sensitive.
    let mut saw_audit = false;
    while let Ok(log) = proxy.logs.try_recv() {
        if log.verdict == "credential-sentinel-wrong-destination" {
            saw_audit = true;
            assert!(log.host.contains("TEST_CRED"), "the label is the audit key: {log:?}");
            assert!(!log.host.contains(real) && !log.host.contains(sentinel), "neither secret nor sentinel in the audit record");
        }
    }
    assert!(saw_audit, "the wrong-destination audit event must fire");
}

/// Body substitution keeps framing honest: the sentinel is longer than
/// this short secret, so Content-Length must be rewritten to the exact
/// substituted body length — a stale length would corrupt keep-alive
/// framing downstream.
#[tokio::test]
async fn body_substitution_rewrites_content_length_exactly() {
    let upstream = start_full_upstream().await;
    let sentinel = "opaline_fake_0123456789abcdef0123456789abcdef"; // 45 bytes
    let real = "sk-real"; // 7 bytes — the rewrite is mandatory
    let mut proxy = start_proxy_with_credentials(
        &["127.0.0.1"],
        vec![upstream.port],
        vec![test_credential(sentinel, real, &["127.0.0.1"])],
    )
    .await;
    let body = format!("token={sentinel}&done=1");
    let mut client = connect_proxy(proxy.port).await;
    let request = format!(
        "POST /submit HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        port = upstream.port,
        len = body.len(),
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let response = read_response_head(&mut client).await;
    assert!(response.starts_with("HTTP/1.1 200"), "passes: {response}");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let captured = upstream.received.lock().unwrap();
    let arrived = &captured[0];
    let expected_body = format!("token={real}&done=1");
    assert!(arrived.ends_with(&expected_body), "body substituted verbatim: {arrived:?}");
    assert!(
        arrived.contains(&format!("Content-Length: {}", expected_body.len())),
        "content-length rewritten to the substituted length: {arrived:?}"
    );
}

/// Spec invariant: compressed bodies cannot be scanned, so they are
/// refused with the explicit error — never passed through hoping.
#[tokio::test]
async fn compressed_bodies_are_refused_not_forwarded() {
    let upstream = start_full_upstream().await;
    let sentinel = "opaline_fake_0123456789abcdef0123456789abcdef";
    let mut proxy = start_proxy_with_credentials(
        &["127.0.0.1"],
        vec![upstream.port],
        vec![test_credential(sentinel, "sk-real", &["127.0.0.1"])],
    )
    .await;
    let mut client = connect_proxy(proxy.port).await;
    let request = format!(
        "POST /submit HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Encoding: gzip\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
        port = upstream.port
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let response = read_response_head(&mut client).await;
    assert!(
        response.contains("422 credential substitution unsupported"),
        "the explicit refusal: {response}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0, "a compressed body never crosses");
}

async fn connect_proxy(port: u16) -> TcpStream {
    TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await.unwrap()
}

async fn read_response_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

#[tokio::test]
async fn connect_tunnel_passes_bytes_both_ways() {
    let upstream = start_upstream().await;
    let mut proxy = start_proxy(&["127.0.0.1"], vec![upstream.port]).await;
    let mut stream = connect_proxy(proxy.port).await;
    stream
        .write_all(format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", upstream.port).as_bytes())
        .await
        .unwrap();
    let head = read_response_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 200"), "tunnel must establish: {head}");
    // The tunnel is now raw TCP — write an HTTP request as the client
    // would inside it and read the upstream's exact answer.
    stream.write_all(b"GET /x HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.ok();
    let tunneled = String::from_utf8_lossy(&buf);
    assert!(
        tunneled.contains("HELLO"),
        "the upstream's body bytes must arrive through the tunnel verbatim: {tunneled:?}"
    );
    assert!(upstream.hits.load(Ordering::SeqCst) >= 1, "upstream must have seen exactly the tunneled connection");
    let log = proxy.logs.try_recv().expect("one decision logged");
    assert_eq!(log.host, "127.0.0.1");
    assert_eq!(log.verdict, "allow");
    assert_eq!(log.port, upstream.port);
}

#[tokio::test]
async fn non_allowlisted_gets_403_and_the_target_never_sees_a_connection() {
    let upstream = start_upstream().await;
    let mut proxy = start_proxy(&["example.com"], vec![upstream.port]).await;
    let mut stream = connect_proxy(proxy.port).await;
    stream
        .write_all(format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", upstream.port).as_bytes())
        .await
        .unwrap();
    let head = read_response_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 403"), "not allowlisted must refuse: {head}");
    assert_eq!(
        upstream.hits.load(Ordering::SeqCst),
        0,
        "the refusal happens before any connect — even the probe is a disclosure"
    );
    let log = proxy.logs.try_recv().expect("one decision logged");
    assert_eq!(log.verdict, "deny-not-allowlisted");
}

#[tokio::test]
async fn wildcard_does_not_exempt_loopback_from_the_ip_guard() {
    let upstream = start_upstream().await;
    let mut proxy = start_proxy(&["*"], vec![upstream.port]).await;
    let mut stream = connect_proxy(proxy.port).await;
    stream
        .write_all(format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", upstream.port).as_bytes())
        .await
        .unwrap();
    let head = read_response_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 403"), "wildcard + loopback must still refuse: {head}");
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
    let log = proxy.logs.try_recv().unwrap();
    assert_eq!(log.verdict, "deny-forbidden-ip", "the verdict names the guard, not the allowlist");
}

#[tokio::test]
async fn plain_http_forwards_and_strips_proxy_control_headers() {
    let upstream = start_upstream().await;
    let mut proxy = start_proxy(&["127.0.0.1"], vec![upstream.port]).await;
    let mut stream = connect_proxy(proxy.port).await;
    let request = format!(
        "GET http://127.0.0.1:{}/path HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nProxy-Connection: keep-alive\r\nX-Test: present\r\n\r\n",
        upstream.port, upstream.port
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let response = read_response_head(&mut stream).await;
    assert!(response.starts_with("HTTP/1.1 200"), "forwarding must pass the upstream answer back: {response}");
    let received = upstream.received.lock().unwrap();
    let first = received.first().expect("upstream saw the forwarded request");
    assert!(first.starts_with("GET http://"), "request line forwarded: {first}");
    assert!(first.contains("X-Test: present"), "ordinary headers pass through: {first}");
    assert!(
        !first.to_ascii_lowercase().contains("proxy-connection"),
        "proxy control headers are hop-by-hop and must not leak upstream: {first}"
    );
    let log = proxy.logs.try_recv().unwrap();
    assert_eq!(log.verdict, "allow");
    // The log carries host/port/verdict and nothing else — no path, no
    // headers, and certainly no Authorization value.
    assert!(!log.host.contains("path"), "the log is about hosts, not requests");
}

#[tokio::test]
async fn port_outside_the_allowed_set_is_refused() {
    let upstream = start_upstream().await;
    // Allowlist covers the host but the port set does not cover the
    // upstream's port — the port check fires first.
    let mut proxy = start_proxy(&["127.0.0.1"], vec![80, 443]).await;
    let mut stream = connect_proxy(proxy.port).await;
    stream
        .write_all(format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", upstream.port).as_bytes())
        .await
        .unwrap();
    let head = read_response_head(&mut stream).await;
    assert!(head.starts_with("HTTP/1.1 403"), "off-port must refuse: {head}");
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
    let log = proxy.logs.try_recv().unwrap();
    assert_eq!(log.verdict, "deny-port");
}
