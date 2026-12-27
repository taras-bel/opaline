//! Agent tool implementations for the opaline runtime.
//!
//! Every capability the model can invoke is a `Tool`: filesystem access,
//! shell execution, content search, and the evidence-retrieval pair that
//! closes the output-cap loop. Tools never decide permissions themselves —
//! they report a `RiskClass` and the runtime's permission engine adjudicates.

pub mod ast_grep;
pub mod child_env;
pub mod process_tree;
pub mod sandbox_policy;

/// The sandbox workspace-mount decision, exported for the permission
/// layer's honesty note (which workspace mode the sandboxed command
/// would run under). The shell module's own name is the truth; this
/// alias exists at the crate root because permission.rs is a consumer,
/// not a tools-internal peer.
pub use shell::workspace_mount_ro as shell_workspace_mount_ro_public;
pub mod browser;
pub mod container;
pub mod cqs;
pub mod evidence;
pub mod mcp_client;
pub mod memory;
pub mod skill;
pub mod todo;
pub mod framework;
pub mod fs;
pub mod search;
pub mod shell;

pub use framework::{cap_output, error_output, render, RiskClass, Tool, ToolContext, ToolOutput};
pub use sandbox_policy::{effective_shell_profile, user_sandbox_policy, EgressDecision, SandboxEgressPolicy, SandboxPolicy, ShellProfile};
pub use shell::classify_command;

use std::sync::Arc;

/// The default M1 toolset in registration order.
pub fn default_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(fs::ReadFile),
        Arc::new(fs::WriteFile),
        Arc::new(fs::EditFile),
        Arc::new(fs::ListDir),
        Arc::new(shell::Shell::default()),
        Arc::new(search::Grep),
        Arc::new(search::Glob),
        Arc::new(evidence::EvidenceFetch),
        Arc::new(evidence::EvidenceSearch),
        Arc::new(browser::BrowserFetch),
        Arc::new(browser::BrowserScreenshot),
        Arc::new(browser::BrowserEval),
        Arc::new(container::Container),
        Arc::new(cqs::CodeSearch),
        Arc::new(cqs::CodeGather),
        Arc::new(cqs::CodeImpact),
        Arc::new(ast_grep::AstSearch),
        Arc::new(ast_grep::AstReplace),
    ]
}
