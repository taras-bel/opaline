//! Interactive PTY sessions (O8-08) — `terminal_open`/`terminal_input`
//! over `portable-pty` (MIT, ConPTY on Windows 10+, openpty on unix).
//!
//! The argv discipline is the spec's central invariant: the command is
//! tokenized by the SAME quote-aware lexer the risk classifier uses, so
//! the argv the classifier judged is the argv the child executes — never
//! a shell reinterpreting a different string underneath. Shell operators
//! (pipes, chains, redirects, substitutions) are refused up front with
//! the explicit-shell escape hatch: `sh -c 'pipeline'` spelled by the
//! model is both visible to the classifier and honest about what it is.

use std::io::Write as _;
use std::time::Duration;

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

/// The terminal-response shim. Modern Windows conhost emits a Device
/// Status Report query (`ESC[6n`, report cursor position) at console
/// startup and BLOCKS until the terminal answers — portable-pty is a
/// pipe, not an emulator, so without an answer every child hangs before
/// its first byte (verified live: `cmd /c echo hi` never exits, output
/// flushes only when the process is killed). Real terminals answer these
/// queries; the shim is that answer, the minimum honest slice of
/// terminal emulation: we are the terminal this child believes in.
///
/// The answer is a fixed plausible cursor position — not a lie about
/// tracked state, because nothing here claims to track state; it is the
/// canonical safe answer real headless PTY consumers (tmux-style
/// shims, CI terminal harnesses) give. Applications that layout-probe
/// get a consistent world, applications that merely gate on startup
/// (conhost) unblock.
pub struct TerminalResponder {
    /// Tail bytes awaiting completion — the longest query is 4 bytes, so
    /// carrying 3 makes every split detectable. The carry can never
    /// re-answer a completed query: a completed 4-byte query's ESC is
    /// always outside a 3-byte tail.
    carry: Vec<u8>,
}

const QUERIES: &[(&[u8], &[u8])] = &[
    (b"\x1b[6n", b"\x1b[1;1R"), // cursor position report → row 1, col 1
    (b"\x1b[5n", b"\x1b[0n"),   // device status → "terminal ready"
];

impl TerminalResponder {
    pub fn new() -> Self {
        Self { carry: Vec::new() }
    }

    /// Scan one output chunk; return the response payloads to inject
    /// into the terminal's input side, in detection order. The chunk
    /// itself passes through untouched — queries are real terminal
    /// traffic and stay in the raw stream (ANSI stripping already eats
    /// them for display); only the answering is our job.
    pub fn scan(&mut self, chunk: &[u8]) -> Vec<&'static [u8]> {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(chunk);
        let mut responses = Vec::new();
        for i in 0..data.len().saturating_sub(3) {
            for (query, response) in QUERIES {
                if data[i..].starts_with(query) {
                    responses.push(*response);
                }
            }
        }
        let keep = data.len().min(3);
        self.carry = data[data.len() - keep..].to_vec();
        responses
    }
}

/// Parse the command into the exact argv a PTY child will execute — or
/// explain why not. Shared by `risk` and `execute` so the two cannot
/// drift apart: the classifier judges what the parser accepts.
pub enum ArgvParse {
    Direct(Vec<String>),
    Refuse(String),
}

pub fn parse_terminal_argv(command: &str) -> ArgvParse {
    const GUIDANCE: &str = "terminal_open runs ONE program with direct argv — shell operators need an explicit shell, e.g. sh -c 'your | pipeline'. This keeps the risk classifier and the executed bytes the same thing";
    let segments = crate::shell::split_segments(command);
    let non_empty: Vec<&&str> = segments.iter().filter(|s| !s.trim().is_empty()).collect();
    if non_empty.len() > 1 {
        return ArgvParse::Refuse(format!(
            "command has multiple segments separated by shell operators — {GUIDANCE}"
        ));
    }
    if crate::shell::has_command_substitution(command) {
        return ArgvParse::Refuse(format!(
            "command substitution is shell syntax — {GUIDANCE}"
        ));
    }
    let Some(segment) = non_empty.first() else {
        return ArgvParse::Refuse("empty command".into());
    };
    let Ok(tokens) = crate::shell::tokenize(segment) else {
        return ArgvParse::Refuse(
            "unclosed quote — the command is uninspectable, and uninspectable is never executed"
                .into(),
        );
    };
    if tokens.is_empty() {
        return ArgvParse::Refuse("empty command".into());
    }
    // Standalone redirect tokens are shell syntax in a direct-argv world:
    // passing `>` as a literal argument would silently do nothing the user
    // meant. Token-exact matching — a quoted `a>b` inside an argument is
    // data, not an operator, and is never refused.
    const OPERATORS: &[&str] = &[
        ">", ">>", "<", "<<", "2>", "2>>", "&>", "&>>", ">&2", "1>&2", "2>&1", "1>",
    ];
    if tokens.iter().any(|t| OPERATORS.contains(&t.as_str())) {
        return ArgvParse::Refuse(format!(
            "redirection is shell syntax — {GUIDANCE}"
        ));
    }
    ArgvParse::Direct(tokens)
}

