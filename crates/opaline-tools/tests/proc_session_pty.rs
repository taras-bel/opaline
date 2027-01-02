//! O8-08 slice 4 pins — interactive PTY sessions through real portable-pty
//! terminals. The echo fixture is this test binary re-invoked, per the
//! spec — no Python, no shell dependency on any CI OS. Assertions match
//! substrings because a PTY in canonical mode echoes input back into the
//! output stream: what the ring contains is what a real terminal shows,
//! noise included, and pretending otherwise would be fixture fiction.

use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use opaline_tools::framework::{RiskClass, Tool, ToolContext};
use opaline_tools::proc_session::manager::{ProcessSessionManager, SessionState};
use opaline_tools::proc_session::pty::{parse_terminal_argv, ArgvParse, TerminalInput, TerminalOpen};
use serde_json::json;

/// Child-mode detection: the fixture child is this binary re-invoked
/// with `--exact <name>` in argv — a shape no normal `cargo test` run
/// ever has, so the same function is a vacuous instant pass in the real
/// suite and a worker program when re-spawned. Modes live in test NAMES
/// because direct-argv spawning cannot pass env and libtest rejects
/// unknown flags: `zz_fixture_echo` IS the echo mode, spelled in the
/// filter itself.
fn in_fixture_child_mode(own_name: &str) -> bool {
    let args: Vec<String> = std::env::args().collect();
    args.iter().any(|a| a == "--exact") && args.iter().any(|a| a == own_name)
}

fn fixture_echo() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim() == "exit 42" {
            std::process::exit(42);
        }
        let mut out = stdout.lock();
        if line.trim() == "spawn-grandchild" {
            // The orphan test's payload: a child of THIS process that
            // sleeps forever. Whether it dies with the session tree is
            // exactly what the grandchild pin measures.
            let exe = std::env::current_exe().unwrap();
            let child = std::process::Command::new(exe)
                .args(["zz_fixture_sleep", "--exact", "--test-threads=1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("grandchild spawns");
            let _ = writeln!(out, "GRANDCHILD={}", child.id());
            let _ = out.flush();
            // Deliberately NOT waiting: the fixture keeps echoing while
            // the grandchild lives its independent life — the orphan
            // shape the spec cares about.
            std::mem::forget(child);
            continue;
        }
        let _ = writeln!(out, "ECHO:{line}");
        let _ = out.flush();
    }
    std::process::exit(0);
}

fn fixture_ansi() {
    let stdout = std::io::stdout();
    {
        let mut out = stdout.lock();
        let _ = write!(out, "\x1b[31mred-text\x1b[0m plain\n");
        let _ = out.flush();
    }
    // Stay alive reading until EOF so the session has a living process
    // to close; the payload itself is already out.
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        if line.is_err() {
            break;
        }
    }
    std::process::exit(0);
}

fn fixture_sleep() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn zz_fixture_echo() {
    if in_fixture_child_mode("zz_fixture_echo") {
        fixture_echo();
    }
}

#[test]
fn zz_fixture_ansi() {
    if in_fixture_child_mode("zz_fixture_ansi") {
        fixture_ansi();
    }
}

#[test]
fn zz_fixture_sleep() {
    if in_fixture_child_mode("zz_fixture_sleep") {
        fixture_sleep();
    }
}

fn fixture_command_string(mode: &str) -> String {
    // Direct argv, no shell: the quoted exe path exercises the same
    // lexer the risk classifier uses, since CI checkouts can live under
    // directories with spaces.
    let exe = std::env::current_exe().unwrap();
    format!(
        "\"{}\" zz_fixture_{mode} --exact --test-threads=1",
        exe.display()
    )
}

fn ctx(
    workspace: &std::path::Path,
    manager: std::sync::Arc<ProcessSessionManager>,
) -> ToolContext {
    ToolContext {
        cwd: workspace.to_path_buf(),
        session_id: "sess-pty".into(),
        turn_seq: 0,
        evidence: opaline_storage::EvidenceStore::new(
            opaline_storage::Store::open_memory().unwrap(),
        ),
        derived_from_untrusted: false,
        process_sessions: manager,
    }
}

fn handle_from_output(content: &str) -> String {
    content
        .split_whitespace()
        .find(|w| w.starts_with("proc_"))
        .unwrap_or_else(|| panic!("output carries a session handle: {content}"))
        .to_string()
}

