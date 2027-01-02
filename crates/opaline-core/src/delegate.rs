//! The mentor-mode delegation tool — the inverse topology of the
//! consult-mentor. Here the strong model is the DRIVER: it talks to the
//! user, decomposes the work, and hands execution to the ward through
//! `delegate`. The ward is the hands; the mentor never writes.
//!
//! What makes this different from the subagent, point by point:
//!
//! - **The ward session is FIXED (`<session>-ward`), not unique per
//!   call** — `run_delegated` resumes it, so the ward remembers its own
//!   work and its own mistakes across delegations. A goldfish ward would
//!   redo, re-break and re-apologize forever; memory is what makes the
//!   topology worth having.
//! - **The ward carries the FULL toolset minus delegation** — it is the
//!   execution layer, write_file and shell included, unlike the
//!   exploration-flavored subagent child. Depth is still structural:
//!   the ward simply never receives `delegate` or `task`.
//! - **The ward's provider is its own** — the intended split is a strong
//!   cloud brain driving a cheap local executor, which is the entire
//!   economic point of the mode. The mentor's provider never enters the
//!   ward's wiring.
//! - Same oracle as the subagent for interruption: awaited on the
//!   mentor's tool future, so dropping the turn drops the ward with it.

use crate::agent::AgentRuntime;
use crate::permission::PermissionEngine;
use crate::session::SessionStore;
use opaline_providers::{Provider, ToolSpec};
use opaline_storage::Store;
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

pub const DELEGATE_TOOL_NAME: &str = "delegate";

/// The ward's behavioral contract — different from the subagent's
/// one-shot addendum because the relationship is continuing: the ward
/// will meet the mentor again with the memory of this work intact.
const WARD_ADDENDUM: &str = "\n\nYou are the EXECUTOR in a mentor-driven session. \
A senior engineer delegates work to you one instruction at a time; you never see the user. \
Your session persists across instructions — you remember your own earlier work, so build on it, do not redo it. \
Work autonomously to completion — there is nobody to ask questions; make reasonable assumptions and state them. \
Your final message is the report the mentor judges: what you changed (exact paths), how you verified it, \
what remains or went wrong. Not a narration of steps — findings and evidence.";

/// Everything needed to construct the ward runtime — assembled by the
/// wiring once, the tool itself a thin shell over the factory.
pub struct DelegateTool {
    provider: Arc<dyn Provider>,
    /// The ward's toolset — the full execution set minus delegation,
    /// assembled by the wiring; depth-1 is structural.
    tools: Vec<Arc<dyn Tool>>,
    store: Store,
    permissions: PermissionEngine,
    handler: Arc<dyn crate::agent::PermissionHandler>,
    model: String,
    provider_id: String,
    workspace: PathBuf,
    system_prompt: String,
    hooks: crate::hooks::HookSet,
    /// The ward provider entry's declared context budget (see
    /// ProviderEntry::context_window_tokens) — the ward runtime is built
    /// per delegation inside execute(), so the budget rides the tool.
    context_window_bytes: Option<usize>,
    /// O5-02 delegation budget applied to the ward on every delegation.
    budget: crate::agent::DelegationBudget,
}

impl DelegateTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        store: Store,
        permissions: PermissionEngine,
        handler: Arc<dyn crate::agent::PermissionHandler>,
        model: String,
        provider_id: String,
        workspace: PathBuf,
        system_prompt: String,
        hooks: crate::hooks::HookSet,
    ) -> Self {
        DelegateTool {
            provider,
            tools,
            store,
            permissions,
            handler,
            model,
            provider_id,
            workspace,
            system_prompt: format!("{system_prompt}{WARD_ADDENDUM}"),
            hooks,
            context_window_bytes: None,
            budget: crate::agent::DelegationBudget::default(),
        }
    }

    /// The ward provider's declared context budget, applied to every
    /// ward runtime this tool constructs.
    pub fn with_context_window_opt(mut self, bytes: Option<usize>) -> Self {
        self.context_window_bytes = bytes;
        self
    }

    /// O5-02: the assembly attaches real token/wall budgets here — the
    /// ward is exactly the "two weak local models burn hours" case the
    /// budget exists for.
    pub fn with_delegation_budget(mut self, budget: crate::agent::DelegationBudget) -> Self {
        self.budget = budget;
        self
    }
}

