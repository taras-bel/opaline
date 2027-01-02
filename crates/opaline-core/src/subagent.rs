//! Subagents: the `task` tool delegates a self-contained subtask to a
//! child agent run whose context window is NOT the parent's. That is the
//! entire point of the feature — exploration and grunt work pollute the
//! delegating context with every file read and every grep, while the
//! parent needs only the distilled answer. A subagent is a context
//! firewall with a report at the end.
//!
//! Structural decisions, each with its reason:
//!
//! - **The child runs on the parent's tool-execution future** — no
//!   tokio::spawn, no detached driver. Interrupting the parent drops the
//!   whole subtree at the next poll, so orphaned children burning tokens
//!   in the background are impossible BY CONSTRUCTION, not by cleanup
//!   discipline. This is why the multi-turn driver is not reused: one
//!   delegated turn needs no inbox machinery, and the inbox is exactly
//!   what forces a spawn boundary.
//! - **Depth is 1, hard**: the child's toolset simply never contains
//!   `task`. No counter, no configuration — absence is the limit.
//! - **Permissions are inherited, not copied**: the same engine instance
//!   (clones share mode through Arc) and the same handler, so a child
//!   action that needs approval asks the user transparently — nothing
//!   about the delegation weakens the control plane.
//! - **The transcript is real**: the child gets its own session row
//!   (`<parent>-sub-<n>`), inspectable like any session. The parent only
//!   receives the final report — everything else is the firewall working.
//! - **Risk classification is Read**: the tool itself performs no action
//!   beyond what the child does, and every child action is independently
//!   adjudicated. Classifying the delegation itself as risky would only
//!   double every prompt in ask mode without adding control.

use crate::agent::AgentRuntime;
use crate::permission::PermissionEngine;
use crate::session::SessionStore;
use opaline_providers::{Provider, ToolSpec};
use opaline_storage::Store;
use opaline_tools::{RiskClass, Tool, ToolContext, ToolOutput};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

pub const TASK_TOOL_NAME: &str = "task";

/// Everything needed to construct a child runtime — assembled by the app
/// wiring once, so the tool itself is a thin shell over the factory.
pub struct SubagentTool {
    provider: Arc<dyn Provider>,
    /// The child's toolset — deliberately assembled WITHOUT the task tool
    /// by the wiring; depth-1 is structural.
    tools: Vec<Arc<dyn Tool>>,
    store: Store,
    permissions: PermissionEngine,
    handler: Arc<dyn crate::agent::PermissionHandler>,
    model: String,
    workspace: PathBuf,
    /// The parent's full system prompt (memory catalog, skills, all of
    /// it) plus the subagent addendum — a child that cannot see the
    /// vault's lessons re-learns them at token cost.
    system_prompt: String,
    /// The parent's prompt WITHOUT the generic subagent addendum — role
    /// profiles replace the addendum with their own instructions, so the
    /// raw base must survive separately.
    base_system_prompt: String,
    hooks: crate::hooks::HookSet,
    /// The parent provider entry's declared context budget — the child
    /// runs on the same provider/model, so it inherits the same window.
    context_window_bytes: Option<usize>,
    /// O5-02 delegation budget applied to every child this tool spawns.
    budget: crate::agent::DelegationBudget,
    /// Monotonic child counter — with turn_seq and the instance salt it
    /// makes child session ids unique by construction, not by clock luck.
    sub_counter: std::sync::atomic::AtomicUsize,
    /// Random per-instance salt: two SubagentTool instances created for
    /// the same parent session (rebuilds, clones) must still never mint
    /// the same child id.
    instance_salt: u64,
}

const ADDENDUM: &str = "\n\nYou are a SUBAGENT completing one delegated task inside a larger session. \
Work autonomously to completion — there is no user to ask questions; make reasonable assumptions and note them. \
Your final message is the entire deliverable: the parent sees nothing else of your work. \
Make it a distilled report — findings, decisions, file paths — not a narration of steps.";

