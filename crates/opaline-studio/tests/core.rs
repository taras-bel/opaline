//! Studio core verification — real files on disk, real TCP for the
//! preview server, because the boundaries ARE the product here.

use opaline_studio::preview::PreviewServer;
use opaline_studio::project::{scan_projects, ProjectKind, ProjectManifest, StudioProject};
use opaline_studio::registry::{merge_levels, scan_gallery};
use opaline_studio::verify::analyze_pixels;
use serde::Deserialize;

#[test]
fn project_create_open_roundtrip_and_traversal_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    let mut manifest = ProjectManifest::new(ProjectKind::Game, "test game");
    manifest.template = Some("arcade-canvas".into());
    let project = StudioProject::create(&root, manifest).unwrap();

    let reopened = StudioProject::open(&root).unwrap();
    assert_eq!(reopened.manifest.name, "test game");
    assert_eq!(reopened.manifest.kind, ProjectKind::Game);
    assert_eq!(reopened.manifest.template.as_deref(), Some("arcade-canvas"));

    assert!(project.path("src/main.js").is_ok());
    assert!(project.path("../outside").is_err(), "traversal must be refused");
    assert!(project.path("a/../../b").is_err(), "nested traversal must be refused");
    assert!(project.path("C:/abs").is_err(), "absolute paths must be refused");
}

#[test]
fn create_refuses_nonempty_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("existing.txt"), "precious").unwrap();
    let result = StudioProject::create(&root, ProjectManifest::new(ProjectKind::Game, "x"));
    assert!(result.is_err(), "instantiating over user files is data loss");
}

#[test]
fn seed_from_copies_minus_template_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let template = dir.path().join("template");
    std::fs::create_dir_all(template.join("assets")).unwrap();
    std::fs::write(template.join("index.html"), "<html>game</html>").unwrap();
    std::fs::write(template.join("game.json"), "{}").unwrap();
    std::fs::write(template.join("assets/bg.png"), "png").unwrap();

    let root = dir.path().join("proj");
    let project = StudioProject::create(&root, ProjectManifest::new(ProjectKind::Game, "x")).unwrap();
    let written = project.seed_from(&template, &["game.json"]).unwrap();

    assert!(root.join("index.html").exists());
    assert!(root.join("assets/bg.png").exists());
    assert!(!root.join("game.json").exists(), "template manifest does not seed");
    assert!(written.iter().any(|p| p.contains("index.html")));
}

#[test]
fn scan_projects_finds_only_valid() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good");
    StudioProject::create(&good, ProjectManifest::new(ProjectKind::DesignPrototype, "g")).unwrap();
    std::fs::create_dir_all(dir.path().join("not-a-project")).unwrap();
    let found = scan_projects(dir.path());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].manifest.name, "g");
}

#[derive(Deserialize)]
struct TestGalleryManifest {
    title: String,
}