#[async_trait::async_trait]
impl Tool for DelegateTool {
    fn name(&self) -> &str {
        DELEGATE_TOOL_NAME
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: DELEGATE_TOOL_NAME.into(),
            description: "Delegate execution to your ward — the hands of this session. \
                The ward has the full toolset and remembers every previous delegation, so you can build incrementally: \
                refer to earlier work instead of repeating it. Instructions must be self-contained — \
                the ward does not see the user or this conversation, only what you write here. \
                Returns the ward's report; verify key claims by inspecting the files yourself."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "instruction": {
                        "type": "string",
                        "description": "The complete instruction — self-contained: goal, constraints, relevant file paths, what verification you expect"
                    },
                    "description": {
                        "type": "string",
                        "description": "Short label for the interface — what this delegation is doing"
                    }
                },
                "required": ["instruction"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // The delegation itself performs no action; everything the ward
        // does is independently adjudicated by the shared engine, exactly
        // like the subagent precedent.
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(instruction) = args.get("instruction").and_then(Value::as_str) else {
            return Ok(opaline_tools::error_output("missing required argument: instruction"));
        };
        let description = args.get("description").and_then(Value::as_str).unwrap_or("delegation");

        // THE fixed ward session: same id across every delegation of this
        // session, so run_delegated's resume semantics are the memory.
        let ward_id = format!("{}-ward", ctx.session_id);
        let sessions = SessionStore::new(self.store.clone());
        if let Err(e) = sessions.create_session_full(
            &ward_id,
            &self.workspace.display().to_string(),
            &self.model,
            &self.provider_id,
            "inherited",
        ) {
            return Ok(opaline_tools::error_output(format!("ward session setup failed: {e:#}")));
        }

        let runtime = AgentRuntime::new(
            self.provider.clone(),
            self.tools.clone(),
            self.store.clone(),
            self.permissions.clone(),
            self.handler.clone(),
            self.model.clone(),
            self.workspace.clone(),
        )
        .with_hooks(self.hooks.clone())
        .with_context_window_opt(self.context_window_bytes)
        .with_delegation_budget(self.budget);

        // The oracle, again: awaited directly on this future — dropping
        // it (mentor interrupted) kills the ward mid-tool with it.
        let outcome = runtime.run_delegated(&ward_id, &self.system_prompt, instruction).await;

        match outcome {
            Ok(crate::agent::DelegatedOutcome { report, usage, stop_reason }) => {
                // O5-02 honesty: a truncated delegation is not a finished
                // one — the reason rides FIRST, where the mentor cannot
                // read past it, not buried in the footer.
                let header = if matches!(stop_reason.as_str(), "budget-limit" | "timeout") {
                    format!("[delegation STOPPED: {stop_reason} — the report below is PARTIAL, treat every conclusion in it as unverified]\n\n")
                } else {
                    String::new()
                };
                let footer = format!(
                    "\n\n---\n[delegation `{description}` finished (stop: {stop_reason}) — tokens in={} out={}; ward transcript in session {ward_id}]",
                    usage.input, usage.output
                );
                Ok(opaline_tools::framework::cap_output(
                    format!("{header}{report}{footer}"),
                    6 * 1024,
                    "delegate",
                    ctx,
                    false,
                ))
            }
            Err(e) => Ok(opaline_tools::error_output(format!(
                "delegation `{description}` failed: {e:#} — the ward's partial transcript is in session {ward_id}; \
                 inspect it before deciding whether to retry or rephrase"
            ))),
        }
    }
}

/// The mentor's inspection-and-own-knowledge set, by tool name —
/// deliberately NOT called "read-only": memory_write and todo_write are
/// writes, and naming them otherwise is how a future reader concludes
/// the filter is broken. The design constraint: the mentor never writes
/// the WORKSPACE — hands belong to the ward alone, or responsibility
/// blurs — while its own knowledge state (the vault, the plan) is the
/// mentor's private memory, not execution, and writing it endangers no
/// workspace byte. What the mentor KEEPS is the verification surface:
/// reading files, searching, code intelligence, evidence. Everything
/// not listed — write_file, edit_file, shell, browser_eval, MCP
/// proxies, anything future — is excluded by default: the safe reading
/// of an unknown tool is that it can act.
pub fn is_mentor_inspection_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_dir"
            | "grep"
            | "glob"
            | "evidence_fetch"
            | "evidence_search"
            | "code_search"
            | "code_gather"
            | "code_impact"
            | "browser_fetch"
            | "browser_screenshot"
            | "memory_read"
            | "memory_search"
            | "memory_list"
            | "memory_recent"
            | "memory_write"
            | "memory_link"
            | "memory_supersede"
            | "skill_use"
            | "todo_write"
    )
}

