//! The model-facing tools of the process-session surface (O8-08).
//! `terminal_open`/`terminal_input` live in `pty.rs` — everything here is
//! kind-agnostic and works for pipe-background sessions today.
//!
//! Permission shapes, all deliberate:
//! - `terminal_read` is `Read` and parallel-safe — it observes under a
//!   mutex and changes nothing but the idle clock;
//! - `terminal_close` is `Write`: ending a process is a mutation of the
//!   world, and in ReadOnly/Plan the permission matrix refuses it without
//!   any special-casing here — the mode switch's own cleanup discipline
//!   (runtime shutdown paths) is what keeps those modes leak-free.

use serde_json::{json, Value};

use crate::framework::{error_output, RiskClass, Tool, ToolContext, ToolOutput};

use super::manager::SessionState;

fn text_output(text: String) -> ToolOutput {
    ToolOutput {
        content: text,
        evidence: None,
        is_error: false,
        images: vec![],
    }
}

/// Display hygiene for `terminal_list` — secrets passed as flag values
/// must not round-trip into the transcript just because the model listed
/// its own sessions. This is NOT the exfiltration boundary (the command
/// already ran with the real value); it is cheap hygiene against
/// accidental echo. Covers `--flag value` and `--flag=value` spellings of
/// the usual credential flags.
pub fn redact_command_for_display(command: &str) -> String {
    const FLAGS: &[&str] = &[
        "--token", "--api-key", "--apikey", "--password", "--secret", "--auth",
        "--access-token", "--private-key", "--client-secret",
    ];
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while !rest.is_empty() {
        // Find the next flag occurrence — case-sensitive on purpose:
        // flag names are conventions, not natural language.
        let mut hit: Option<(usize, &str)> = None;
        for flag in FLAGS {
            if let Some(pos) = rest.find(flag) {
                let after = &rest[pos + flag.len()..];
                let boundary = after.starts_with('=') || after.starts_with(char::is_whitespace);
                let preceded = pos == 0 || rest[..pos].ends_with(char::is_whitespace);
                if boundary && preceded && hit.is_none_or(|(p, _)| pos < p) {
                    hit = Some((pos, flag));
                }
            }
        }
        let Some((pos, flag)) = hit else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos + flag.len()]);
        let after = &rest[pos + flag.len()..];
        if let Some(eq) = after.strip_prefix('=') {
            // --flag=value — the value ends at whitespace.
            out.push('=');
            let end = eq.find(char::is_whitespace).unwrap_or(eq.len());
            if end == 0 {
                out.push_str(&eq[..0]);
                rest = &eq[0..];
                continue;
            }
            out.push_str("***");
            rest = &eq[end..];
        } else {
            // --flag value — skip the whitespace, redact the next token.
            let ws_end = after.len() - after.trim_start().len();
            out.push_str(&after[..ws_end]);
            let value = &after[ws_end..];
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            if end == 0 {
                rest = &value[0..];
                continue;
            }
            out.push_str("***");
            rest = &value[end..];
        }
    }
    out
}

/// `terminal_read` — the polling primitive. Tail by default, absolute
/// paging with `from_offset`, exact positions in the header either way.
pub struct TerminalRead;

#[async_trait::async_trait]
impl Tool for TerminalRead {
    fn name(&self) -> &str {
        "terminal_read"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.name().into(),
            description: "Read output from a background or interactive terminal session. Without \
                 from_offset you get the TAIL — the end of the log, which is what polling wants. \
                 With from_offset you page forward from an absolute byte position (use the end \
                 position of your previous read). The header line reports exact positions, how \
                 many bytes were evicted by the ring retention, and the process state \
                 (running/exited(code)/killed/timed-out/idle-closed). A process that exited keeps \
                 its scrollback — you can read why a dead server died. ANSI escape codes are \
                 stripped by default; pass strip_ansi=false for raw bytes."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "handle": {"type": "string", "description": "Session handle from shell background or terminal_open"},
                    "from_offset": {"type": "integer", "description": "Absolute byte offset to read from; omit for the tail"},
                    "max_bytes": {"type": "integer", "description": "Maximum bytes to return (default 8192, max 32768)", "default": 8192},
                    "strip_ansi": {"type": "boolean", "description": "Strip ANSI escape sequences (default true)", "default": true}
                },
                "required": ["handle"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(handle) = args.get("handle").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: handle"));
        };
        let from_offset = args.get("from_offset").and_then(Value::as_u64);
        let max_bytes = args
            .get("max_bytes")
            .and_then(Value::as_u64)
            .map(|n| n as u32)
            .unwrap_or(8192);
        let strip = args
            .get("strip_ansi")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let Some(read) =
            ctx.process_sessions
                .read(&ctx.session_id, handle, from_offset, max_bytes, strip)
        else {
            return Ok(error_output(format!(
                "unknown terminal handle: {handle} — list yours with terminal_list"
            )));
        };
        let body = String::from_utf8_lossy(&read.body);
        Ok(text_output(format!("{}\n{}", read.header, body)))
    }
}

