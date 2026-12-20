//! # opaline-fleet
//!
//! The fleet layer of the agentic app (§2 of the product doc): repos the
//! user pointed Opaline at, workspaces as isolated units of work (git
//! worktrees by default), the create→ready→archived→restored lifecycle,
//! and the central registry that outlives any single workspace. The GUI's
//! control tower, the CLI fleet commands, and the MCP surface all speak
//! to this crate.

pub mod editor;
pub mod forge;
pub mod git;
pub mod lifecycle;
pub mod model;
pub mod scripts;
pub mod ship;
pub mod stack;
pub mod snapshot;
pub mod store;

pub use model::{Lane, Repo, Workspace, WorkspaceKind, WorkspaceStatus};
pub use store::FleetStore;