/// The mentor's behavioral contract — the prompt section that turns a
/// strong model into a driving senior engineer rather than a chatbot
/// with a delegation button.
pub fn mentor_driver_prompt_section(ward_label: &str) -> String {
    format!(
        "\n\n## You are the LEAD ENGINEER of this session\n\
         You drive the work; you do not execute it. Your executor is {ward_label}, \
         reachable only through the `delegate` tool — it has the full toolset and persists \
         across delegations, remembering its own work.\n\
         How to work:\n\
         - Decompose the task. Small enough steps that each instruction is unambiguous, \
         large enough that you are not retyping the codebase — you choose the granularity.\n\
         - Every instruction must be self-contained: the ward does not see the user or this \
         conversation. Include exact file paths, constraints, and the verification you expect.\n\
         - VERIFY, do not trust: after each delegation, inspect the key files yourself with \
         your read tools. A report is a claim; the workspace is the truth.\n\
         - On failure, do not repeat the same instruction — read the error, rephrase, narrow \
         or split the step. The ward remembers its mistakes too, so you can reference them.\n\
         - You have no write tools by design. If you catch yourself wanting to edit a file \
         directly, that edit is a delegation.\n\
         - When everything is done and verified, answer the user yourself — concisely, with \
         what was built and how it was verified."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspection_set_is_conservative() {
        // Reads stay.
        for name in ["read_file", "grep", "glob", "list_dir", "code_search", "memory_read", "skill_use", "todo_write"] {
            assert!(is_mentor_inspection_tool(name), "{name} must be inspectable");
        }
        // Execution goes — including the unlisted future and MCP.
        for name in ["write_file", "edit_file", "shell", "container", "browser_eval", "mcp_obscura_browser_click", "task", "delegate"] {
            assert!(!is_mentor_inspection_tool(name), "{name} must NOT reach the mentor");
        }
    }
}

/// Mentor-mode driver assembly, shared by the CLI and the desktop wiring:
/// given the fully-provisioned base toolset (memory, skills, MCP, todos —
/// everything a solo driver would carry MINUS the subagent task tool) and
/// the two model slots, produce the mentor's own toolset and system prompt.
///
/// The split in one glance:
/// - the WARD inherits the base set verbatim — it is the execution layer,
///   write tools and MCP included. It never sees `delegate` because the
///   tool is constructed here, not inherited: depth-1 stays structural.
/// - The MENTOR keeps only the inspection surface (read/search/memory/
///   planning by name) plus the DelegateTool wired to the ward — no write
///   tools, or the responsibility separation of the mode blurs.
#[allow(clippy::too_many_arguments)]
pub fn assemble_mentor_driver(
    base_tools: &[Arc<dyn Tool>],
    mentor_provider: Arc<dyn Provider>,
    mentor_model: &str,
    mentor_context_bytes: Option<usize>,
    ward_provider: Arc<dyn Provider>,
    ward_model: &str,
    ward_provider_id: &str,
    store: Store,
    permissions: PermissionEngine,
    handler: Arc<dyn crate::agent::PermissionHandler>,
    workspace: PathBuf,
    base_prompt: &str,
    hooks: crate::hooks::HookSet,
    ward_context_bytes: Option<usize>,
) -> (Vec<Arc<dyn Tool>>, String) {
    let ward_tools: Vec<Arc<dyn Tool>> = base_tools.to_vec();
    let mut mentor_tools: Vec<Arc<dyn Tool>> = base_tools
        .iter()
        .filter(|t| is_mentor_inspection_tool(t.name()))
        .cloned()
        .collect();
    // O5-12: the mentor fans out too — mass parallel scouting is the
    // thinking chair's natural instrument. The child ceiling is the
    // write-free subset of the mentor's own inspection surface, so EVERY
    // child is a read-only scout by construction: implementer profiles
    // cannot widen it (intersection only ever narrows), implementation
    // stays the ward's topology, and every fan-out batch is parallel-safe.
    // The ceiling self-maintains — newly audited read-only tools join it,
    // anything unaudited stays out by the fail-closed default.
    let scout_ceiling: Vec<Arc<dyn Tool>> = mentor_tools
        .iter()
        .filter(|t| !t.can_mutate())
        .cloned()
        .collect();
    if !scout_ceiling.is_empty() {
        mentor_tools.push(Arc::new(crate::subagent::SubagentTool::new(
            mentor_provider,
            scout_ceiling,
            store.clone(),
            permissions.clone(),
            handler.clone(),
            mentor_model.to_string(),
            workspace.clone(),
            base_prompt.to_string(),
            hooks.clone(),
        )
        .with_context_window_opt(mentor_context_bytes)
        .with_delegation_budget(crate::config::subagent_budget_from_user_config())));
    }
    mentor_tools.push(Arc::new(DelegateTool::new(
        ward_provider,
        ward_tools,
        store,
        permissions,
        handler,
        ward_model.to_string(),
        ward_provider_id.to_string(),
        workspace,
        // The ward's base prompt is the session's own — memory catalog,
        // skills, all of it — plus the executor addendum inside the tool.
        base_prompt.to_string(),
        hooks,
    )
    .with_context_window_opt(ward_context_bytes)
    .with_delegation_budget(crate::config::subagent_budget_from_user_config())));
    let ward_label = format!("{ward_provider_id}/{ward_model}");
    let prompt = format!("{base_prompt}{}", mentor_driver_prompt_section(&ward_label));
    (mentor_tools, prompt)
}
