//! Live browser: a persistent headless chromium driven over CDP, so the
//! design panel is a real page — navigate, click through links, scroll,
//! fill forms — instead of a dead pixels-only capture. The process model
//! mirrors the obscura discipline: chromium is an external binary we
//! spawn and own; nothing links into our process.
//!
//! Wire truth (Chrome DevTools Protocol, verified against system Edge):
//! the browser-level websocket comes from the `DevTools listening on
//! ws://...` line chromium prints to STDERR at startup — deterministic,
//! no port race. Targets attach in flatten mode: every page command
//! carries the session id. `Page.startScreencast` streams jpeg frames —
//! and every frame MUST be acked (`Page.screencastFrameAck` with the
//! frame's OWN session id) or the stream silently stops after the first
//! one. Input is `Input.dispatchMouseEvent`/`dispatchKeyEvent` in CSS
//! pixels; at `deviceScaleFactor: 1` image pixels ARE css pixels, which
//! is the same coordinate honesty the annotation doctrine already runs
//! on.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc;

/// Commands the UI sends into the browser. The driver task owns the wire;
/// the UI only ever clones the sender.
#[derive(Debug)]
pub enum LiveCommand {
    Navigate(String),
    Reload,
    /// Pause/resume the frame stream. The annotation doctrine: marks pin
    /// coordinates to the page, so the page must not move under them —
    /// while even one annotation exists the stream freezes, exactly like
    /// the static path's auto-shot freeze. Input still forwards; only
    /// the pixels stop lying.
    SetFrozen(bool),
    /// CSS-pixel viewport. Width rides the design switcher; height is the
    /// panel's — the page scrolls inside for real, so no full-height
    /// capture trickery is ever needed.
    SetViewport { width: u32, height: u32 },
    MouseMove { x: f64, y: f64 },
    MouseDown { x: f64, y: f64 },
    MouseUp { x: f64, y: f64 },
    Wheel { x: f64, y: f64, delta_x: f64, delta_y: f64 },
    /// Text input as characters — the honest path for typeable fields.
    InsertText(String),
    /// Enter/backspace and friends: raw key events carry the key name.
    Key { key: String, code: String, down: bool },
    Shutdown,
}

/// What the browser reports back. Frames are raw JPEG bytes — decoding
/// is the consumer's worker-thread problem, never the wire task's and
/// never the UI thread's.
#[derive(Debug)]
pub enum LiveEvent {
    Frame { jpeg: Vec<u8> },
    /// The page navigated (user click or script) — carries the new url.
    Navigated(String),
    /// Fatal: the browser died or the wire dropped. The panel falls back
    /// to the static path or the honest error card.
    Closed(String),
}

pub struct LiveBrowser {
    pub cmd: mpsc::UnboundedSender<LiveCommand>,
    child: std::process::Child,
    _profile: PathBuf,
}

impl LiveBrowser {
    /// A headless test stub: a real command channel that goes nowhere and
    /// a child that exits immediately. Exists because layout and gesture
    /// logic in the desktop keys on `live.is_some()` — without a stub the
    /// harness can never exercise the live-mode surface, and bugs like
    /// the annotation-eating viewport rematch reproduce only live.
    #[doc(hidden)]
    pub fn stub_for_testing() -> Self {
        let (cmd, _rx) = mpsc::unbounded_channel();
        #[cfg(windows)]
        let child = std::process::Command::new("cmd")
            .args(["/c", "exit", "0"])
            .spawn()
            .expect("stub child");
        #[cfg(not(windows))]
        let child = std::process::Command::new("true").spawn().expect("stub child");
        Self { cmd, child, _profile: PathBuf::new() }
    }
}

