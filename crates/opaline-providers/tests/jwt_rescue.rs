//! The 15-minute wall: the server's user JWTs live 15 minutes (measured on a
//! live mint, 2026-12-25) while the client once cached them for 30 — every
//! session crossing minute 15 died with simultaneous upfront rejections on
//! both duo chairs, and the cache never re-minted inside the window. These
//! tests lock the two layers of the fix: proactive refresh below lifetime,
//! reactive re-mint-and-retry when a completion dies before any content.

use futures::StreamExt;
use opaline_providers::wire::{encode_string, encode_varint_field};
use opaline_providers::{CompletionRequest, Message, ProviderEvent, Windsurf};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// One scripted chat response: either the auth-rot trailer (HTTP 200, error
/// only in the end-of-stream frame — the shape the live cloud answered to a
/// bad JWT) or a one-word success completion.
enum ChatReply {
    AuthRotTrailer,
    Success(&'static str),
}

struct Mock {
    port: u16,
    mint_hits: Arc<AtomicUsize>,
    chat_hits: Arc<AtomicUsize>,
}

/// A minimal Connect-RPC/HTTP1 server: one request per connection, routed by
/// path, chat replies consumed from the script in order (the last one
/// repeating if the script runs out).
fn spawn_mock(script: Vec<ChatReply>) -> Mock {
    let script = Arc::new(script);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mint_hits = Arc::new(AtomicUsize::new(0));
    let chat_hits = Arc::new(AtomicUsize::new(0));
    let (mh, ch) = (mint_hits.clone(), chat_hits.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else { continue };
            let script = script.clone();
            let (mh, ch) = (mh.clone(), ch.clone());
            std::thread::spawn(move || {
                let _ = handle_conn(&mut conn, &script, mh, ch);
            });
        }
    });
    Mock { port, mint_hits, chat_hits }
}

fn handle_conn(
    conn: &mut std::net::TcpStream,
    script: &[ChatReply],
    mint_hits: Arc<AtomicUsize>,
    chat_hits: Arc<AtomicUsize>,
) -> std::io::Result<()> {
    conn.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    // Read headers fully, then the content-length body.
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = conn.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 65536 {
            return Ok(());
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_len: usize = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(str::trim).map(|v| v.parse().unwrap_or(0)))
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = conn.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let path = head.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("").to_string();

    let (content_type, body) = if path.contains("GetUserJwt") {
        mint_hits.fetch_add(1, Ordering::SeqCst);
        // Unary proto, no connect framing: jwt rides field 1.
        ("application/proto", encode_string(1, "eyJhbGciOiJub25lIn0.eyJleHAiOjF9.sig"))
    } else {
        let hit = chat_hits.fetch_add(1, Ordering::SeqCst);
        let reply = script.get(hit).unwrap_or(script.last().expect("non-empty script"));
        let payload = match reply {
            ChatReply::AuthRotTrailer => {
                // Exactly what the live cloud answered to a rotten JWT:
                // HTTP 200, the failure only in the end-of-stream trailer.
                let json = br#"{"error":{"code":"invalid_argument","message":"an internal error occurred"}}"#;
                let mut f = vec![0x02u8];
                f.extend((json.len() as u32).to_be_bytes());
                f.extend(json);
                f
            }
            ChatReply::Success(word) => {
                let frame_body = [encode_string(3, word), encode_varint_field(5, 1)].concat();
                let mut out = vec![0x00u8];
                out.extend((frame_body.len() as u32).to_be_bytes());
                out.extend(&frame_body);
                // clean end-of-stream trailer (empty json object)
                out.push(0x02u8);
                out.extend(2u32.to_be_bytes());
                out.extend(b"{}");
                out
            }
        };
        ("application/connect+proto", payload)
    };
    let resp = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(resp.as_bytes())?;
    conn.write_all(&body)?;
    conn.flush()
}

fn tiny_request() -> CompletionRequest {
    CompletionRequest {
        model: "swe-2-1-max".into(),
        system: Some("probe".into()),
        messages: vec![Message::user("hi")],
        tools: vec![],
        effort: None,
        max_tokens: Some(16),
        temperature: None,
    }
}

async fn collect(provider: &Windsurf) -> (String, Vec<String>) {
    let mut stream = provider.stream_completion(tiny_request()).await.expect("stream opens");
    let mut text = String::new();
    let mut errors = Vec::new();
    while let Some(ev) = stream.next().await {
        match ev {
            ProviderEvent::TextDelta(d) => text.push_str(&d),
            ProviderEvent::Error { message, .. } => errors.push(message),
            _ => {}
        }
    }
    (text, errors)
}

/// THE regression: a completion dies to the rotten-JWT trailer before any
/// content. The client must invalidate the cached JWT, re-mint, retry once —
/// and surface the rescued content, not the error.
#[tokio::test]
async fn rotten_jwt_trailer_triggers_remint_and_retry() {
    let mock = spawn_mock(vec![ChatReply::AuthRotTrailer, ChatReply::Success("rescued")]);
    let provider = Windsurf::new("cog-test-key").with_host(format!("http://127.0.0.1:{}", mock.port));
    let (text, errors) = collect(&provider).await;
    assert_eq!(text, "rescued", "the retry's content must surface: errors={errors:?}");
    assert!(errors.is_empty(), "the first attempt's auth-rot error must never reach the user: {errors:?}");
    assert_eq!(mock.chat_hits.load(Ordering::SeqCst), 2, "exactly one retry");
    assert_eq!(mock.mint_hits.load(Ordering::SeqCst), 2, "the retry must ride a FRESH mint, not the dead cache");
}

/// The clean path must not pay for the rescue: one mint, one chat, no retries.
#[tokio::test]
async fn clean_path_mints_once() {
    let mock = spawn_mock(vec![ChatReply::Success("fine")]);
    let provider = Windsurf::new("cog-test-key").with_host(format!("http://127.0.0.1:{}", mock.port));
    let (text, errors) = collect(&provider).await;
    assert_eq!(text, "fine");
    assert!(errors.is_empty());
    assert_eq!(mock.mint_hits.load(Ordering::SeqCst), 1, "no needless re-mint on a healthy completion");
}

/// Proactive layer: cache age beyond the refresh threshold must re-mint even
/// when nothing has failed — the wall is invisible until it hits, so waiting
/// for failure is already too late.
#[tokio::test]
async fn aged_cache_remints_proactively() {
    let mock = spawn_mock(vec![ChatReply::Success("one")]);
    let provider = Windsurf::new("cog-test-key")
        .with_host(format!("http://127.0.0.1:{}", mock.port))
        .with_jwt_refresh_age(std::time::Duration::from_millis(80));
    let _ = collect(&provider).await;
    std::thread::sleep(std::time::Duration::from_millis(150));
    let _ = collect(&provider).await;
    assert_eq!(mock.mint_hits.load(Ordering::SeqCst), 2, "aged cache must re-mint on the next completion");
}