/// `terminal_list` — own sessions only, with honest states.
pub struct TerminalList;

#[async_trait::async_trait]
impl Tool for TerminalList {
    fn name(&self) -> &str {
        "terminal_list"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.name().into(),
            description: "List your terminal sessions: handle, command, age, state and output \
                 size. Only sessions owned by this agent session are visible. Use it to remember \
                 what you left running — interrupted turns do NOT kill background jobs you \
                 deliberately started, so a dev server from before a steering interrupt is still \
                 here."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {},
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Read
    }

    async fn execute(&self, _args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let entries = ctx.process_sessions.list(&ctx.session_id);
        if entries.is_empty() {
            return Ok(text_output("no terminal sessions in this agent session".into()));
        }
        let mut lines = Vec::with_capacity(entries.len());
        for entry in entries {
            let state = entry.state_now();
            let state_text = match state {
                SessionState::Exited(code) => {
                    let ago = entry
                        .exited_at
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .map(|t| format!(", {:.0}s ago", t.elapsed().as_secs_f64()))
                        .unwrap_or_default();
                    format!("exited(code={code}{ago})")
                }
                other => other.label().to_string(),
            };
            let total = entry.ring.lock().unwrap_or_else(|p| p.into_inner()).total_written();
            let kind = match entry.kind {
                super::manager::SessionKind::PipeBackground => "bg",
                super::manager::SessionKind::PtyInteractive => "pty",
            };
            let closed = if entry.closed.load(std::sync::atomic::Ordering::SeqCst) {
                " closed"
            } else {
                ""
            };
            lines.push(format!(
                "{} [{}]{} {} · {} · {} bytes · {:.0}s old",
                entry.handle,
                kind,
                closed,
                redact_command_for_display(&truncate(&entry.display_command, 96)),
                state_text,
                total,
                entry.started.elapsed().as_secs_f64(),
            ));
        }
        Ok(text_output(lines.join("\n")))
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}…", &s[..max])
    }
}

/// `terminal_close` — kill the tree, keep the scrollback for one final look.
pub struct TerminalClose;

#[async_trait::async_trait]
impl Tool for TerminalClose {
    fn name(&self) -> &str {
        "terminal_close"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.name().into(),
            description: "Close a terminal session: kill the process tree (children and \
                 grandchildren — nothing is orphaned) and mark the session closed. The scrollback \
                 stays readable for a few minutes afterwards, so you can still read the final \
                 output of whatever you just stopped. Closing an already-exited session is valid \
                 cleanup, not an error. The special handle 'all' closes EVERY session you own — \
                 the one-command cleanup for a finished batch of dev servers."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "handle": {"type": "string", "description": "Session handle to close"}
                },
                "required": ["handle"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(handle) = args.get("handle").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: handle"));
        };
        // 'all' — the spec's one-command cleanup: every session the
        // caller owns, never anyone else's (the ownership filter is the
        // same one every other operation uses).
        if handle == "all" {
            let owned: Vec<String> = ctx
                .process_sessions
                .list(&ctx.session_id)
                .iter()
                .map(|e| e.handle.clone())
                .collect();
            let mut closed = 0usize;
            for h in &owned {
                if ctx.process_sessions.close(&ctx.session_id, h) {
                    closed += 1;
                }
            }
            return Ok(text_output(format!(
                "closed {closed} session{} owned by you — all process trees killed",
                if closed == 1 { "" } else { "s" }
            )));
        }
        if ctx.process_sessions.close(&ctx.session_id, handle) {
            Ok(text_output(format!(
                "{handle} closed — process tree killed; final output stays readable briefly via terminal_read"
            )))
        } else {
            Ok(error_output(format!(
                "unknown terminal handle: {handle} — list yours with terminal_list"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_covers_both_flag_spellings() {
        assert_eq!(
            redact_command_for_display("deploy --token abc123 --api-key=xyz789 --verbose"),
            "deploy --token *** --api-key=*** --verbose"
        );
    }

    #[test]
    fn redaction_leaves_innocent_commands_alone() {
        let cmd = "cargo test -p opaline-tools -- --nocapture";
        assert_eq!(redact_command_for_display(cmd), cmd);
    }

    #[test]
    fn redaction_requires_token_boundary() {
        // --tokenize is not --token: the boundary rule protects against
        // eating ordinary flags that merely share a prefix.
        let cmd = "lexer --tokenize input.txt";
        assert_eq!(redact_command_for_display(cmd), cmd);
    }
}
