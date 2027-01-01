//! The opaline agent runtime: agent loop, permission engine, sessions,
//! compaction and accounting. Depends on providers for the wire, tools for
//! capabilities, storage for persistence — and is driven by a CLI or GUI.

pub mod agent;
pub mod agent_profiles;
pub mod exfil;
pub mod config;
pub mod hooks;
pub mod delegate;
pub mod mentor;
pub mod duo;
pub mod orchestra;
pub mod projection;
pub mod journal;
pub mod shadow;
pub mod mentions;
pub mod permission;
pub use opaline_tools::process_tree;
pub mod prompt;
pub mod review;
pub mod session;
pub mod subagent;
pub mod subscriptions;
pub mod transcript_edit;

pub use agent::{AgentRuntime, ApproveAll, ConversationControl, DenyAll, InputMode, PermissionHandler, RuntimeEvent, UserInput};
pub use hooks::{HookEvent, HookSet};
pub use journal::Journal;
pub use permission::{PermissionEngine, PermissionMode, Rule, Verdict};
pub use session::SessionSummary;
pub use session::SessionStore;
pub use review::{compute_diff, dedup, diff_new_side_lines, integrate_sec_findings, parse_findings, passes_evidence_gate, run_panel, Finding, ReviewReport, Severity, SPECIALISTS};
pub use delegate::{DelegateTool, DELEGATE_TOOL_NAME};
pub use subagent::{SubagentTool, TASK_TOOL_NAME};
pub use mentor::{detect_cli_mentors, detect_cli_mentors_in, mentor_prompt_section, model_injection, CliMentor, ConsultMentorTool, Mentor, MentorBackend, ModelMech, CONSULT_TOOL_NAME};
pub mod sec_triage;
pub mod sec_ledger;
pub mod sec_verdict;
pub mod sec_pipeline;
pub mod sec_threat_model;
pub mod sec_run;
pub mod sec_redact;
pub mod sec_patch;
pub mod sec_ladder;
pub mod sec_variant;
pub mod sec_patch_run;
pub mod sec_patch_orchestrate;
pub mod sec_snapshot;