impl Drop for LiveBrowser {
    fn drop(&mut self) {
        // The browser is a throwaway renderer — no state worth a graceful
        // shutdown. Kill first, reap always: a zombie chromium holds the
        // profile dir and the debugging port.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Browser resolution: explicit env first, then the system browsers.
/// Edge ships with every Windows, so the live preview works out of the
/// box for the machines this app actually runs on.
pub fn resolve_chromium() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OPALINE_CHROMIUM") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    #[cfg(windows)]
    let candidates: &[&str] = &[
        r#"C:\Program Files\Google\Chrome\Application\chrome.exe"#,
        r#"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"#,
        r#"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"#,
        r#"C:\Program Files\Microsoft\Edge\Application\msedge.exe"#,
    ];
    #[cfg(target_os = "macos")]
    let candidates: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: &[&str] = &[
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ];
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

static CMD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Spawn chromium headless with CDP and drive one page inside it.
/// `spawn` does the process dance synchronously (fast — chromium prints
/// the ws line within a second) and returns the handle plus the event
/// receiver; navigation and everything after rides commands.
/// ASYNC by necessity, not style: the driver task must spawn inside a
/// runtime context, and the caller in the desktop is a UI thread that
/// has none — the original synchronous signature meant 
/// fired outside any reactor and panicked the whole app dead the moment
/// a dev server came alive (the crash on «Запустить dev»). The blocking
/// chromium dance rides spawn_blocking; everything else is true async.
pub async fn spawn_live_browser(
    chromium: &Path,
    width: u32,
    height: u32,
) -> Result<(LiveBrowser, mpsc::UnboundedReceiver<LiveEvent>), String> {
    let chromium = chromium.to_path_buf();
    let (child, ws_url, profile) = tokio::task::spawn_blocking(move || spawn_chromium_sync(&chromium, width, height))
        .await
        .map_err(|e| format!("спавн-задача: {e}"))??;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = mpsc::unbounded_channel();
    let browser = LiveBrowser { cmd: cmd_tx, child, _profile: profile };
    tokio::spawn(drive(ws_url, cmd_rx, evt_tx, width, height));
    Ok((browser, evt_rx))
}

/// The blocking half: process spawn plus the stderr-line wait. Never
/// call this on a runtime worker thread directly — spawn_blocking only.
fn spawn_chromium_sync(chromium: &Path, width: u32, height: u32) -> Result<(std::process::Child, String, PathBuf), String> {
    // Unique per INSTANCE — never per process: two live browsers in one
    // app (tests, workspaces) sharing a profile dir is a chromium lockout
    // where the second browser silently dies or wedges into the first.
    static INSTANCE: AtomicU64 = AtomicU64::new(0);
    let instance = INSTANCE.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let profile = std::env::temp_dir().join(format!("opaline-live-profile-{}-{instance}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    let _ = std::fs::create_dir_all(&profile);
    let mut child = std::process::Command::new(chromium)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--mute-audio",
            "--no-first-run",
            "--no-default-browser-check",
            "--remote-debugging-port=0",
            &format!("--user-data-dir={}", profile.display()),
            &format!("--window-size={width},{height}"),
            "about:blank",
        ])
        .stderr(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("chromium не запустился: {e}"))?;

    // The ws url arrives on stderr exactly once, early. Read with a
    // deadline: a chromium that never prints it is a broken install, and
    // blocking forever on stderr is how panels freeze.
    let stderr = child.stderr.take().ok_or("stderr не захвачен")?;
    let (ws_tx, ws_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if let Some(pos) = line.find("DevTools listening on ") {
                let url = line[pos + "DevTools listening on ".len()..].trim().to_string();
                let _ = ws_tx.send(url);
                // Keep draining: a full stderr pipe can block the child.
                // (Also why stderr must never be simply inherited.)
            }
        }
    });
    let ws_url = ws_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| "chromium не напечатал DevTools-строку за 10с".to_string())?;
    Ok((child, ws_url, profile))
}

type WsSink = futures::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::Message,
>;

async fn ws_send(sink: &mut WsSink, msg: Value) -> Result<(), String> {
    use futures::SinkExt;
    sink.send(tokio_tungstenite::tungstenite::Message::Text(msg.to_string().into()))
        .await
        .map_err(|e| format!("ws send: {e}"))
}

