//! Live-browser mechanism tests against real chromium. Honest-skip
//! discipline: no chromium binary on the machine means the test reports
//! green without proving anything — a fast green run is meaningless.

use opaline_studio::live::{resolve_chromium, spawn_live_browser, LiveCommand, LiveEvent};

/// Two linked pages on a loopback server — the smallest honest web.
async fn serve_two_pages() -> String {
    use axum::{routing::get, Router};
    let app = Router::new()
        .route(
            "/",
            get(|| async {
                axum::response::Html(
                    "<!doctype html><html><body style='margin:0'>\
                     <a id='go' href='/two' style='display:block;padding:30px;background:#3366ff;color:white'>GO TWO</a>\
                     <div style='height:2000px'>tall page for scroll truth</div>\
                     </body></html>",
                )
            }),
        )
        .route("/two", get(|| async { axum::response::Html("<!doctype html><html><body>PAGE TWO</body></html>") }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    format!("http://{addr}/")
}

#[tokio::test]
async fn browser_spawns_streams_frames_and_clicks_through() {
    let Some(chromium) = resolve_chromium() else {
        eprintln!("SKIP: no chromium on this machine");
        return;
    };
    let base = serve_two_pages().await;
    let (browser, mut events) = spawn_live_browser(&chromium, 800, 600).await.expect("browser spawns");
    browser.cmd.send(LiveCommand::Navigate(base.clone())).unwrap();

    // Collect with a deadline: frames must flow, then the click must
    // navigate. Generous but finite — a hung wire is a failure, never
    // a freeze of the suite.
    let mut frames = 0usize;
    let mut initial_nav = false;
    let mut frame_after_load = false;
    let mut navigated_to_two = false;
    let mut post_nav_frames = 0usize;
    let mut clicked = false;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(25);
    while tokio::time::Instant::now() < deadline {
        let ev = match tokio::time::timeout(tokio::time::Duration::from_secs(5), events.recv()).await {
            Ok(Some(ev)) => ev,
            // Channel closed: the browser died — waiting longer is hopeless.
            Ok(None) => break,
            // Recv starvation is NOT death: on a loaded CI runner the gaps
            // between event bursts legitimately exceed five seconds, and
            // treating starvation as the end flaked this test red with the
            // input never even dispatched. The deadline is the real bound.
            Err(_) => continue,
        };
        match ev {
            LiveEvent::Frame { jpeg } => {
                // JPEG magic — a corrupt frame stream is not a frame stream.
                assert!(jpeg.len() > 500 && jpeg[0] == 0xFF && jpeg[1] == 0xD8, "frame is real jpeg, got {} bytes", jpeg.len());
                frames += 1;
                if initial_nav {
                    frame_after_load = true;
                }
                if frame_after_load && !clicked {
                    clicked = true;
                    // The link's padded box covers (50, 50) by construction.
                    browser.cmd.send(LiveCommand::MouseMove { x: 50.0, y: 50.0 }).unwrap();
                    browser.cmd.send(LiveCommand::MouseDown { x: 50.0, y: 50.0 }).unwrap();
                    browser.cmd.send(LiveCommand::MouseUp { x: 50.0, y: 50.0 }).unwrap();
                }
                if navigated_to_two {
                    post_nav_frames += 1;
                    if post_nav_frames >= 1 {
                        break;
                    }
                }
            }
            LiveEvent::Navigated(url) => {
                if url.ends_with("/two") {
                    navigated_to_two = true;
                } else {
                    initial_nav = true;
                }
            }
            LiveEvent::Closed(why) => panic!("browser closed unexpectedly: {why}"),
        }
    }
    assert!(frames >= 1, "at least the first paint arrives, got {frames}");
    assert!(clicked, "the click was dispatched");
    assert!(navigated_to_two, "clicking the link navigated to /two — the panel is a real page");
    assert!(post_nav_frames >= 1, "frames keep flowing after navigation — the stream is alive");
}

#[tokio::test]
async fn wheel_scrolls_the_page_for_real() {
    let Some(chromium) = resolve_chromium() else {
        eprintln!("SKIP: no chromium on this machine");
        return;
    };
    let base = serve_two_pages().await;
    let (browser, mut events) = spawn_live_browser(&chromium, 800, 600).await.expect("browser spawns");
    browser.cmd.send(LiveCommand::Navigate(base)).unwrap();

    // Scrolling is the user's core complaint — a live page has no fold.
    // The assertion that proves it: frames arrive on damage, so wheeling
    // down a 2000px page MUST produce frames that a static page never
    // emits. Count frames strictly after the wheel.
    //
    // The readiness gate must not depend on event ORDERING: nothing
    // guarantees the first damage frame lands after the Navigated event —
    // on a fast headless renderer the initial paint completes before the
    // navigation commit is delivered, and waiting for a post-load frame
    // that never comes times the test out. ANY frame proves the
    // compositor is alive; once both that and the navigation have been
    // seen, the wheel is legal input.
    let mut loaded = false;
    let mut saw_frame = false;
    let mut wheeled = false;
    let mut post_wheel_frames = 0usize;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let ev = match tokio::time::timeout(tokio::time::Duration::from_secs(5), events.recv()).await {
            Ok(Some(ev)) => ev,
            // Channel closed: the browser died — waiting longer is hopeless.
            Ok(None) => break,
            // Recv starvation is NOT death: on a loaded CI runner the gaps
            // between event bursts legitimately exceed five seconds, and
            // treating starvation as the end flaked this test red with the
            // input never even dispatched. The deadline is the real bound.
            Err(_) => continue,
        };
        match ev {
            LiveEvent::Frame { .. } => {
                saw_frame = true;
                if wheeled {
                    post_wheel_frames += 1;
                    if post_wheel_frames >= 1 {
                        break;
                    }
                } else if loaded {
                    wheeled = true;
                    browser.cmd.send(LiveCommand::Wheel { x: 400.0, y: 300.0, delta_x: 0.0, delta_y: 800.0 }).unwrap();
                }
            }
            LiveEvent::Navigated(_) => {
                loaded = true;
                if saw_frame && !wheeled {
                    wheeled = true;
                    browser.cmd.send(LiveCommand::Wheel { x: 400.0, y: 300.0, delta_x: 0.0, delta_y: 800.0 }).unwrap();
                }
            }
            LiveEvent::Closed(why) => panic!("browser closed unexpectedly: {why}"),
        }
    }
    assert!(wheeled, "the wheel was dispatched after load");
    assert!(post_wheel_frames >= 1, "the wheel caused scroll damage ({post_wheel_frames} frames) — the page scrolls for real");
}
