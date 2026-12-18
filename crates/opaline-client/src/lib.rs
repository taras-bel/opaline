//! Client for the OpenCode V2 server API.
//!
//! The wire shapes are derived from `packages/protocol` and `packages/schema`
//! of the upstream checkout: `/api/session` for sessions, per-session
//! `/message`, `/prompt`, `/interrupt`, and the `/api/event` SSE stream.
//! Parsing is deliberately lenient (unknown fields are ignored, optional
//! fields default), because the server adds fields without breaking clients.

pub mod client;
pub mod event;
pub mod media;
pub mod types;

pub use client::{fetch_text, Client};
pub use event::{Event, EventStream};
pub use media::{decode_data_url, mime_for, PromptFile, MAX_ATTACHMENT_BYTES};
pub use types::{
    normalize_path, truncate_utf8, AgentInfo, CommandInfo, ContentPart, ContextUsage, ContextWindow,
    Cursor, Envelope, LocationRef, FileDiff, FsEntry, McpServer, McpStatus, Message, MessageFile,
    MessagesPage, ModelInfo, PermissionRequest, PtyInfo, ProjectInfo, ReferenceInfo,
    PERMISSION_DECISIONS, SessionInfo, SessionTime, SessionsPage, SkillInfo, VcsBranch,
    VcsFileStatus, VcsInfo, WorktreeEntry,
};