async fn send_cmd(sink: &mut WsSink, session: &str, method: &str, params: Value) -> Result<(), String> {
    let id = CMD_SEQ.fetch_add(1, Ordering::SeqCst);
    let msg = json!({"id": id, "method": method, "params": params, "sessionId": session});
    if std::env::var("OPALINE_CDP_DEBUG").is_ok() {
        eprintln!("[cdp] out #{id} {method} {}", msg["params"]);
    }
    ws_send(sink, msg).await
}

/// The driver: one task owns the websocket both ways. Commands from the
/// UI and frames from the browser interleave on `tokio::select!` — no
/// locks anywhere, the wire is strictly ordered.
async fn drive(
    browser_ws: String,
    mut cmd_rx: mpsc::UnboundedReceiver<LiveCommand>,
    evt_tx: mpsc::UnboundedSender<LiveEvent>,
    width: u32,
    height: u32,
) {
    use futures::StreamExt;
    let ws = match tokio_tungstenite::connect_async(&browser_ws).await {
        Ok((ws, _)) => ws,
        Err(e) => {
            let _ = evt_tx.send(LiveEvent::Closed(format!("cdp соединение: {e}")));
            return;
        }
    };
    let (mut sink, mut stream) = ws.split();

    // Attach to the page target in flatten mode — without flatten the
    // session never receives its own events.
    let id = CMD_SEQ.fetch_add(1, Ordering::SeqCst);
    let _ = ws_send(&mut sink, json!({"id": id, "method": "Target.createTarget", "params": {"url": "about:blank"}})).await;
    let target_id = match wait_response(&mut stream, id).await {
        Some(v) => v.pointer("/result/targetId").and_then(Value::as_str).map(str::to_string),
        None => None,
    };
    let Some(target_id) = target_id else {
        let _ = evt_tx.send(LiveEvent::Closed("Target.createTarget не ответил".into()));
        return;
    };
    let id = CMD_SEQ.fetch_add(1, Ordering::SeqCst);
    let _ = ws_send(
        &mut sink,
        json!({"id": id, "method": "Target.attachToTarget", "params": {"targetId": target_id, "flatten": true}}),
    )
    .await;
    let session = wait_response(&mut stream, id)
        .await
        .and_then(|v| v.pointer("/result/sessionId").and_then(Value::as_str).map(str::to_string));
    let Some(session) = session else {
        let _ = evt_tx.send(LiveEvent::Closed("Target.attachToTarget не ответил".into()));
        return;
    };

    // Page on, viewport honest (DSF 1 — image pixels are css pixels),
    // then the screencast: frames flow as the page draws, no polling.
    // bringToFront is not decoration: backgrounded targets throttle or
    // stop screencast frames entirely — the classic "one frame then
    // silence" is an unfronted target, not a broken wire.
    let _ = send_cmd(&mut sink, &session, "Page.bringToFront", json!({})).await;
    if send_cmd(&mut sink, &session, "Page.enable", json!({})).await.is_err()
        || send_cmd(
            &mut sink,
            &session,
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": width < 600}),
        )
        .await
        .is_err()
        // everyNthFrame MUST stay 1: a static page paints once, and a
        // static throttle can drop that single paint — the panel then
        // shows the pre-navigation page forever. Burst control belongs
        // to the bridge's adaptive coalescing, which drops a frame only
        // when a newer one already waits behind it.
        || send_cmd(&mut sink, &session, "Page.startScreencast", json!({"format": "jpeg", "quality": 75, "everyNthFrame": 1}))
            .await
            .is_err()
    {
        let _ = evt_tx.send(LiveEvent::Closed("cdp инициализация оборвалась".into()));
        return;
    }

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                let r = match cmd {
                    LiveCommand::Navigate(url) => send_cmd(&mut sink, &session, "Page.navigate", json!({"url": url})).await,
                    LiveCommand::Reload => send_cmd(&mut sink, &session, "Page.reload", json!({"ignoreCache": true})).await,
                    LiveCommand::SetFrozen(frozen) => {
                        if frozen {
                            send_cmd(&mut sink, &session, "Page.stopScreencast", json!({})).await
                        } else {
                            send_cmd(&mut sink, &session, "Page.startScreencast", json!({"format": "jpeg", "quality": 75, "everyNthFrame": 1})).await
                        }
                    }
                    LiveCommand::SetViewport { width, height } => {
                        send_cmd(&mut sink, &session, "Emulation.setDeviceMetricsOverride", json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": width < 600})).await
                    }
                    LiveCommand::MouseMove { x, y } => {
                        send_cmd(&mut sink, &session, "Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y})).await
                    }
                    LiveCommand::MouseDown { x, y } => {
                        send_cmd(&mut sink, &session, "Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1})).await
                    }
                    LiveCommand::MouseUp { x, y } => {
                        send_cmd(&mut sink, &session, "Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1})).await
                    }
                    LiveCommand::Wheel { x, y, delta_x, delta_y } => {
                        send_cmd(&mut sink, &session, "Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": delta_x, "deltaY": delta_y})).await
                    }
                    LiveCommand::InsertText(text) => send_cmd(&mut sink, &session, "Input.insertText", json!({"text": text})).await,
                    LiveCommand::Key { key, code, down } => {
                        let t = if down { "rawKeyDown" } else { "keyUp" };
                        send_cmd(&mut sink, &session, "Input.dispatchKeyEvent", json!({"type": t, "key": key, "code": code})).await
                    }
                    LiveCommand::Shutdown => break,
                };
                if r.is_err() {
                    let _ = evt_tx.send(LiveEvent::Closed("cdp команда не ушла — провод оборван".into()));
                    return;
                }
            }
            msg = stream.next() => {
                let Some(Ok(msg)) = msg else {
                    let _ = evt_tx.send(LiveEvent::Closed("cdp провод закрыт браузером".into()));
                    return;
                };
                let text = match msg {
                    tokio_tungstenite::tungstenite::Message::Text(t) => t,
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                if std::env::var("OPALINE_CDP_DEBUG").is_ok() {
                    let kind = v.get("method").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("resp#{}", v.get("id").and_then(Value::as_u64).unwrap_or(0)));
                    let err = v.get("error").map(|e| format!(" ERROR: {e}")).unwrap_or_default();
                    eprintln!("[cdp] {kind}{err}");
                }
                match v.get("method").and_then(Value::as_str) {
                    Some("Page.screencastFrame") => {
                        // Ack FIRST — the stream stalls hard without it —
                        // then forward the jpeg. Drop freely when the UI
                        // lags: stale frames are worse than missing ones.
                        if let Some(sess) = v.pointer("/params/sessionId").and_then(Value::as_u64) {
                            let _ = send_cmd(&mut sink, &session, "Page.screencastFrameAck", json!({"sessionId": sess})).await;
                        }
                        if let Some(data) = v.pointer("/params/data").and_then(Value::as_str) {
                            use base64::Engine;
                            if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) {
                                let _ = evt_tx.send(LiveEvent::Frame { jpeg });
                            }
                        }
                    }
                    Some("Page.frameNavigated") => {
                        if let Some(url) = v.pointer("/params/frame/url").and_then(Value::as_str) {
                            if !url.starts_with("chrome") && url != "about:blank" {
                                let _ = evt_tx.send(LiveEvent::Navigated(url.to_string()));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Await one command response, discarding interleaved events — legal at
/// attach time because nothing else is flowing yet (no screencast, no
/// input). Never use this after the stream opens.
async fn wait_response<S>(stream: &mut S, id: u64) -> Option<Value>
where
    S: futures::Stream<Item = Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    use futures::StreamExt;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(10);
    loop {
        let msg = tokio::time::timeout_at(deadline, stream.next()).await.ok()??;
        let Ok(tokio_tungstenite::tungstenite::Message::Text(t)) = msg else { continue };
        let v = serde_json::from_str::<Value>(&t).ok()?;
        if v.get("id").and_then(Value::as_u64) == Some(id) {
            return Some(v);
        }
    }
}
