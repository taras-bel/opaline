//! `opaline serve` — the fleet's HTTP+JSON surface on loopback.
//!
//! Why this exists: integrations that are not Rust processes — editor
//! extensions first among them — cannot open a sqlite store or spawn a
//! driver. They can speak HTTP. The server is READ-ONLY in this slice:
//! fleet state is not secret beyond the local machine (loopback binding),
//! and a read-only API carries no mutation attack surface at all. Action
//! endpoints, when they come, bring a bearer token minted per-instance.
//!
//! Lifecycle discipline: exactly one serve instance owns the port. A
//! second spawn checks whether the occupant answers /health as opaline —
//! if yes it exits quietly (the editor extension spawns serve blindly and
//! relies on exactly this), if no the port is genuinely squatted and that
//! is a loud error.

use anyhow::Context;
use axum::{extract::State, routing::get, Json, Router};
use serde::Serialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

pub const DEFAULT_PORT: u16 = 4701;

#[derive(Clone)]
struct ServeState {
    fleet_root: PathBuf,
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    service: &'static str,
    version: &'static str,
    pid: u32,
}

async fn health() -> Json<Health> {
    Json(Health {
        ok: true,
        service: "opaline-serve",
        version: env!("CARGO_PKG_VERSION"),
        pid: std::process::id(),
    })
}

/// The fleet snapshot is assembled FRESH per request — the store is
/// sqlite on disk shared with the desktop app and CLI writers, and a
/// cached snapshot is a stale snapshot. Reads at this scale are
/// milliseconds; git state probes are the cost and they parallelize
/// trivially if a fleet ever grows big enough to care.
async fn fleet_snapshot(State(state): State<Arc<ServeState>>) -> Result<Json<opaline_fleet::snapshot::FleetSnapshot>, (axum::http::StatusCode, String)> {
    let fleet = opaline_fleet::FleetStore::open(&state.fleet_root)
        .and_then(|f| opaline_fleet::snapshot::assemble(&f))
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(fleet))
}

/// Serve until killed. Returns Err only when the port is squatted by
/// something that is NOT another opaline-serve — the benign collision
/// exits quietly because the extension spawns blindly.
pub async fn serve(port: u16) -> anyhow::Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    // Ownership probe: if the port answers /health as opaline-serve, the
    // fleet surface already exists — this instance has no purpose.
    if let Ok(resp) = reqwest_probe(addr).await {
        if resp {
            eprintln!("[serve] another opaline-serve already owns :{port} — exiting");
            return Ok(());
        }
        anyhow::bail!("port {port} is occupied by a non-opaline service — pass --port");
    }

    // The fleet STORE dir, not the workspaces root — open_fleet returns
    // the latter because its callers create workspaces there; confusing
    // the two once opened an empty stray database and the API went silent.
    let dir = std::env::var("OPALINE_FLEET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| opaline_fleet::store::default_fleet_dir());
    let state = Arc::new(ServeState { fleet_root: dir });
    let app = Router::new()
        .route("/health", get(health))
        .route("/api/fleet", get(fleet_snapshot))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    eprintln!("[serve] opaline fleet api on http://{addr} (pid {})", std::process::id());
    axum::serve(listener, app).await.context("server died")?;
    Ok(())
}

/// Probe whether the port's occupant is opaline-serve. Err means nothing
/// answers as opaline — either nothing listens (the common first-spawn
/// case) or something foreign squats; the caller distinguishes by whether
/// bind then succeeds.
async fn reqwest_probe(addr: SocketAddr) -> Result<bool, ()> {
    let url = format!("http://{addr}/health");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(800))
        .build()
        .map_err(|_| ())?;
    let text = client.get(&url).send().await.map_err(|_| ())?
        .text().await.map_err(|_| ())?;
    Ok(text.contains("opaline-serve"))
}