#[test]
fn registry_scans_and_user_level_shadows() {
    let dir = tempfile::tempdir().unwrap();
    let bundled = dir.path().join("bundled");
    let user = dir.path().join("user");
    for (root, id, title) in [(&bundled, "alpha", "bundled alpha"), (&bundled, "beta", "bundled beta"), (&user, "alpha", "USER alpha")] {
        std::fs::create_dir_all(root.join(id)).unwrap();
        std::fs::write(root.join(id).join("manifest.json"), format!(r#"{{"title": "{title}"}}"#)).unwrap();
    }
    // a malformed entry: exists but does not parse
    std::fs::create_dir_all(bundled.join("broken")).unwrap();
    std::fs::write(bundled.join("broken").join("manifest.json"), "not json").unwrap();

    let (b_entries, b_skips) = scan_gallery::<TestGalleryManifest>(&bundled, "manifest.json");
    let (u_entries, _) = scan_gallery::<TestGalleryManifest>(&user, "manifest.json");
    assert_eq!(b_entries.len(), 2);
    assert_eq!(b_skips.len(), 1, "the malformed entry must surface as a skip, never silently vanish");

    let merged = merge_levels(b_entries, u_entries);
    assert_eq!(merged.len(), 2, "user alpha shadows bundled alpha");
    let alpha = merged.iter().find(|e| e.id == "alpha").unwrap();
    assert_eq!(alpha.manifest.title, "USER alpha");
    assert!(alpha.user_level);
    let beta = merged.iter().find(|e| e.id == "beta").unwrap();
    assert!(!beta.user_level);
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_serves_real_files_and_injects_reload_bridge() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<html><head><title>t</title></head><body><h1>hello</h1></body></html>",
    )
    .unwrap();
    std::fs::write(dir.path().join("style.css"), "body{}").unwrap();

    let server = PreviewServer::start().await.unwrap();
    server.mount("proj", dir.path().to_path_buf()).unwrap();

    // Real TCP fetch — not a mock transport.
    let url = server.project_url("proj");
    let body = reqwest_get(&url).await;
    assert!(body.contains("<h1>hello</h1>"), "the real file bytes arrive");
    assert!(body.contains("EventSource"), "the reload bridge is injected into html");

    let css = reqwest_get(&format!("{url}style.css")).await;
    assert_eq!(css, "body{}", "non-html passes through unmodified");

    let missing = reqwest_get_status(&format!("{url}nope.js")).await;
    assert_eq!(missing, 404);

    let traversal = reqwest_get_status(&format!("{}..%2f..%2fetc", server.project_url("proj"))).await;
    assert!(traversal == 403 || traversal == 404, "traversal never serves: {traversal}");

    let state = reqwest_get(&format!("http://127.0.0.1:{}/__studio/state", server.port)).await;
    assert!(state.contains("proj"), "state lists mounted projects");
}

async fn reqwest_get(url: &str) -> String {
    let (_, body) = fetch(url).await;
    String::from_utf8_lossy(&body).to_string()
}

/// A minimal but HONEST HTTP/1.1 response parser: handles both framings
/// a real server uses (content-length and chunked), because parsing the
/// wire wrong is how a test passes against a server that is broken.
fn parse_http(buf: &[u8]) -> (u16, Vec<u8>) {
    let status: u16 = String::from_utf8_lossy(buf)
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let header_end = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(p) => p + 4,
        None => return (status, Vec::new()),
    };
    let headers_text = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
    let body = &buf[header_end..];
    if headers_text.contains("transfer-encoding: chunked") {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < body.len() {
            let line_end = match body[pos..].windows(2).position(|w| w == b"\r\n") {
                Some(p) => pos + p,
                None => break,
            };
            let size_str = String::from_utf8_lossy(&body[pos..line_end]).to_string();
            let size = usize::from_str_radix(size_str.trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let start = line_end + 2;
            if start + size > body.len() {
                break;
            }
            out.extend_from_slice(&body[start..start + size]);
            pos = start + size + 2;
        }
        (status, out)
    } else {
        (status, body.to_vec())
    }
}

async fn fetch(url: &str) -> (u16, Vec<u8>) {
    let url = url.strip_prefix("http://").unwrap();
    let (host, path) = url.split_once('/').unwrap_or((url, ""));
    let path = format!("/{path}");
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    parse_http(&buf)
}

async fn reqwest_get_status(url: &str) -> u16 {
    fetch(url).await.0
}

#[test]
fn pixel_analysis_detects_blank_vs_content() {
    // A blank white frame.
    let blank = vec![255u8; 64 * 64 * 4];
    let stats = analyze_pixels(&blank, 64, 64);
    assert!(stats.blank, "a solid frame is blank");
    assert!(stats.monochrome);

    // A real game frame: gradient sky plus shapes — dozens of colors,
    // because a two-color frame is exactly the clear-plus-one-splat edge
    // the monochrome flag exists to catch.
    let mut content = vec![0u8; 64 * 64 * 4];
    for y in 0..64usize {
        for x in 0..64usize {
            let i = (y * 64 + x) * 4;
            content[i] = (x * 4) as u8; // horizontal gradient
            content[i + 1] = (y * 4) as u8; // vertical gradient
            content[i + 2] = ((x + y) * 2) as u8;
            content[i + 3] = 255;
        }
    }
    let stats = analyze_pixels(&content, 64, 64);
    assert!(!stats.blank, "a gradient frame is content");
    assert!(!stats.monochrome, "a gradient is far from monochrome: {}", stats.unique_colors_estimate);
    assert!(stats.unique_colors_estimate > 8, "rich content buckets richly");
}

// ─── the device frame: honest viewport rendering for the design view ───

#[tokio::test]
async fn device_frame_wraps_loopback_targets_and_refuses_the_outside_world() {
    let server = PreviewServer::start().await.unwrap();

    // A loopback target passes and the iframe is real.
    let url = server.frame_url("http://127.0.0.1:4310/", 390);
    let raw = reqwest_get(&url).await;
    assert!(raw.contains("<iframe"), "the wrapper carries the iframe");
    assert!(raw.contains("width:390px"), "the viewport width is real");

    // An external target is refused — the frame is not an SSRF door.
    let url = server.frame_url("http://example.com/", 390);
    let (status, _) = fetch(&url).await;
    assert_eq!(status, 403, "non-loopback targets are refused");
}

/// The live-reload channel end-to-end: an open SSE stream receives a pulse
/// when the studio pokes — the exact path the desktop wires on turn end.
/// Until the poke existed in the product this test is the channel's proof
/// of life; a bridge nobody pokes is decoration.
#[tokio::test(flavor = "multi_thread")]
async fn poke_reload_reaches_open_sse_stream() {
    let server = PreviewServer::start().await.unwrap();
    let port = server.port;

    // Open the SSE stream over raw TCP — the honest transport again.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
    stream
        .write_all(b"GET /__reload/proj HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
        .await
        .unwrap();

    // Read the headers off, then poke from another task and watch bytes.
    let server = std::sync::Arc::new(server);
    let srv = server.clone();
    let poked = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        srv.poke_reload("proj");
        // And a foreign project — must NOT arrive on this stream.
        srv.poke_reload("other");
    });

    let mut buf = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        let mut chunk = [0u8; 512];
        let n = match tokio::time::timeout(std::time::Duration::from_millis(500), stream.read(&mut chunk)).await {
            Ok(Ok(n)) => n,
            _ => 0,
        };
        if n == 0 {
            if buf.windows(6).any(|w| w == b"reload") {
                break;
            }
            continue;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(6).any(|w| w == b"reload") {
            break;
        }
    }
    let _ = poked.await;
    let text = String::from_utf8_lossy(&buf);
    assert!(
        text.contains("reload"),
        "the poke must reach the open stream as an SSE frame, got: {}",
        &text[..text.len().min(400)]
    );
}