/// `terminal_open` — an interactive pseudo-terminal session.
pub struct TerminalOpen;

#[async_trait::async_trait]
impl Tool for TerminalOpen {
    fn name(&self) -> &str {
        "terminal_open"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.name().into(),
            description: "Open an interactive terminal (real PTY) running one program — for REPLs, \
                 interactive CLIs, debuggers, dev servers you need to type into. The command is \
                 tokenized directly: NO shell operators (pipes, redirects, chaining) — use \
                 sh -c '...' explicitly if you truly need a shell. Type into it with \
                 terminal_input, read output with terminal_read, end it with terminal_close. \
                 Programs see a real terminal, so expect ANSI colors (stripped on read by default). \
                 Interrupting your turn does NOT kill terminal sessions — they stay running and \
                 visible in terminal_list until you close them or the workspace session ends. \
                 sandbox=true is honestly unsupported: an interactive PTY inside the container is \
                 not implemented in v1, and the host will not pretend to be a sandbox."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The program and arguments, one program only — no shell operators"},
                    "cols": {"type": "integer", "description": "Terminal width (default 120, clamped 40..300)", "default": 120},
                    "rows": {"type": "integer", "description": "Terminal height (default 30, clamped 10..100)", "default": 30},
                    "cwd": {"type": "string", "description": "Working directory inside the workspace (default: workspace root)"},
                    "max_wall_secs": {"type": "integer", "description": "Hard wall-clock limit for the session (default 1800, max 14400)", "default": 1800},
                    "idle_timeout_secs": {"type": "integer", "description": "Closed as forgotten if you never read it for this long (default 900)", "default": 900},
                    "sandbox": {"type": "boolean", "description": "Unsupported for interactive terminals in v1 — asking is an honest error, never a pretend-sandbox", "default": false}
                },
                "required": ["command"]
            }),
        }
    }

    fn risk(&self, args: &Value) -> RiskClass {
        // Exactly the shell tool's discipline: the classification of the
        // command string IS the risk, and because parsing shares the lexer
        // there is no second interpretation hiding underneath.
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        crate::shell::classify_command(command)
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: command"));
        };
        if args.get("sandbox").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(error_output(
                "unsupported: interactive sandbox PTY is not supported in v1 — the host will not pretend to be a sandbox; run without sandbox or use a foreground sandboxed shell command",
            ));
        }
        let cols = args
            .get("cols")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(40, 300) as u16;
        let rows = args
            .get("rows")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(10, 100) as u16;
        let cwd = match args.get("cwd").and_then(Value::as_str) {
            None => ctx.cwd.clone(),
            Some(rel) => match ctx.resolve_confined(rel) {
                Ok(p) => p,
                Err(e) => return Ok(error_output(format!("cwd escapes the workspace: {e}"))),
            },
        };
        let max_wall = args
            .get("max_wall_secs")
            .and_then(Value::as_u64)
            .map(|s| Duration::from_secs(s.min(14400)));
        // No floor on either timeout, deliberately: the spec floors
        // nothing, the schema documents the sane defaults, and a value
        // the caller spelled is what the caller gets — hidden inflation
        // of a timeout is how watchdogs become unverifiable.
        let idle = args
            .get("idle_timeout_secs")
            .and_then(Value::as_u64)
            .map(Duration::from_secs);

        let argv = match parse_terminal_argv(command) {
            ArgvParse::Direct(argv) => argv,
            ArgvParse::Refuse(msg) => return Ok(error_output(msg)),
        };

        match spawn_pty_session(ctx, &argv, command, &cwd, cols, rows, max_wall, idle) {
            Ok((handle, pid)) => Ok(text_output(format!(
                "opened terminal session {handle} (pid {pid}, {cols}x{rows}, cwd {}) — type with terminal_input, read with terminal_read, close with terminal_close. Interactive programs believe this is a real terminal.",
                cwd.display()
            ))),
            Err(e) => Ok(error_output(format!("failed to open terminal: {e}"))),
        }
    }
}

