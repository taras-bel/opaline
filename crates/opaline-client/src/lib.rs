//! Client for the OpenCode V2 server API.
//!
//! The wire shapes are derived from `packages/protocol` and `packages/schema`
//! of the upstream checkout: `/api/session` for sessions, per-session
//! `/message`, `/prompt`, `/interrupt`, and the `/api/event` SSE stream.
//! Parsing is deliberately lenient (unknown fields are ignored, optional
//! fields default), because the server adds fields without breaking clients.

pub mod client;
pub mod event;
pub mod types;

pub use client::Client;
pub use event::{Event, EventStream};
pub use types::{
    normalize_path, ContentPart, ContextUsage, ContextWindow, Cursor, Envelope, LocationRef,
    Message, MessagesPage, ProjectInfo, SessionInfo, SessionTime, SessionsPage, WorktreeEntry,
};
