//! O8-08 slice 2 pins — pipe-background sessions through real child
//! processes. The fixture discipline is the spec's: the child IS this
//! test binary re-invoked with `OPALINE_PTY_FIXTURE` set, so the tests
//! need neither Python nor a posix shell on Windows CI. libtest noise
//! ("running 1 test") lands in the child's stdout before fixture output —
//! assertions therefore match substrings, which is honest either way:
//! real program output never arrives pre-framed either.

use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use opaline_tools::proc_session::manager::{
    manager_config_from_user, ManagerConfig, ProcessSessionManager, SessionState,
};

/// The fixture dispatcher — a test that is a program. Run in the normal
/// suite without the env var it returns instantly and costs nothing; run
/// as a re-invoked child with the var set it performs the mode's behavior
/// and never falls through to the rest of the harness.
#[test]
fn zz_fixture_child_entry() {
    let Ok(mode) = std::env::var("OPALINE_PTY_FIXTURE") else {
        return;
    };
    fixture_main(&mode);
}

fn spawn_sleeper_grandchild() {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.arg("zz_fixture_child_entry")
        .arg("--exact")
        .arg("--test-threads=1")
        .env("OPALINE_PTY_FIXTURE", "sleep")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null());
    let child = cmd.spawn().expect("grandchild spawns");
    if let Ok(path) = std::env::var("OPALINE_FIXTURE_PID_FILE") {
        std::fs::write(path, child.id().to_string()).expect("pid file written");
    }
}

