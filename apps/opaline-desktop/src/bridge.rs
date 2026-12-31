//! The bridge between the async agent runtime and cpui's synchronous,
//! frame-driven world.
//!
//! Fleet edition: drivers run in parallel across workspaces, so events can
//! no longer flow through one implicit channel — every event is tagged
//! with the workspace and session it belongs to, and all of them share a
//! single app-lifetime channel. A background workspace's finished turn is
//! a state change in the sidebar, not a leak into whatever transcript
//! happens to be open.

use opaline_core::{PermissionHandler, RuntimeEvent};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// One permission question awaiting the human's click.
pub struct PermissionRequest {
    pub tool: String,
    pub explanation: String,
    /// The complete tool arguments — the card renders the full command /
    /// full JSON, because deciding from the 200-char summary is how a
    /// hidden tail rides an allow click (O3-01).
    pub args: serde_json::Value,
    responder: Mutex<Option<oneshot::Sender<bool>>>,
}

impl PermissionRequest {
    /// In-crate test constructor: a request wired to a real oneshot, so
    /// answering it is observable end-to-end.
    #[allow(dead_code)]
    pub(crate) fn for_test(tool: &str) -> (std::sync::Arc<Self>, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        (
            std::sync::Arc::new(PermissionRequest {
                tool: tool.into(),
                explanation: "test question".into(),
                args: serde_json::json!({"command": "git push --force origin main"}),
                responder: Mutex::new(Some(tx)),
            }),
            rx,
        )
    }

    pub fn answer(&self, granted: bool) {
        if let Some(tx) = self.responder.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            let _ = tx.send(granted);
        }
    }
}

/// Events drained by the app each frame. Every variant carries the
/// workspace and session it belongs to — the app decides whether it
/// updates the visible transcript, a background activity indicator, or
/// nothing at all (a dead session's tail events).
pub enum GuiEvent {
    Runtime {
        workspace: String,
        session: String,
        event: RuntimeEvent,
    },
    Permission {
        workspace: String,
        session: String,
        request: Arc<PermissionRequest>,
    },
    /// The runtime task ended (error or shutdown).
    RuntimeEnded {
        workspace: String,
        session: String,
        error: Option<String>,
    },
    /// Ship-state refresh for a workspace — computed off-thread because
    /// git subprocesses and forge HTTP have no business on the frame clock.
    Ship {
        workspace: String,
        state: Box<opaline_fleet::ship::ShipState>,
    },
    /// A direct ship action (pull latest, merge) finished — success or
    /// the error text, either way the inspector re-reads.
    ShipActionDone {
        workspace: String,
        outcome: Result<(), String>,
    },
    /// The MCP mount for this pair finished warming in the background
    /// (O6-02 bullet 5): the driver build that deferred rather than
    /// freeze the UI thread on a cold handshake may retry now. Stale
    /// by design the moment the user navigates — the drain validates
    /// currency before re-entering the build.
    ToolsReady {
        workspace: String,
        session: String,
    },
}

pub struct GuiPermissionHandler {
    pub requests: std_mpsc::Sender<GuiEvent>,
    pub workspace: String,
    pub session: String,
    pub wake: Box<dyn Fn() + Send + Sync>,
}

#[async_trait::async_trait]
impl PermissionHandler for GuiPermissionHandler {
    async fn ask(&self, tool: &str, explanation: &str, args: &serde_json::Value) -> bool {
        let (tx, rx) = oneshot::channel();
        let request = Arc::new(PermissionRequest {
            tool: tool.to_string(),
            explanation: explanation.to_string(),
            args: args.clone(),
            responder: Mutex::new(Some(tx)),
        });
        if self
            .requests
            .send(GuiEvent::Permission {
                workspace: self.workspace.clone(),
                session: self.session.clone(),
                request,
            })
            .is_err()
        {
            return false; // UI gone — safest answer is no
        }
        (self.wake)();
        rx.await.unwrap_or(false)
    }
}

/// Spawn the forwarder for one driver: tokio unbounded receiver → the
/// shared app channel, each event tagged. Takes the runtime's handle
/// explicitly — callers run on the UI thread, where `tokio::spawn` alone
/// would find no reactor.
pub fn spawn_forwarder(
    handle: &tokio::runtime::Handle,
    mut events: tokio::sync::mpsc::UnboundedReceiver<RuntimeEvent>,
    sink: std_mpsc::Sender<GuiEvent>,
    workspace: String,
    session: String,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    handle.spawn(async move {
        while let Some(event) = events.recv().await {
            if sink
                .send(GuiEvent::Runtime {
                    workspace: workspace.clone(),
                    session: session.clone(),
                    event,
                })
                .is_err()
            {
                return; // window closed
            }
            wake();
        }
        let _ = sink.send(GuiEvent::RuntimeEnded {
            workspace,
            session,
            error: None,
        });
        wake();
    });
}
