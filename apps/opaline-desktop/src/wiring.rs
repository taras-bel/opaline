//! Driver lifecycle: wiring the tokio runtime into the frame loop,
//! per-session drivers, transcript reconstruction.
//!
//! Implemented as `impl OpalineApp` blocks — the methods are the app's,
//! this module just keeps them out of the rendering code.

use crate::app::{now_id, system_prompt, OpalineApp};
use crate::bridge::{spawn_forwarder, GuiPermissionHandler};
use crate::transcript::{append_historical, DisplayItem};
use cpui::Ui;
use opaline_core::config::ProviderEntry;
use opaline_core::{AgentRuntime, PermissionEngine, SessionStore};
use opaline_providers::Usage;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;

/// App-lifetime infrastructure. Drivers come and go with sessions; the
/// tokio runtime and store are shared. `events`/`permission_rx` are swapped
/// on every session switch — each driver gets its own channels so a
/// winding-down previous turn can never leak events into the freshly
/// opened transcript.
pub struct Wiring {
    pub tokio: tokio::runtime::Runtime,
    pub store: opaline_storage::Store,
    pub engine: PermissionEngine,
    pub events: std_mpsc::Receiver<crate::bridge::GuiEvent>,
    pub permission_rx: std_mpsc::Receiver<Arc<crate::bridge::PermissionRequest>>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

impl OpalineApp {
    pub(crate) fn ensure_wiring(&mut self, ui: &mut Ui<'_>) {
        if self.wiring.is_some() || self.startup_failed {
            return;
        }
        let waker = ui.waker();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker.wake());

        let workspace = self.workspace.clone();
        let result = (|| -> anyhow::Result<Wiring> {
            let tokio_rt = tokio::runtime::Runtime::new()?;
            let store = opaline_storage::Store::open(&workspace)?;
            let (_etx, events_rx) = tokio::sync::mpsc::unbounded_channel();
            let (_ptx, perm_rx) = std_mpsc::channel();
            let events = spawn_forwarder(tokio_rt.handle(), events_rx, wake.clone());
            Ok(Wiring {
                tokio: tokio_rt,
                store,
                engine: PermissionEngine::new(self.mode),
                events,
                permission_rx: perm_rx,
                wake,
            })
        })();
        match result {
            Ok(wiring) => {
                self.wiring = Some(wiring);
                self.start_or_resume();
            }
            Err(e) => {
                self.startup_failed = true;
                self.items.push(DisplayItem::System { text: format!("startup failed: {e:#}") });
            }
        }
    }

    /// Startup policy: resume the most recent session when one exists —
    /// the app remembers — else start fresh. Without a viable provider the
    /// session is still created (the transcript is viewable) but the driver
    /// is not started; the onboarding state shows instead.
    fn start_or_resume(&mut self) {
        let existing = self
            .wiring
            .as_ref()
            .and_then(|w| SessionStore::new(w.store.clone()).list_sessions().ok())
            .and_then(|mut list| if list.is_empty() { None } else { Some(list.remove(0)) });
        match existing {
            Some(summary) => {
                let id = summary.id;
                self.switch_session(id);
            }
            None => self.new_session(),
        }
    }

    pub(crate) fn new_session(&mut self) {
        let id = format!("gui-{}", now_id());
        self.items.clear();
        self.switch_session(id);
    }

