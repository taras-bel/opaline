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
    let a = action("dev", "ping -n 30 127.0.0.1", "non-concurrent");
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
    let a = action("dev", "ping -n 60 127.0.0.1", "");
    let mut table = RunTable::default();
    table.start(&a, tmp.path(), env).unwrap();
    assert_eq!(table.active_names().len(), 1);

    table.stop("dev");
    assert!(table.active_names().is_empty(), "stopped process leaves no zombie");
    let _ = Path::new("unused");
}