/// The spawn itself — split from the tool body so the pieces are testable
/// without a model-facing argument parser in the way.
fn spawn_pty_session(
    ctx: &ToolContext,
    argv: &[String],
    display_command: &str,
    cwd: &std::path::Path,
    cols: u16,
    rows: u16,
    max_wall: Option<Duration>,
    idle: Option<Duration>,
) -> anyhow::Result<(String, u32)> {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};

    let pty_system = native_pty_system();
    let pair = pty_system.openpty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })?;

    let mut builder = CommandBuilder::new(&argv[0]);
    for arg in &argv[1..] {
        builder.arg(arg);
    }
    builder.cwd(cwd);
    // Non-interactive-by-construction environment, same discipline as the
    // shell tool: interactive does not mean credentialed.
    builder.env("GIT_TERMINAL_PROMPT", "0");
    builder.env("GCM_INTERACTIVE", "never");

    let child = pair.slave.spawn_command(builder)?;
    // The slave half must go — holding it open in the parent keeps the
    // terminal alive past the child's death on unix and leaks a handle
    // everywhere. Everything the parent needs is on the master side.
    drop(pair.slave);

    let pid = child.process_id().unwrap_or(0);
    crate::process_tree::assign_to_kill_job(pid);

    let reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;

    let entry = ctx.process_sessions.register_pty(
        &ctx.session_id,
        display_command.to_string(),
        cwd.to_path_buf(),
        pid,
        writer,
        max_wall,
        idle,
    );

    // The reader is a dedicated OS thread, not an async task: the PTY
    // reader is blocking io and has no business on a tokio worker (the
    // stdin-read_line lesson). It pushes bytes into the ring AND answers
    // terminal queries — without the answering half, a modern conhost
    // child never runs at all (see TerminalResponder).
    {
        let entry = entry.clone();
        std::thread::Builder::new()
            .name(format!("pty-read-{}", entry.handle))
            .spawn(move || {
                use std::io::Read;
                let mut reader = reader;
                let mut responder = TerminalResponder::new();
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            super::manager::SessionEntry::lock_pub(&entry.ring).push(&buf[..n]);
                            let responses = responder.scan(&buf[..n]);
                            if !responses.is_empty() {
                                let mut guard =
                                    super::manager::SessionEntry::lock_pub(&entry.pty_writer);
                                if let Some(writer) = guard.as_mut() {
                                    for response in responses {
                                        if writer.write_all(response).is_err() {
                                            break;
                                        }
                                    }
                                    let _ = writer.flush();
                                }
                            }
                        }
                    }
                }
            })?;
    }

    // The waiter owns the child handle — one thread, one wait, one honest
    // exit transition. portable-pty children are blocking-waited; there
    // is no tokio integration to reuse.
    {
        let entry = entry.clone();
        std::thread::Builder::new()
            .name(format!("pty-wait-{}", entry.handle))
            .spawn(move || {
                let mut child = child;
                match child.wait() {
                    Ok(status) => {
                        entry.transition_exited(status.exit_code() as i32);
                    }
                    Err(_) => {
                        entry.transition_exited(-1);
                    }
                }
            })?;
    }

    // The master must outlive the session — dropping it closes the
    // terminal underneath the child. The entry holds it; terminal_close
    // drops it, which is how the terminal side of the kill lands.
    *super::manager::SessionEntry::lock_pub(&entry.pty_master) = Some(pair.master);

    Ok((entry.handle.clone(), pid))
}

/// `terminal_input` — keystrokes into an interactive terminal. Write-risk
/// always: typed bytes can execute anything the program understands, so
/// the permission matrix treats this exactly like a write — which closes
/// it in ReadOnly/Plan with zero special-casing, ctrl-c included (a
/// signal is still input to a process that can interpret it as it likes).
pub struct TerminalInput;

#[async_trait::async_trait]
impl Tool for TerminalInput {
    fn name(&self) -> &str {
        "terminal_input"
    }