async fn poll_read(
    manager: &ProcessSessionManager,
    handle: &str,
    needle: &str,
    deadline: Duration,
) -> Option<String> {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if let Some(read) = manager.read("sess-pty", handle, None, 32768, true) {
            let body = String::from_utf8_lossy(&read.body).to_string();
            if body.contains(needle) {
                return Some(body);
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    None
}

#[tokio::test]
async fn pty_echo_roundtrip_types_and_reads() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(
            json!({"command": fixture_command_string("echo")}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!open.is_error, "open succeeds: {}", open.content);
    assert!(open.content.contains("opened terminal session"), "shape: {}", open.content);
    let handle = handle_from_output(&open.content);

    // Type a line — the echo fixture answers with ECHO:<line>.
    let input = TerminalInput
        .execute(
            json!({"handle": handle, "input": "hello world", "append_newline": true}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(!input.is_error, "input accepted: {}", input.content);

    let echoed = poll_read(&manager, &handle, "ECHO:hello world", Duration::from_secs(8)).await;
    assert!(
        echoed.is_some(),
        "the typed line round-trips through a REAL PTY — this fails wherever terminal_open does not exist"
    );

    // Cleanup: close the fixture so no process outlives the test.
    manager.close("sess-pty", &handle);
}

#[tokio::test]
async fn pty_exit_code_and_scrollback_survive_process_death() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(
            json!({"command": fixture_command_string("echo")}),
            &mut ctx,
        )
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);

    // Type one line so the scrollback has content worth keeping, then the
    // exit command — the fixture leaves with code 42 exactly.
    TerminalInput
        .execute(json!({"handle": handle, "input": "before-exit", "append_newline": true}), &mut ctx)
        .await
        .unwrap();
    let _ = poll_read(&manager, &handle, "ECHO:before-exit", Duration::from_secs(8)).await;
    TerminalInput
        .execute(json!({"handle": handle, "input": "exit 42", "append_newline": true}), &mut ctx)
        .await
        .unwrap();

    // Even after a settling delay, the read is honest about death AND
    // keeps the output — the hv invariant, verbatim from the spec.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let deadline = Instant::now();
    let mut final_read = None;
    while deadline.elapsed() < Duration::from_secs(5) {
        if let Some(read) = manager.read("sess-pty", &handle, None, 32768, true) {
            if matches!(read.state, SessionState::Exited(_)) {
                final_read = Some(read);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let read = final_read.expect("exit observed within the deadline");
    assert_eq!(read.state, SessionState::Exited(42), "the exact exit code");
    assert!(read.header.contains("exited(code=42)"), "header: {}", read.header);
    assert!(
        String::from_utf8_lossy(&read.body).contains("ECHO:before-exit"),
        "scrollback survives the process"
    );
}

#[tokio::test]
async fn pty_ansi_stripped_by_default_and_raw_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(json!({"command": fixture_command_string("ansi")}), &mut ctx)
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);

    let stripped = poll_read(&manager, &handle, "red-text plain", Duration::from_secs(8)).await;
    assert!(stripped.is_some(), "stripped read assembles the text");
    let stripped = stripped.unwrap();
    assert!(
        !stripped.contains('\x1b'),
        "no raw escape bytes survive stripping: {stripped:?}"
    );

    // Raw mode keeps the sequences — the honest opt-out.
    let start = Instant::now();
    let mut raw_seen = false;
    while start.elapsed() < Duration::from_secs(5) {
        if let Some(read) = manager.read("sess-pty", &handle, Some(0), 32768, false) {
            if read.body.windows(2).any(|w| w == [0x1b, b'[']) {
                raw_seen = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(raw_seen, "strip_ansi=false preserves the raw stream");
    manager.close("sess-pty", &handle);
}

#[tokio::test]
async fn sandbox_in_terminal_open_is_honest_refusal_and_spawns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let out = TerminalOpen
        .execute(
            json!({
                "command": fixture_command_string("sleep"),
                "sandbox": true
            }),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(
        out.content.contains("unsupported: interactive sandbox PTY"),
        "the exact honest refusal: {}",
        out.content
    );
    // The structural pin: NOTHING registered, so nothing spawned — the
    // refusal is real, not an error string over a running process.
    assert!(manager.list("sess-pty").is_empty(), "no session registered");
}

#[test]
fn argv_parse_refuses_shell_operators_and_accepts_direct_commands() {
    // Direct simple command — accepted.
    match parse_terminal_argv("cargo test --release") {
        ArgvParse::Direct(argv) => assert_eq!(argv, vec!["cargo", "test", "--release"]),
        ArgvParse::Refuse(m) => panic!("simple command must parse: {m}"),
    }
    // Quoting survives — paths with spaces are the lexer doing its job.
    match parse_terminal_argv("\"/opt/my tools/editor\" --wait") {
        ArgvParse::Direct(argv) => assert_eq!(argv[0], "/opt/my tools/editor"),
        ArgvParse::Refuse(m) => panic!("quoted path must parse: {m}"),
    }
    // Pipes, chains, redirects, substitution — refused with guidance.
    for bad in [
        "ls | grep x",
        "echo a; echo b",
        "echo hi > file.txt",
        "cat < input.txt",
        "echo $(whoami)",
    ] {
        match parse_terminal_argv(bad) {
            ArgvParse::Refuse(m) => assert!(m.contains("sh -c"), "guidance names the escape hatch: {m}"),
            ArgvParse::Direct(_) => panic!("{bad:?} must be refused — operators in direct argv lie about intent"),
        }
    }
    // The explicit-shell escape hatch itself parses fine.
    match parse_terminal_argv("sh -c 'ls | grep x'") {
        ArgvParse::Direct(argv) => assert_eq!(argv.len(), 3),
        ArgvParse::Refuse(m) => panic!("explicit shell is legitimate: {m}"),
    }
    // A quoted greater-than inside an argument is data, not an operator.
    match parse_terminal_argv("python -c \"print(1 > 0)\"") {
        ArgvParse::Direct(_) => {}
        ArgvParse::Refuse(m) => panic!("quoted operator-looking data is not an operator: {m}"),
    }
}

#[test]
fn terminal_input_is_write_risk_and_open_matches_shell_classification() {
    assert_eq!(TerminalInput.risk(&json!({"handle": "x"})), RiskClass::Write);
    assert!(!TerminalInput.parallel_safe(&json!({})));
    assert!(!TerminalOpen.parallel_safe(&json!({})));
    // Same command, same verdict — the shared-lexer invariant.
    let shell = opaline_tools::shell::Shell::default();
    for command in ["echo hi", "cargo build", "rm -rf target"] {
        assert_eq!(
            TerminalOpen.risk(&json!({"command": command})),
            shell.risk(&json!({"command": command})),
            "terminal_open and shell classify {command:?} identically"
        );
    }
}

#[tokio::test]
async fn input_to_closed_or_dead_session_is_honest_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);
    manager.close("sess-pty", &handle);

    let out = TerminalInput
        .execute(json!({"handle": handle, "input": "too late", "append_newline": true}), &mut ctx)
        .await
        .unwrap();
    assert!(out.is_error, "input to a closed session refuses: {}", out.content);
    assert!(out.content.contains("closed"), "{}", out.content);
}

#[tokio::test]
async fn cols_rows_clamp_to_spec_bounds_and_report_the_truth() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(
            json!({"command": fixture_command_string("echo"), "cols": 5, "rows": 9999}),
            &mut ctx,
        )
        .await
        .unwrap();
    assert!(
        open.content.contains("40x100"),
        "out-of-range geometry clamps to spec bounds and the report is honest: {}",
        open.content
    );
    let handle = handle_from_output(&open.content);
    manager.close("sess-pty", &handle);
}

#[tokio::test]
async fn interrupt_ctrl_c_is_accepted_on_a_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);

    let out = TerminalInput
        .execute(json!({"handle": handle, "interrupt_ctrl_c": true}), &mut ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "ctrl-c is legitimate input on a live session: {}", out.content);
    assert!(out.content.contains("sent"), "{}", out.content);
    manager.close("sess-pty", &handle);
}

#[tokio::test]
async fn pty_sessions_appear_in_terminal_list_with_redaction() {
    use opaline_tools::proc_session::tools::TerminalList;
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);

    let list = TerminalList.execute(json!({}), &mut ctx).await.unwrap();
    assert!(list.content.contains(&handle), "the pty session lists: {}", list.content);
    assert!(list.content.contains("running"), "state visible: {}", list.content);
    manager.close("sess-pty", &handle);
}

