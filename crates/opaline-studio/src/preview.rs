//! The preview server: one loopback HTTP server per studio app that
//! multiplexes project files, injects live-reload into HTML responses,
//! and exposes project state as JSON. Why SSE and not websockets: the
//! reload channel is strictly server→client, and SSE is three lines of
//! client code with zero protocol machinery — the humble transport is
//! the correct one when it suffices.

use anyhow::Context;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A mounted project: the id in the URL plus the root on disk. Mounts
/// are explicit — the server never guesses at directories, because a
/// static file server that guesses is a file-disclosure primitive.
#[derive(Clone)]
struct Mount {
    root: PathBuf,
}

#[derive(Clone)]
pub struct PreviewState {
    mounts: Arc<Mutex<HashMap<String, Mount>>>,
    /// Broadcasts a reload pulse per project id. Receivers are the SSE
    /// streams of open preview pages.
    reload_tx: Arc<tokio::sync::broadcast::Sender<String>>,
}

pub struct PreviewServer {
    pub port: u16,
    state: PreviewState,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
}

/// The live-reload bridge injected before </body> of every HTML response.
/// Versioned taps: it reloads the page when the server says the project
/// changed. Nothing else — no mouse tracking, no state syncing, because
/// the preview is a rendering surface, not an application platform.
const RELOAD_BRIDGE: &str = r#"<script>
(function(){
  try {
    var parts = location.pathname.split('/');
    var id = parts[2] || '';
    var es = new EventSource('/__reload/' + id);
    es.onmessage = function(){ location.reload(); };
  } catch(e) {}
})();
</script>
"#;

impl PreviewServer {
    /// Bind port 0 — the OS picks, the GUI reads `.port` back. A studio
    /// preview is infrastructure, not a well-known service; fixed ports
    /// are collisions waiting for a second studio instance.
    pub async fn start() -> anyhow::Result<Self> {
        use axum::{extract::Path as AxPath, response::Response, routing::get, Router};

        let (reload_tx, _) = tokio::sync::broadcast::channel::<String>(64);
        let state = PreviewState {
            mounts: Arc::new(Mutex::new(HashMap::new())),
            reload_tx: Arc::new(reload_tx),
        };

        async fn file(
            axum::extract::State(state): axum::extract::State<PreviewState>,
            AxPath((id, path)): AxPath<(String, String)>,
        ) -> Response {
            serve_file(&state, &id, &path).await
        }
        async fn index(
            axum::extract::State(state): axum::extract::State<PreviewState>,
            AxPath(id): AxPath<String>,
        ) -> Response {
            serve_file(&state, &id, "index.html").await
        }
        // The trailing-slash form is its own route because axum's
        // wildcard does not match an empty path — a project URL ending
        // in / is the natural way to write one, and a 404 there is the
        // server failing its most basic courtesy.
        async fn index_slash(
            axum::extract::State(state): axum::extract::State<PreviewState>,
            AxPath(id): AxPath<String>,
        ) -> Response {
            serve_file(&state, &id, "index.html").await
        }
        async fn reload(
            axum::extract::State(state): axum::extract::State<PreviewState>,
            AxPath(id): AxPath<String>,
        ) -> Response {
            use axum::response::sse::{Event, Sse};
            let mut rx = state.reload_tx.subscribe();
            let mine = id.clone();
            let stream = async_stream::stream! {
                loop {
                    match rx.recv().await {
                        Ok(changed) if changed == mine => {
                            yield Ok::<_, std::convert::Infallible>(Event::default().data("reload"));
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            };
            Sse::new(stream).into_response()
        }
        async fn state_json(
            axum::extract::State(state): axum::extract::State<PreviewState>,
        ) -> axum::Json<serde_json::Value> {
            let mounts = state.mounts.lock().unwrap();
            let ids: Vec<&String> = mounts.keys().collect();
            axum::Json(serde_json::json!({ "projects": ids, "service": "opaline-studio-preview" }))
        }

        use axum::response::IntoResponse;
        let app = Router::new()
            .route("/p/{id}", get(index))
            .route("/p/{id}/", get(index_slash))
            .route("/p/{id}/{*path}", get(file))
            .route("/__reload/{id}", get(reload))
            .route("/__studio/state", get(state_json))
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.context("preview bind")?;
        let port = listener.local_addr()?.port();
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shutdown_flag = shutdown.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    while !shutdown_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                })
                .await;
        });
        Ok(Self { port, state, shutdown })
    }

    /// Mount a project under an id. The id is the URL segment — slug or
    /// nothing, because a mount id with a slash is a path confusion.
    pub fn mount(&self, id: &str, root: PathBuf) -> anyhow::Result<()> {
        if id.contains('/') || id.contains('\\') || id.is_empty() {
            anyhow::bail!("mount id '{id}' is not a slug");
        }
        if !root.is_dir() {
            anyhow::bail!("mount root {} is not a directory", root.display());
        }
        self.state.mounts.lock().unwrap().insert(id.to_string(), Mount { root });
        Ok(())
    }

    pub fn unmount(&self, id: &str) {
        self.state.mounts.lock().unwrap().remove(id);
    }

    pub fn project_url(&self, id: &str) -> String {
        format!("http://127.0.0.1:{}/p/{id}/", self.port)
    }

    /// Signal every open page of this project to reload. Called by the
    /// studio after agent writes or user edits — the watcher discipline
    /// lives in the caller, because the studio knows WHEN content changes
    /// (it made the change) and mtime polling is a guess nobody needs.
    pub fn poke_reload(&self, id: &str) {
        let _ = self.state.reload_tx.send(id.to_string());
    }
}