    /// Start a driver for `session_id` (creating the row if needed), wire
    /// its channels into the app, and rebuild the transcript from storage.
    /// Any previous driver winds down on its own: its inbox closes when the
    /// old control drops, and its events die in the replaced channels.
    pub(crate) fn switch_session(&mut self, session_id: String) {
        let Some(wiring) = &mut self.wiring else { return };
        let sessions = SessionStore::new(wiring.store.clone());

        // The session's own selection wins over the app default — resume
        // continues with what the user last picked.
        let persisted = sessions
            .selection(&session_id)
            .ok()
            .flatten()
            // A session created before any provider existed carries empty
            // strings — treat them as absent, not as a choice.
            .filter(|(p, m)| !p.is_empty() && !m.is_empty());
        let selection = persisted.or_else(|| {
            self.config
                .default_selection()
                .map(|(p, m)| (p.id.clone(), m))
        });

        let (provider_id, model) = match &selection {
            Some((p, m)) => (p.clone(), m.clone()),
            None => (String::new(), String::new()),
        };
        let _ = sessions.create_session_full(
            &session_id,
            &self.workspace.display().to_string(),
            &model,
            &provider_id,
            crate::app::mode_name(self.mode),
        );
        // Effort rides the session row like the model does — a resume
        // rebuilds the driver with the same reasoning budget the user left.
        // The row wins when it knows; otherwise the session inherits what
        // the selector currently says — same rule as the permission mode,
        // so a fresh session feels continuous rather than reset. Resolved
        // after the row exists: an UPDATE before the INSERT affects nothing.
        let row_effort = sessions.effort(&session_id).ok().flatten().unwrap_or_default();
        let effort = if row_effort.is_empty() { self.effort.clone() } else { row_effort.clone() };
        // The effective choice is always persisted — an inherited effort
        // the row never knew is written back, so what the driver runs and
        // what the row remembers can never silently diverge.
        if effort != row_effort {
            let _ = sessions.update_effort(&session_id, &effort);
        }
        self.effort = effort.clone();
        self.effort_in_driver = effort.clone();

        // Fresh channels for the fresh driver — even when no provider is
        // available, so a later provider fix starts cleanly.
        let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (perm_tx, perm_rx) = std_mpsc::channel();
        wiring.events = spawn_forwarder(wiring.tokio.handle(), events_rx, wiring.wake.clone());
        wiring.permission_rx = perm_rx;

        self.control = None;
        let provider_entry = self.config.provider(&provider_id).cloned();
        if let Some(entry) = provider_entry {
            if let Some(provider) = build_provider(&entry) {
                let handler = Arc::new(GuiPermissionHandler {
                    requests: perm_tx,
                    wake: Box::new({
                        let wake = wiring.wake.clone();
                        move || wake()
                    }),
                });
                let runtime = Arc::new(
                    AgentRuntime::new(
                        provider,
                        opaline_tools::default_tools(),
                        wiring.store.clone(),
                        wiring.engine.clone(),
                        handler,
                        model.clone(),
                        self.workspace.clone(),
                    )
                    .with_effort(if effort.is_empty() { None } else { Some(effort.clone()) }),
                );
                let session_for_driver = session_id.clone();
                let mode = self.mode;
                // `run` only spawns and returns — block_on is instant here.
                let (control, _handle) = wiring
                    .tokio
                    .block_on(async move { runtime.run(session_for_driver, system_prompt(mode), events_tx).await });
                self.control = Some(control);
            }
        }

        self.session_id = session_id.clone();
        self.selection = selection;
        self.pending_permission = None;
        self.turn_active = false;
        self.usage = Usage::default();
        // The queue lives inside the driver, which switching replaces —
        // keeping the strip across sessions would promise work the new
        // driver never heard of.
        self.queued.clear();
        self.rebuild_transcript(&session_id);
        self.refresh_sessions();
    }

    /// The user picked a different provider/model for the current session:
    /// persist it on the row and rebuild the driver. History survives — it
    /// lives in the database, not in the driver.
    pub(crate) fn apply_selection(&mut self, provider_id: String, model: String) {
        if self.session_id.is_empty() {
            return;
        }
        if let Some(wiring) = &self.wiring {
            let sessions = SessionStore::new(wiring.store.clone());
            let _ = sessions.update_selection(&self.session_id, &provider_id, &model);
        }
        let id = self.session_id.clone();
        // Persist the pick before the rebuild reads it back.
        if let Some(wiring) = &self.wiring {
            let sessions = SessionStore::new(wiring.store.clone());
            let _ = sessions.update_selection(&id, &provider_id, &model);
        }
        self.selection = Some((provider_id, model));
        let session = self.session_id.clone();
        self.switch_session(session);
    }

    /// Effort change: the driver rebuilds because the wire parameter is
    /// baked into the runtime, not per-call. Same reasoning as model
    /// changes — history survives in the database either way.
    pub(crate) fn apply_effort(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        let session = self.session_id.clone();
        self.switch_session(session);
    }

    /// Rebuilding the transcript from persisted messages is what makes
    /// session switching and crash recovery the same code path.
    fn rebuild_transcript(&mut self, session_id: &str) {
        self.items.clear();
        let Some(wiring) = &self.wiring else { return };
        let sessions = SessionStore::new(wiring.store.clone());
        let messages = sessions.load_messages(session_id).unwrap_or_default();
        if messages.is_empty() {
            self.items.push(DisplayItem::System { text: format!("сессия {session_id} — пусто, начните диалог") });
            return;
        }
        for message in &messages {
            append_historical(&mut self.items, message);
        }
        self.items.push(DisplayItem::System { text: "— история восстановлена из базы —".into() });
        self.scroll_needed = true;
    }

    pub(crate) fn refresh_sessions(&mut self) {
        if let Some(wiring) = &self.wiring {
            self.sessions = SessionStore::new(wiring.store.clone())
                .list_sessions()
                .unwrap_or_default();
            if !self.session_id.is_empty() {
                self.spill_stats = opaline_storage::evidence::EvidenceStore::new(wiring.store.clone())
                    .stats(&self.session_id)
                    .unwrap_or((0, 0));
            }
        }
    }
}

/// Build the live provider for a config entry through the registry's wire
/// names. Returns None when the entry lacks what its wire needs (a key for
/// anthropic/gemini).
fn build_provider(entry: &ProviderEntry) -> Option<Arc<dyn opaline_providers::Provider>> {
    opaline_providers::registry::build(
        crate::settings::kind_wire_name(entry.kind),
        &entry.base_url,
        entry.api_key.as_deref(),
    )
}
