//! Agent tool implementations for the opaline runtime.
//!
//! Every capability the model can invoke is a `Tool`: filesystem access,
//! shell execution, content search, and the evidence-retrieval pair that
//! closes the output-cap loop. Tools never decide permissions themselves —
//! they report a `RiskClass` and the runtime's permission engine adjudicates.

pub mod ast_grep;
pub mod child_env;
pub mod process_tree;
pub mod process_inspect;
pub mod who_locks;
pub mod proc_session;
pub mod sandbox_policy;
pub mod egress_proxy;
pub mod native_sandbox;
pub mod sentinel;
pub mod nuclei_scan;
pub mod scope_precheck;
pub mod sec_scan;
pub mod sec_exec;
pub mod sec_lint;
pub mod sec_scan_static;
pub mod sec_static;
pub mod security_scope;

pub mod browser;
pub mod container;
pub mod cqs;
pub mod evidence;
pub mod mcp_client;
pub mod mcp_integrity;
pub mod mcp_setup;
pub mod memory;
pub mod skill;
pub mod skill_lint;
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
    let tools: Vec<Arc<dyn Tool>> = vec![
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
    ];
    // security_scan is off by default in the strongest available sense:
    // it enters the model's catalog only when the user has performed the
    // explicit preload action. Nothing model-controlled can make it appear.
    let mut tools = tools;
    if sec_scan::scan_tool_available() {
        tools.push(Arc::new(sec_scan::SecurityScan));
    }
    // sec_scan (static) is always registered: the native lint layer is
    // part of the binary, so the scan always has something honest to do.
    tools.push(Arc::new(sec_scan_static::SecScanStatic));
    // Terminal sessions are always registered: the pipe-background half
    // is part of the binary, and PTY degrades to an honest error where
    // the OS cannot offer one — never silent absence.
    tools.push(Arc::new(proc_session::tools::TerminalRead));
    tools.push(Arc::new(proc_session::tools::TerminalList));
    tools.push(Arc::new(proc_session::tools::TerminalClose));
    tools.push(Arc::new(proc_session::pty::TerminalOpen));
    tools.push(Arc::new(proc_session::pty::TerminalInput));
    // process_inspect is always registered: file-lock inspection is
    // native in the binary, and port/pid/name degrade to an honest
    // install hint when witr is absent — never silent absence.
    tools.push(Arc::new(process_inspect::ProcessInspect));
    tools
}