impl SubagentTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        store: Store,
        permissions: PermissionEngine,
        handler: Arc<dyn crate::agent::PermissionHandler>,
        model: String,
        workspace: PathBuf,
        system_prompt: String,
        hooks: crate::hooks::HookSet,
    ) -> Self {
        SubagentTool {
            provider,
            tools,
            store,
            permissions,
            handler,
            model,
            workspace,
            base_system_prompt: system_prompt.clone(),
            system_prompt: format!("{system_prompt}{ADDENDUM}"),
            hooks,
            context_window_bytes: None,
            budget: crate::agent::DelegationBudget::default(),
            sub_counter: std::sync::atomic::AtomicUsize::new(0),
            instance_salt: fastrand::u64(..),
        }
    }

    /// The parent provider's declared context budget, applied to every
    /// child runtime this tool constructs.
    pub fn with_context_window_opt(mut self, bytes: Option<usize>) -> Self {
        self.context_window_bytes = bytes;
        self
    }

    /// O5-02: the parent's wiring attaches real token/wall budgets here.
    pub fn with_delegation_budget(mut self, budget: crate::agent::DelegationBudget) -> Self {
        self.budget = budget;
        self
    }
}

/// The resolved child toolset: the intersected tools plus the profile's
/// instruction block when a role profile drove the narrowing.
pub struct ChildToolset {
    pub tools: Vec<Arc<dyn Tool>>,
    pub profile_instructions: Option<String>,
}

impl SubagentTool {
    /// The single source of truth for the child's toolset construction
    /// (O5-12): the chain of ceilings, tightest first — the parent's own
    /// toolset is the hard outer bound nothing stretches; a profile
    /// intersects it down to the role's craft; `allowed_tools` in the call
    /// can only restrict further. Both `execute()` (which builds the child)
    /// and `parallel_safe()` (which reasons about what the child COULD do)
    /// call this — a copy-pasted intersection logic would drift, and the
    /// predicate would lie about the toolset the child actually gets.
    /// Err is the exact refusal text execute() surfaces.
    fn resolve_child_toolset(&self, args: &Value) -> Result<ChildToolset, String> {
        let (profiles, profile_problems) = crate::agent_profiles::load_profiles(&self.workspace);
        let mut profile_instructions: Option<String> = None;
        let mut ceiling: Option<Vec<String>> = None;
        if let Some(slug) = args.get("profile").and_then(Value::as_str) {
            match profiles.iter().find(|p| p.slug == slug) {
                Some(profile) => {
                    ceiling = Some(profile.allow_tools.clone());
                    profile_instructions = Some(profile.instructions.clone());
                }
                None => {
                    let available: Vec<&str> = profiles.iter().map(|p| p.slug.as_str()).collect();
                    return Err(format!(
                        "unknown subagent profile '{slug}'. Available: {}{}",
                        if available.is_empty() { "(none)".into() } else { available.join(", ") },
                        if profile_problems.is_empty() { String::new() } else { format!(" — also, broken profiles: {}", profile_problems.join("; ")) }
                    ));
                }
            }
        }
        // Requested narrowing: every name must exist in the parent's set —
        // an unknown name is almost always a hallucinated tool, and silently
        // dropping it would let the parent believe the child had a gate it
        // never did.
        let mut requested: Option<Vec<String>> = None;
        if let Some(arr) = args.get("allowed_tools").and_then(Value::as_array) {
            let mut names = Vec::new();
            for v in arr.iter().filter_map(Value::as_str) {
                if !self.tools.iter().any(|t| t.name() == v) {
                    return Err(format!(
                        "allowed_tools names '{v}' which is not a tool the parent holds — narrowing cannot invent tools"
                    ));
                }
                names.push(v.to_string());
            }
            requested = Some(names);
        }
        let parent_names: Vec<String> = self.tools.iter().map(|t| t.name().to_string()).collect();
        let child_names = crate::agent_profiles::intersect_tool_names(
            &parent_names,
            ceiling.as_deref(),
            requested.as_deref(),
        );
        let child_tools: Vec<Arc<dyn Tool>> = self
            .tools
            .iter()
            .filter(|t| child_names.iter().any(|n| n == t.name()))
            .cloned()
            .collect();
        if child_tools.is_empty() && (ceiling.is_some() || requested.is_some()) {
            return Err(
                "the profile/narrowing intersection leaves the child with zero tools — it could only hallucinate; refused".into(),
            );
        }
        Ok(ChildToolset {
            tools: child_tools,
            profile_instructions,
        })
    }
}

