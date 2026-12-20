//! The agent's own task tracking — the todo_write tool. Long agentic work
//! without an explicit plan drift-loops: the model re-decides what it was
//! doing every iteration because the running plan lives only in attention.
//! The list externalizes the plan into state the model itself maintains —
//! and because it is real state in the store, the interface can render it,
//! which is the user-visible half of the feature.
//!
//! Discipline choices:
//! - FULL-LIST replacement only, no item-level edits. Partial updates
//!   corrupt under retry; the rewrite is the idempotent unit.
//! - Exactly one in_progress item — the tool rejects violations. The
//!   invariant is what makes the list a plan rather than a wish pile.
//! - Risk classification is Read: the write touches only session-internal
//!   bookkeeping — no user data, nothing the permission engine exists for.

use crate::framework::error_output;
use crate::{RiskClass, Tool, ToolContext, ToolOutput};
use opaline_providers::ToolSpec;
use opaline_storage::Store;
use serde_json::Value;

pub struct TodoWrite {
    store: Store,
}

/// Valid statuses — closed set, because the interface renders them.
const STATUSES: &[&str] = &["pending", "in_progress", "completed"];

const MAX_ITEMS: usize = 50;

impl TodoWrite {
    pub fn new(store: Store) -> Self {
        TodoWrite { store }
    }
}

#[async_trait::async_trait]
impl Tool for TodoWrite {
    fn name(&self) -> &'static str {
        "todo_write"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo_write".into(),
            description: "Write your working task list for this session — the plan you are executing, \
                visible to the user in real time. Use it whenever a task has 3+ distinct steps or will span many tool calls. \
                Always replace the WHOLE list (it is the state, not a diff): mark exactly one item in_progress, \
                completed items completed, the rest pending. Update it the moment a step finishes — stale plans are worse than none."
                .into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "one concrete step, imperative" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["todos"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(todos) = args.get("todos").and_then(Value::as_array) else {
            return Ok(error_output("missing required argument: todos (array)"));
        };
        if todos.len() > MAX_ITEMS {
            return Ok(error_output(format!("too many items: {} — the cap is {MAX_ITEMS}; a longer list is a scope problem, not a plan", todos.len())));
        }
        let mut in_progress = 0usize;
        let mut normalized: Vec<serde_json::Value> = Vec::with_capacity(todos.len());
        for (i, item) in todos.iter().enumerate() {
            let content = item.get("content").and_then(Value::as_str).unwrap_or("").trim();
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            if content.is_empty() {
                return Ok(error_output(format!("item {} has empty content", i + 1)));
            }
            if !STATUSES.contains(&status) {
                return Ok(error_output(format!(
                    "item {} has invalid status `{status}` — one of: {}",
                    i + 1,
                    STATUSES.join(", ")
                )));
            }
            if status == "in_progress" {
                in_progress += 1;
            }
            normalized.push(serde_json::json!({ "content": content, "status": status }));
        }
        if !todos.is_empty() && in_progress != 1 {
            return Ok(error_output(format!(
                "exactly one item must be in_progress, got {in_progress} — the list is a plan, not a wish pile"
            )));
        }
        let payload = serde_json::to_string(&normalized)?;
        opaline_storage::todos::TodoStore::new(self.store.clone()).set(&ctx.session_id, &payload)?;
        let done = normalized.iter().filter(|t| t["status"] == "completed").count();
        Ok(ToolOutput {
            content: format!("task list updated: {} items, {done} completed", normalized.len()),
            evidence: None,
            is_error: false,
                    images: Vec::new(),
        })
    }
}
