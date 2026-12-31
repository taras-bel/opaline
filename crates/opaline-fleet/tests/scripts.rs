//! Real-process tests of run scripts — the processes are real, the output
//! capture is real, the stopping is real. Shell echo/exit are the honest
//! minimal actors; no mocks anywhere.

use opaline_fleet::scripts::{RunAction, RunTable, script_env};
use std::path::Path;

fn action(name: &str, command: &str, mode: &str) -> RunAction {
    RunAction {
        name: name.into(),
        command: command.into(),
        stop_command: String::new(),
        mode: mode.into(),
    }
}

/// A process that stays alive for about a minute on EVERY platform.
/// `ping -n` is the count flag only on Windows; on unix `-n` means
/// numeric-only output and the extra argument becomes a bogus host —
/// the process exits instantly and every liveness assertion races.
fn long_runner() -> &'static str {
    if cfg!(windows) { "ping -n 60 127.0.0.1" } else { "ping -c 60 127.0.0.1" }
}

fn medium_runner() -> &'static str {
    if cfg!(windows) { "ping -n 30 127.0.0.1" } else { "ping -c 30 127.0.0.1" }
}

#[test]
fn script_output_streams_and_env_arrives() {
    let tmp = tempfile::tempdir().unwrap();
    let env = script_env(tmp.path(), "ws1", tmp.path(), "main", 4103);
    // The script prints a contract variable — proof the env is real.
    let a = if cfg!(windows) {
        action("show", "echo %OPALINE_WORKSPACE_NAME%-%OPALINE_PORT%", "")
    } else {
        action("show", "echo $OPALINE_WORKSPACE_NAME-$OPALINE_PORT", "")
    };
    let mut table = RunTable::default();
    table.start(&a, tmp.path(), env).unwrap();

    // Wait for the short-lived process to finish.
    for _ in 0..50 {
        if table.active_names().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // After reaping, output is gone with the process — capture semantics
    // are: read while running. Re-run holding the process reference.
    let env = script_env(tmp.path(), "ws1", tmp.path(), "main", 4103);
    let a = if cfg!(windows) {
        action("show2", "echo %OPALINE_WORKSPACE_NAME%-%OPALINE_PORT% & exit 0", "")
    } else {
        action("show2", "echo $OPALINE_WORKSPACE_NAME-$OPALINE_PORT; exit 0", "")
    };
    table.start(&a, tmp.path(), env).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(400));
    let out = table.output("show2").unwrap_or_default();
    assert!(out.contains("ws1-4103"), "contract env in output, got: {out:?}");
}

#[test]
fn non_concurrent_refuses_second_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let env = script_env(tmp.path(), "ws1", tmp.path(), "main", 4104);
    // A process that stays alive: ping is on both platforms.
    let a = action("dev", medium_runner(), "non-concurrent");
    let mut table = RunTable::default();
    table.start(&a, tmp.path(), env.clone()).unwrap();
    assert_eq!(table.active_names(), vec!["dev".to_string()]);

    let second = table.start(&a, tmp.path(), env);
    assert!(second.is_err(), "non-concurrent must refuse a duplicate");
    table.stop_all();
    assert!(table.active_names().is_empty());
}

#[test]
fn stop_kills_long_runner() {
    let tmp = tempfile::tempdir().unwrap();
    let env = script_env(tmp.path(), "ws1", tmp.path(), "main", 4105);
    let a = action("dev", long_runner(), "");
    let mut table = RunTable::default();
    let key = table.start(&a, tmp.path(), env).unwrap();
    assert_eq!(table.active_names().len(), 1);

    table.stop(&key);
    assert!(table.active_names().is_empty(), "stopped process leaves no zombie");
    let _ = Path::new("unused");
}

/// O8-34 regression lock: parallel instances are the documented contract.
/// The name-keyed map made every second start DROP the first RunProcess —
/// and its Drop kills the whole process tree, so the second concurrent
/// start silently murdered the first. Both copies must now coexist, and
/// stopping one must leave the other untouched.
#[test]
fn parallel_instances_coexist_and_stop_independently() {
    let tmp = tempfile::tempdir().unwrap();
    let env = script_env(tmp.path(), "ws1", tmp.path(), "main", 4106);
    let a = action("dev", long_runner(), "");
    let mut table = RunTable::default();

    let first = table.start(&a, tmp.path(), env.clone()).unwrap();
    let second = table.start(&a, tmp.path(), env).unwrap();
    assert_ne!(first, second, "instances must be distinct handles");
    assert_eq!(table.active_count(), 2, "both parallel instances alive — the old map killed the first");

    table.stop(&first);
    assert_eq!(table.active_count(), 1, "stopping one instance must not touch the other");
    assert!(table.active_instances().contains(&second), "the surviving instance is the second one");

    table.stop(&second);
    assert_eq!(table.active_count(), 0);
}