fn fixture_main(mode: &str) {
    match mode {
        // Line echo server: ECHO:<line> per input line, `exit 42` leaves
        // with that exact code, `spawn-grandchild` launches an eternal
        // sleeper and records its pid into OPALINE_FIXTURE_PID_FILE.
        "echo" => {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line == "exit 42" {
                    std::process::exit(42);
                }
                if line == "spawn-grandchild" {
                    spawn_sleeper_grandchild();
                    let mut out = stdout.lock();
                    let _ = writeln!(out, "ECHO:spawned");
                    let _ = out.flush();
                    continue;
                }
                let mut out = stdout.lock();
                let _ = writeln!(out, "ECHO:{line}");
                let _ = out.flush();
            }
        }
        // Eternal sleep — the grandchild/orphan probe.
        "sleep" => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
        // Spawn one eternal-sleep grandchild, record its pid, then sleep
        // forever — the tree-kill shape: the grandchild is OUR child, so
        // killing only the session process leaves it orphaned unless the
        // tree discipline works.
        "parent-of-sleeper" => {
            spawn_sleeper_grandchild();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        // Print OPALINE_FIXTURE_SPEW_BYTES bytes in chunks with flushes,
        // then exit with OPALINE_FIXTURE_EXIT_CODE (default 0).
        "spew" => {
            let total: usize = std::env::var("OPALINE_FIXTURE_SPEW_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4096);
            let exit_code: i32 = std::env::var("OPALINE_FIXTURE_EXIT_CODE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let stdout = std::io::stdout();
            let mut written = 0usize;
            let chunk = [b'x'; 997];
            while written < total {
                let n = chunk.len().min(total - written);
                {
                    let mut out = stdout.lock();
                    let _ = out.write_all(&chunk[..n]);
                    let _ = out.flush();
                }
                written += n;
            }
            std::process::exit(exit_code);
        }
        // Print one heartbeat line then run forever — the close/timeout
        // target that proves it was alive before it was killed.
        "slow-forever" => {
            let stdout = std::io::stdout();
            {
                let mut out = stdout.lock();
                let _ = writeln!(out, "alive");
                let _ = out.flush();
            }
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        other => {
            eprintln!("unknown fixture mode {other}");
            std::process::exit(2);
        }
    }
}

fn fixture_command(mode: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
    cmd.arg("zz_fixture_child_entry")
        .arg("--exact")
        .arg("--test-threads=1")
        .env("OPALINE_PTY_FIXTURE", mode);
    cmd
}

fn test_manager() -> std::sync::Arc<ProcessSessionManager> {
    // Small but realistic caps — behavior pins inject exactly what they
    // need; the user-config path is exercised separately.
    let mut cfg = ManagerConfig::default();
    cfg.default_idle_timeout = Duration::from_secs(3600);
    ProcessSessionManager::new(cfg)
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
        unsafe {
            // SYNCHRONIZE only — the least privilege that answers the question.
            let h = OpenProcess(0x0010_0000, 0, pid);
            if h.is_null() {
                return false;
            }
            let r = WaitForSingleObject(h, 0);
            CloseHandle(h);
            // WAIT_OBJECT_0 means the process handle is signaled: dead.
            r != 0
        }
    }
    #[cfg(not(windows))]
    {
        // kill -0 asks the existence question without libc in the test
        // dependency closure; zombies count as alive, which is fine for
        // these pins because tree-kill leaves nothing behind to reap.
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Poll `f` until it succeeds or the deadline passes — the honest shape
/// for process-state assertions, since exit/kill propagation is real OS
/// work with real latency.
/// Async because the runtime is current-thread in these tests: a
/// blocking sleep here starves the reader/waiter/watchdog tasks that make
/// the asserted states happen at all — the first version of this harness
/// pinned exactly that starvation, not any product behavior.
async fn wait_until(deadline: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn pipe_session_captures_output_and_reports_exit_code() {
    let manager = test_manager();
    let mut cmd = fixture_command("spew");
    cmd.env("OPALINE_FIXTURE_SPEW_BYTES", "2000")
        .env("OPALINE_FIXTURE_EXIT_CODE", "7");
    let entry = manager
        .spawn_pipe("sess-a", "spew-test".into(), cmd, std::env::temp_dir(), None)
        .expect("spawn succeeds");

    let finished = wait_until(Duration::from_secs(10), || {
        matches!(entry.state_now(), SessionState::Exited(_))
    }).await;
    assert!(finished, "spew fixture exits within deadline");
    assert_eq!(entry.state_now(), SessionState::Exited(7));

    // "Exited is not the end": the scrollback survives the process.
    let read = manager
        .read("sess-a", &entry.handle, None, 32768, true)
        .expect("read after exit still serves scrollback");
    assert_eq!(read.state, SessionState::Exited(7));
    assert!(read.header.contains("exited(code=7)"), "header: {}", read.header);
    // libtest prints its banner into the child stdout before the fixture
    // payload, so exact totals would pin libtest's format — not ours to
    // pin. The pin that matters: the full payload arrived and is served.
    assert!(read.total >= 2000, "the whole payload is counted: {}", read.total);
}

#[tokio::test]
async fn close_kills_running_tree_and_marks_state() {
    let manager = test_manager();
    let cmd = fixture_command("slow-forever");
    let entry = manager
        .spawn_pipe("sess-a", "slow".into(), cmd, std::env::temp_dir(), None)
        .expect("spawn");
    let pid = entry.pid;
    assert!(pid_alive(pid), "fixture alive before close");

    assert!(manager.close("sess-a", &entry.handle));
    let dead = wait_until(Duration::from_secs(5), || !pid_alive(pid)).await;
    assert!(dead, "close kills the process within the deadline");
    assert_eq!(entry.state_now(), SessionState::Killed);

    // One final read still serves the scrollback — the close retention.
    let read = manager.read("sess-a", &entry.handle, None, 8192, true);
    assert!(read.is_some(), "closed sessions keep their final output readable");
}

#[tokio::test]
async fn grandchild_dies_with_the_tree_on_close() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("grandchild.pid");
    let mut cmd = fixture_command("parent-of-sleeper");
    cmd.env("OPALINE_FIXTURE_PID_FILE", &pid_file);
    let manager = test_manager();
    let entry = manager
        .spawn_pipe("sess-a", "parent".into(), cmd, std::env::temp_dir(), None)
        .expect("spawn");

    let have_pid = wait_until(Duration::from_secs(5), || pid_file.exists()).await;
    assert!(have_pid, "grandchild pid file appears");
    let gpid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert!(pid_alive(gpid), "grandchild alive before close");

    assert!(manager.close("sess-a", &entry.handle));
    let dead = wait_until(Duration::from_secs(5), || !pid_alive(gpid)).await;
    assert!(dead, "the GRANDCHILD dies with the tree — the orphan pin");
}

#[tokio::test]
async fn ring_overflow_reports_dropped_and_missed_exactly() {
    let mut cfg = ManagerConfig::default();
    cfg.ring_cap_bytes = 4096;
    cfg.default_idle_timeout = Duration::from_secs(3600);
    let manager = ProcessSessionManager::new(cfg);
    let mut cmd = fixture_command("spew");
    cmd.env("OPALINE_FIXTURE_SPEW_BYTES", "65536");
    let entry = manager
        .spawn_pipe("sess-a", "spew".into(), cmd, std::env::temp_dir(), None)
        .expect("spawn");

    let finished = wait_until(Duration::from_secs(10), || {
        matches!(entry.state_now(), SessionState::Exited(_))
    }).await;
    assert!(finished);
    let total = entry.ring.lock().unwrap().total_written();
    assert!(total >= 65536, "everything counted even when evicted: {total}");
    assert!(entry.ring.lock().unwrap().len() <= 4096, "ring is cap-bounded");

    // Asking for offset 0 after eviction: the honest miss.
    let read = manager.read("sess-a", &entry.handle, Some(0), 8192, true).unwrap();
    assert!(read.missed_from_offset, "missed flag set");
    assert!(read.dropped > 0, "dropped reported: {}", read.dropped);
    assert!(read.header.contains("dropped="), "header carries the count");
    assert!(read.header.contains("evicted"), "header names the eviction honestly");
}

#[tokio::test]
async fn cross_session_isolation_is_indistinguishable_from_nonexistent() {
    let manager = test_manager();
    let cmd = fixture_command("slow-forever");
    let entry = manager
        .spawn_pipe("sess-owner", "slow".into(), cmd, std::env::temp_dir(), None)
        .expect("spawn");

    // A foreign session id gets the exact same answer as a garbage handle.
    assert!(manager.read("sess-attacker", &entry.handle, None, 8192, true).is_none());
    assert!(manager.read("sess-owner", "proc_deadbeef", None, 8192, true).is_none());
    assert!(!manager.close("sess-attacker", &entry.handle));
    assert!(manager.list("sess-attacker").is_empty(), "list shows only own sessions");
    assert_eq!(manager.list("sess-owner").len(), 1);

    // Cleanup so the forever-fixture does not leak across the test binary.
    assert!(manager.close("sess-owner", &entry.handle));
}

#[tokio::test]
async fn wall_clock_timeout_kills_and_reports_reason() {
    let mut cfg = ManagerConfig::default();
    cfg.default_wall_pipe = Duration::from_secs(2);
    cfg.default_idle_timeout = Duration::from_secs(3600);
    let manager = ProcessSessionManager::new(cfg);
    let cmd = fixture_command("slow-forever");
    let entry = manager
        .spawn_pipe("sess-a", "slow".into(), cmd, std::env::temp_dir(), None)
        .expect("spawn");
    let pid = entry.pid;

    let timed = wait_until(Duration::from_secs(8), || {
        entry.state_now() == SessionState::TimedOut
    }).await;
    assert!(timed, "watchdog enforces the wall clock: {:?}", entry.state_now());
    let dead = wait_until(Duration::from_secs(5), || !pid_alive(pid)).await;
    assert!(dead, "wall-clock kill reaches the real process");

    let read = manager.read("sess-a", &entry.handle, None, 8192, true).unwrap();
    assert!(read.header.contains("timed-out"), "the reason is visible: {}", read.header);
}

#[tokio::test]
async fn shutdown_session_kills_everything_it_owns() {
    let manager = test_manager();
    let mut pids = Vec::new();
    for _ in 0..2 {
        let cmd = fixture_command("slow-forever");
        let entry = manager
            .spawn_pipe("sess-doomed", "slow".into(), cmd, std::env::temp_dir(), None)
            .expect("spawn");
        pids.push(entry.pid);
    }
    manager.shutdown_session("sess-doomed");
    for pid in pids {
        let dead = wait_until(Duration::from_secs(5), || !pid_alive(pid)).await;
        assert!(dead, "shutdown reaches every owned process");
    }
}

#[tokio::test]
async fn manager_drop_kills_everything_still_running() {
    let pid;
    {
        let manager = test_manager();
        let cmd = fixture_command("slow-forever");
        let entry = manager
            .spawn_pipe("sess-a", "slow".into(), cmd, std::env::temp_dir(), None)
            .expect("spawn");
        pid = entry.pid;
        assert!(pid_alive(pid));
        // The last strong reference dies here — the runtime-end shape.
        drop(manager);
        // The test still holds `entry`, but the manager is gone — and the
        // Drop discipline is about the manager, not the entry handles.
    }
    let dead = wait_until(Duration::from_secs(5), || !pid_alive(pid)).await;
    assert!(dead, "dropping the manager kills the tree — the anti-zombie-lock pin");
}

#[test]
fn user_config_defaults_are_sane_and_parse_free() {
    // The config path is a plain function of files — the pin is that it
    // never panics and always produces ceiling-respecting values, whatever
    // the host machine has in ~/.opaline/config.json (including nothing).
    let cfg = manager_config_from_user();
    assert!(cfg.ring_cap_bytes >= 4096);
    assert!(cfg.default_wall_pipe <= opaline_tools::proc_session::manager::MAX_WALL_CEILING);
    assert!(cfg.default_idle_timeout >= Duration::from_secs(60));
}
