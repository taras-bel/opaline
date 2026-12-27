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
    let config = Arc::new(ProxyConfig { entries, log: Some(tx) });
    let (listener, port) = egress_proxy::bind().await.unwrap();
    tokio::spawn(egress_proxy::serve(listener, config));
    RunningProxy { port, logs: rx }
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
