// Measures the source ceiling in the user's exact scenario: continuous
// wheel scroll over a long page — how many frames per second does the
// wire actually deliver?
use opaline_studio::live::{resolve_chromium, spawn_live_browser, LiveCommand, LiveEvent};

#[tokio::test]
async fn screencast_frame_rate_ceiling() {
    let Some(chromium) = resolve_chromium() else {
        eprintln!("SKIP: no chromium");
        return;
    };
    // a very long static page — scroll damage galore
    let mut rows = String::new();
    for i in 0..400 {
        rows.push_str(&format!(
            "<div style='height:40px;background:rgb({},100,200)'>row {i} — текст</div>",
            i % 200
        ));
    }
    let page = format!("<html><body style='margin:0'>{rows}</body></html>");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let body = page.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: text/html; charset=utf-8\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    let (browser, mut events) = spawn_live_browser(&chromium, 1280, 900).await.expect("spawn");
    browser
        .cmd
        .send(LiveCommand::Navigate(format!("http://127.0.0.1:{port}/")))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    while events.try_recv().is_ok() {}
    let start = std::time::Instant::now();
    let scroll_end = start + std::time::Duration::from_secs(3);
    let mut count = 0u32;
    let mut bytes = 0usize;
    let mut first_frame: Option<std::time::Instant> = None;
    while std::time::Instant::now() < scroll_end {
        let _ = browser.cmd.send(LiveCommand::Wheel {
            x: 640.0,
            y: 450.0,
            delta_x: 0.0,
            delta_y: 120.0,
        });
        match tokio::time::timeout(std::time::Duration::from_millis(30), events.recv()).await {
            Ok(Some(LiveEvent::Frame { jpeg })) => {
                if first_frame.is_none() {
                    first_frame = Some(std::time::Instant::now());
                }
                count += 1;
                bytes += jpeg.len();
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => {}
        }
    }
    let span = first_frame.map(|t| t.elapsed().as_secs_f64()).unwrap_or(1.0).max(0.3);
    eprintln!(
        "[rate] {count} frames in {span:.1}s of continuous scrolling = {:.1} fps from SOURCE, avg {}KB/frame",
        count as f64 / span,
        bytes / count.max(1) as usize / 1024
    );
}