#[tokio::test]
async fn wall_timeout_kills_the_tree_and_reads_timed_out() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(
            json!({"command": fixture_command_string("echo"), "max_wall_secs": 1}),
            &mut ctx,
        )
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);
    let pid: u32 = open
        .content
        .split("pid ")
        .nth(1)
        .and_then(|s| s.split(",").next())
        .and_then(|s| s.trim().parse().ok())
        .expect("the open report carries the pid");

    // Within a few watchdog ticks the session must be dead with the
    // honest reason — never a false-running zombie.
    let deadline = Instant::now();
    let mut final_state = None;
    while deadline.elapsed() < Duration::from_secs(10) {
        if let Some(read) = manager.read("sess-pty", &handle, None, 8192, true) {
            if matches!(read.state, SessionState::TimedOut) {
                final_state = Some(read);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let read = final_state.expect("the wall watchdog fires within the deadline");
    assert!(read.header.contains("timed-out"), "header: {}", read.header);
    assert!(
        !opaline_tools::process_tree::pid_alive(pid),
        "the process itself is dead, not merely relabelled"
    );
}

#[tokio::test]
async fn idle_timeout_fires_without_reads_and_reading_resets_it() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    // The unread half: one second of model silence is death.
    let open = TerminalOpen
        .execute(
            json!({"command": fixture_command_string("echo"), "idle_timeout_secs": 1, "max_wall_secs": 120}),
            &mut ctx,
        )
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);
    let deadline = Instant::now();
    let mut went_idle = false;
    while deadline.elapsed() < Duration::from_secs(10) {
        // NOTE: polling read here would itself reset the idle clock —
        // the state check must use list(), which is observation without
        // attention, the same distinction the spec draws.
        let listed = manager.list("sess-pty");
        if let Some(entry) = listed.iter().find(|e| e.handle == handle) {
            if matches!(entry.state_now(), SessionState::IdleTimeout) {
                went_idle = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(went_idle, "an unread terminal is forgotten as idle-closed");

    // The reset half: continuous attention keeps the session alive well
    // past the same timeout.
    let open2 = TerminalOpen
        .execute(
            json!({"command": fixture_command_string("echo"), "idle_timeout_secs": 1, "max_wall_secs": 120}),
            &mut ctx,
        )
        .await
        .unwrap();
    let handle2 = handle_from_output(&open2.content);
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = manager.read("sess-pty", &handle2, None, 8192, true);
    }
    let still = manager.list("sess-pty");
    let entry = still.iter().find(|e| e.handle == handle2).expect("listed");
    assert!(
        matches!(entry.state_now(), SessionState::Running),
        "3s of continuous attention far exceeds the 1s idle budget: {:?}",
        entry.state_now()
    );
    manager.close("sess-pty", &handle2);
}

#[tokio::test]
async fn close_kills_the_grandchild_no_orphans() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
        .await
        .unwrap();
    let handle = handle_from_output(&open.content);

    TerminalInput
        .execute(json!({"handle": handle, "input": "spawn-grandchild", "append_newline": true}), &mut ctx)
        .await
        .unwrap();
    let body = poll_read(&manager, &handle, "GRANDCHILD=", Duration::from_secs(8))
        .await
        .expect("the grandchild pid is reported");
    let pid: u32 = body
        .split("GRANDCHILD=")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|s| s.parse().ok())
        .expect("a parseable pid");
    assert!(
        opaline_tools::process_tree::pid_alive(pid),
        "the grandchild is alive before close — the test measures something"
    );

    manager.close("sess-pty", &handle);

    let deadline = Instant::now();
    while deadline.elapsed() < Duration::from_secs(5) {
        if !opaline_tools::process_tree::pid_alive(pid) {
            return; // the pin: no orphan grandchild
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("grandchild pid {pid} survived terminal_close — an orphaned process, exactly what the manager exists to prevent");
}

#[tokio::test]
async fn dropping_the_manager_kills_live_pty_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let pid;
    {
        let mut ctx = ctx(dir.path(), manager.clone());
        let open = TerminalOpen
            .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
            .await
            .unwrap();
        pid = open
            .content
            .split("pid ")
            .nth(1)
            .and_then(|s| s.split(",").next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("pid in report");
        assert!(opaline_tools::process_tree::pid_alive(pid));
    }
    drop(manager);
    let deadline = Instant::now();
    while deadline.elapsed() < Duration::from_secs(5) {
        if !opaline_tools::process_tree::pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    panic!("pid {pid} survived the manager being dropped — the zombie-lock anti-lesson");
}

#[tokio::test]
async fn shutdown_session_is_selective_about_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ProcessSessionManager::detached();
    let mut ctx = ctx(dir.path(), manager.clone());

    let open = TerminalOpen
        .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
        .await
        .unwrap();
    let mine = handle_from_output(&open.content);

    // A foreign-owned session in the same manager.
    ctx.session_id = "sess-other".into();
    let open2 = TerminalOpen
        .execute(json!({"command": fixture_command_string("echo")}), &mut ctx)
        .await
        .unwrap();
    let foreign = handle_from_output(&open2.content);

    manager.shutdown_session("sess-pty");

    let deadline = Instant::now();
    let mut mine_dead = false;
    while deadline.elapsed() < Duration::from_secs(5) {
        let mine_state = manager.list("sess-pty");
        let foreign_state = manager.list("sess-other");
        let mine_running = mine_state.iter().any(|e| e.handle == mine && matches!(e.state_now(), SessionState::Running));
        let foreign_running = foreign_state.iter().any(|e| e.handle == foreign && e.state_now() == SessionState::Running);
        if !mine_running {
            mine_dead = true;
            assert!(foreign_running, "the foreign session must survive the selective shutdown");
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(mine_dead, "the owned session dies under shutdown_session");
    manager.close("sess-other", &foreign);
}