#[async_trait::async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &str {
        TASK_TOOL_NAME
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TASK_TOOL_NAME.into(),
            description: if crate::prompt::fanout_doctrine_enabled() {
                "Delegate a self-contained subtask to a subagent with its own context window — and prefer doing it EN MASSE. \
                When a task contains several independent meaty subtasks, emit one task call per subtask IN THE SAME TURN: \
                subagents with the read-only 'explore' profile run CONCURRENTLY, so five investigations cost the wall-clock of one. \
                The working rhythm this enables: fan out parallel explore agents over every relevant area first, synthesize their reports, \
                then implement — yourself for small changes, or with 'implementer' subagents for large scoped ones (implementers run \
                sequentially because they write to the shared workspace — parallelize the scouting, not the writing). \
                Every prompt must be self-contained: the subagent does not see this conversation, so include the goal, the relevant context, \
                and what the report must contain. Subagents work autonomously and return distilled reports — synthesize across them, \
                do not relay them verbatim. Do not fan out trivial work: one small edit, a quick lookup, or steps with strict sequential \
                dependencies are cheaper done directly. Subagents cannot spawn further subagents."
            } else {
                // The pre-O5-12 passive shape — kept exactly so the kill-switch
                // is a genuine A/B baseline, not an approximation of one.
                "Delegate a self-contained subtask to a subagent with its own context window. \
                The subagent has the same tools and permissions; it works autonomously and returns a distilled report. \
                Use for exploration or implementation work whose details would clutter your own context. \
                Subagents cannot spawn further subagents."
            }
            .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "The complete delegated task — self-contained, with all context the subagent needs, because it does not see this conversation"
                    },
                    "description": {
                        "type": "string",
                        "description": "Short label for the interface — what this subagent is doing"
                    },
                    "profile": {
                        "type": "string",
                        "description": "Role profile slug from .opaline/agents/ (or built-in: explore, implementer) — narrows the child's toolset structurally to the role's allow_tools"
                    },
                    "allowed_tools": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional further narrowing — tool names the child may use; can only RESTRICT beyond the profile, never widen"
                    },
                    "handoff": {
                        "type": "object",
                        "properties": {
                            "goal": {"type": "string"},
                            "deliverable": {"type": "string"},
                            "constraints": {"type": "array", "items": {"type": "string"}}
                        },
                        "description": "Structured delegation card — goal, expected deliverable, hard constraints"
                    }
                },
                "required": ["prompt"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // The delegation itself performs no action; everything the child
        // does is independently adjudicated by the shared engine.
        RiskClass::Read
    }

    fn parallel_safe(&self, args: &Value) -> bool {
        // O5-07 + O5-12, the exact contract. A WRITE-capable child is never
        // parallel-safe: it runs Write/Destructive tools in the shared
        // workspace through the shared engine, and two of them in one
        // FuturesUnordered poll edit the same tree. But a child whose
        // resolved toolset contains NO mutating tool at all — the explore
        // profile, or a narrowing that leaves only audited read-only tools —
        // cannot mutate anything no matter what the model inside it decides:
        // absence from the toolset is structural, not a prompt instruction.
        // Such children are exactly as parallel-safe as a read_file batch,
        // and mass parallel exploration fan-out is the feature this enables.
        // The predicate uses the SAME construction path as execute() — a
        // refusal-shaped call is treated as unsafe (irrelevant: execute
        // refuses it before any work), and can_mutate is fail-closed for
        // unaudited tools, so the safe surface cannot silently widen.
        match self.resolve_child_toolset(args) {
            Ok(toolset) => !toolset.tools.is_empty() && toolset.tools.iter().all(|t| !t.can_mutate()),
            Err(_) => false,
        }
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(prompt) = args.get("prompt").and_then(Value::as_str) else {
            return Ok(opaline_tools::error_output("missing required argument: prompt"));
        };
        let description = args.get("description").and_then(Value::as_str).unwrap_or("subtask");

        // O5-08: role profiles narrow the child STRUCTURALLY — the exact
        // chain of ceilings lives in resolve_child_toolset, shared with
        // parallel_safe so the predicate can never lie about the toolset
        // the child actually gets.
        let toolset = match self.resolve_child_toolset(&args) {
            Ok(t) => t,
            Err(refusal) => return Ok(opaline_tools::error_output(refusal)),
        };
        let child_tools = toolset.tools;
        let profile_instructions = toolset.profile_instructions;
        let system_prompt = match &profile_instructions {
            Some(instructions) => format!("{}

{instructions}", self.base_system_prompt),
            None => self.system_prompt.clone(),
        };
        let prompt = crate::agent_profiles::render_handoff_prompt(prompt, args.get("handoff"));
        let prompt = prompt.as_str();

        // Child session: real row, inspectable transcript. Unique by
        // construction — turn sequence plus a per-instance atomic counter,
        // salted at creation with random bits so two SubagentTool instances
        // (or two sessions sharing a prefix) cannot collide either. The
        // millisecond-derived id this replaces put two parallel children
        // into the same SQLite session row.
        let child_id = format!(
            "{}-sub-{}-{}-{:x}",
            ctx.session_id,
            ctx.turn_seq,
            self.sub_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            self.instance_salt
        );
        let sessions = SessionStore::new(self.store.clone());
        if let Err(e) = sessions.create_session(
            &child_id,
            &self.workspace.display().to_string(),
            &self.model,
            "inherited",
        ) {
            return Ok(opaline_tools::error_output(format!("subagent session setup failed: {e:#}")));
        }

        let runtime = AgentRuntime::new(
            self.provider.clone(),
            child_tools,
            self.store.clone(),
            self.permissions.clone(),
            self.handler.clone(),
            self.model.clone(),
            self.workspace.clone(),
        )
        .with_hooks(self.hooks.clone())
        .with_context_window_opt(self.context_window_bytes)
        .with_delegation_budget(self.budget);

        // The whole design in one line: awaited directly on this future,
        // so dropping it (parent interrupted) kills the child with it.
        let outcome = runtime
            .run_delegated(&child_id, &system_prompt, prompt)
            .await;

        match outcome {
            Ok(crate::agent::DelegatedOutcome { report, usage, stop_reason }) => {
                // O5-02: a budget-truncated child is not a finished one.
                // The warning rides FIRST — a parent that reads only the
                // head of the report still cannot miss it. Passing the
                // text off as a completed answer is exactly the failure
                // this budget exists to prevent.
                let header = if matches!(stop_reason.as_str(), "budget-limit" | "timeout") {
                    format!("[subagent STOPPED: {stop_reason} — the report below is PARTIAL, treat every conclusion in it as unverified]\n\n")
                } else {
                    String::new()
                };
                let footer = format!(
                    "\n\n---\n[subagent `{description}` finished (stop: {stop_reason}) — tokens in={} out={}; full transcript in session {child_id}]",
                    usage.input, usage.output
                );
                Ok(opaline_tools::framework::cap_output(
                    format!("{header}{report}{footer}"),
                    6 * 1024,
                    "task",
                    ctx,
                    false,
                ))
            }
            Err(e) => Ok(opaline_tools::error_output(format!(
                "subagent `{description}` failed: {e:#} — its partial transcript is in session {child_id}"
            ))),
        }
    }
}