impl Drop for PreviewServer {
    fn drop(&mut self) {
        self.shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

async fn serve_file(state: &PreviewState, id: &str, path: &str) -> axum::response::Response {
    use axum::response::IntoResponse;
    let root = {
        let mounts = state.mounts.lock().unwrap();
        mounts.get(id).map(|m| m.root.clone())
    };
    let Some(root) = root else {
        return (axum::http::StatusCode::NOT_FOUND, "project not mounted").into_response();
    };
    // Traversal rejection, belt and suspenders: axum's wildcard never
    // yields ".." segments un- percent-decoded, but the decode step is
    // exactly where the classic CVEs live. Normalize and re-check.
    let rel = path.trim_start_matches('/');
    if rel.split('/').any(|seg| seg == "..") {
        return (axum::http::StatusCode::FORBIDDEN, "traversal").into_response();
    }
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let file = root.join(rel);
    if !file.starts_with(&root) {
        return (axum::http::StatusCode::FORBIDDEN, "traversal").into_response();
    }
    let Ok(bytes) = tokio::fs::read(&file).await else {
        return (axum::http::StatusCode::NOT_FOUND, "not found").into_response();
    };
    let mime = mime_for(&file);
    let mut response = axum::response::Response::builder()
        .header("content-type", mime)
        // The preview must never cache — staleness in a studio is the
        // user doubting the machine.
        .header("cache-control", "no-store");
    if mime == "text/html; charset=utf-8" {
        let mut text = String::from_utf8_lossy(&bytes).to_string();
        if let Some(pos) = text.rfind("</body>") {
            text.insert_str(pos, RELOAD_BRIDGE);
        } else {
            text.push_str(RELOAD_BRIDGE);
        }
        response = response.header("content-length", text.len().to_string());
        return response.body(axum::body::Body::from(text)).unwrap_or_else(|_| axum::response::Response::default());
    }
    response.body(axum::body::Body::from(bytes)).unwrap_or_else(|_| axum::response::Response::default())
}

fn mime_for(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "glb" => "model/gltf-binary",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        _ => "application/octet-stream",
    }
}
