//! The bridge between the async agent runtime and cpui's synchronous,
//! frame-driven world.
//!
//! Three channels, three directions:
//! - user input flows IN through `ConversationControl` (unbounded, sync-safe)
//! - runtime events flow OUT: tokio unbounded → forwarder task → std mpsc,
//!   drained by the app each frame; every forwarded event wakes the UI
//! - permission requests travel a dedicated pair: the handler parks a
//!   oneshot responder in the request, the app's dialog resolves it

use opaline_core::{PermissionHandler, RuntimeEvent};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// One permission question awaiting the human's click.
pub struct PermissionRequest {
    pub tool: String,
    pub explanation: String,
    responder: Mutex<Option<oneshot::Sender<bool>>>,
}

impl PermissionRequest {
    pub fn answer(&self, granted: bool) {
        if let Some(tx) = self.responder.lock().unwrap().take() {
            let _ = tx.send(granted);
        }
    }
}

/// Events drained by the app each frame.
pub enum GuiEvent {
    Runtime(RuntimeEvent),
    Permission(Arc<PermissionRequest>),
    /// The runtime task ended (error or shutdown).
    RuntimeEnded(Option<String>),
}

pub struct GuiPermissionHandler {
    pub requests: std_mpsc::Sender<Arc<PermissionRequest>>,
    pub wake: Box<dyn Fn() + Send + Sync>,
}

#[async_trait::async_trait]
impl PermissionHandler for GuiPermissionHandler {
    async fn ask(&self, tool: &str, explanation: &str, _args: &serde_json::Value) -> bool {
        let (tx, rx) = oneshot::channel();
        let request = Arc::new(PermissionRequest {
            tool: tool.to_string(),
            explanation: explanation.to_string(),
            responder: Mutex::new(Some(tx)),
        });
        if self.requests.send(request).is_err() {
            return false; // UI gone — safest answer is no
        }
        (self.wake)();
        rx.await.unwrap_or(false)
    }
}

/// Spawn the forwarder: tokio unbounded receiver → std mpsc sender, waking
/// the UI on every batch. Returns the receiver the app drains per frame.
/// Takes the runtime's handle explicitly — callers run on the UI thread,
/// where `tokio::spawn` alone would find no reactor.
pub fn spawn_forwarder(
    handle: &tokio::runtime::Handle,
    mut events: tokio::sync::mpsc::UnboundedReceiver<RuntimeEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> std_mpsc::Receiver<GuiEvent> {
    let (tx, rx) = std_mpsc::channel();
    handle.spawn(async move {
        while let Some(event) = events.recv().await {
            if tx.send(GuiEvent::Runtime(event)).is_err() {
                return; // window closed
            }
            wake();
        }
        let _ = tx.send(GuiEvent::RuntimeEnded(None));
        wake();
    });
    rx
}