    fn spec(&self) -> opaline_providers::ToolSpec {
        opaline_providers::ToolSpec {
            name: self.name().into(),
            description: "Send input to an interactive terminal session. append_newline presses \
                 Enter. interrupt_ctrl_c sends the ctrl-c byte — use it to stop a program inside \
                 the terminal. This is a WRITE action: typed input can execute anything the \
                 program understands, and it is unavailable in read-only/plan modes."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "handle": {"type": "string", "description": "Terminal session handle"},
                    "input": {"type": "string", "description": "Text to type into the terminal", "default": ""},
                    "append_newline": {"type": "boolean", "description": "Press Enter after the input", "default": false},
                    "interrupt_ctrl_c": {"type": "boolean", "description": "Send ctrl-c (interrupt) instead of typing", "default": false}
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
        let input = args.get("input").and_then(Value::as_str).unwrap_or("");
        let append_newline = args
            .get("append_newline")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ctrl_c = args
            .get("interrupt_ctrl_c")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let Some(entry) = ctx.process_sessions.lookup_pub(&ctx.session_id, handle) else {
            return Ok(error_output(format!(
                "unknown terminal handle: {handle} — list yours with terminal_list"
            )));
        };
        if entry.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(error_output(format!(
                "{handle} is closed — no new input; its final output stays briefly readable"
            )));
        }
        if entry.state_now() != SessionState::Running {
            return Ok(error_output(format!(
                "{handle} is {} — input goes nowhere; read the final output with terminal_read",
                entry.state_now().label()
            )));
        }

        // Enter in a real terminal is carriage return — the line
        // discipline (icrnl on unix, the console input layer on Windows)
        // is what turns it into the newline programs read. Sending the
        // faithful byte is what makes REPLs with their own line editing
        // (which read raw keys, not lines) work too.
        let mut bytes = Vec::new();
        if ctrl_c {
            bytes.push(0x03u8);
        }
        if !input.is_empty() {
            bytes.extend_from_slice(input.as_bytes());
        }
        if append_newline {
            bytes.push(b'\r');
        }
        if bytes.is_empty() {
            return Ok(error_output("nothing to send — pass input and/or append_newline or interrupt_ctrl_c"));
        }

        let written = {
            let mut guard = super::manager::SessionEntry::lock_pub(&entry.pty_writer);
            match guard.as_mut() {
                Some(writer) => {
                    let n = input.len();
                    match writer.write_all(&bytes).and_then(|_| writer.flush()) {
                        Ok(()) => Some(n),
                        Err(e) => {
                            return Ok(error_output(format!(
                                "write to {handle} failed (the program may have just exited): {e}"
                            )));
                        }
                    }
                }
                None => None,
            }
        };
        match written {
            Some(_) => Ok(text_output(format!(
                "sent {} byte{} to {handle}",
                bytes.len(),
                if bytes.len() == 1 { "" } else { "s" }
            ))),
            None => Ok(error_output(format!(
                "{handle} is a pipe-background session — its stdin is /dev/null by construction; \
                 interactive input needs a terminal opened with terminal_open"
            ))),
        }
    }
}

#[cfg(test)]
mod responder_tests {
    use super::TerminalResponder;

    #[test]
    fn cursor_query_is_answered() {
        let mut r = TerminalResponder::new();
        assert_eq!(r.scan(b"[6n"), vec![b"[1;1R" as &[u8]]);
    }

    #[test]
    fn device_status_query_is_answered_ready() {
        let mut r = TerminalResponder::new();
        assert_eq!(r.scan(b"[5n"), vec![b"[0n" as &[u8]]);
    }

    #[test]
    fn query_split_across_reads_is_still_answered_once() {
        let mut r = TerminalResponder::new();
        assert!(r.scan(b"output [").is_empty());
        assert!(r.scan(b"6").is_empty());
        assert_eq!(r.scan(b"n more"), vec![b"[1;1R" as &[u8]]);
        // And exactly once — the tail never re-fires a completed query.
        assert!(r.scan(b"plain tail").is_empty());
    }

    #[test]
    fn adjacent_queries_each_get_an_answer_in_order() {
        let mut r = TerminalResponder::new();
        let responses = r.scan(b"[6n[5n[6n");
        assert_eq!(
            responses,
            vec![b"[1;1R" as &[u8], b"[0n" as &[u8], b"[1;1R" as &[u8]]
        );
    }

    #[test]
    fn ordinary_output_answers_nothing() {
        let mut r = TerminalResponder::new();
        assert!(r.scan(b"hello world
[31mred[0m").is_empty());
        assert!(r.scan(b"").is_empty());
    }

    #[test]
    fn esc_at_exact_chunk_end_carries_without_misfire() {
        let mut r = TerminalResponder::new();
        assert!(r.scan(b"text").is_empty());
        // A following NON-query escape sequence must not answer.
        assert!(r.scan(b"[31mred").is_empty());
        // But a following query head does complete.
        assert!(r.scan(b"tail").is_empty());
        assert_eq!(r.scan(b"[6n"), vec![b"[1;1R" as &[u8]]);
    }
}
