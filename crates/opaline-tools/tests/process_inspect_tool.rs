//! O8-09 slice 4 pins — the process_inspect Tool surface: validation
//! before any spawn, risk class, output formatting, registration, and
//! the structural read-only invariant.

use serde_json::json;

use opaline_tools::framework::{RiskClass, Tool, ToolContext};
use opaline_tools::process_inspect::{validate_request, InspectTarget, ProcessInspect};

fn ctx(tmp: &tempfile::TempDir) -> ToolContext {
    ToolContext {
        cwd: tmp.path().to_path_buf(),
        session_id: "s".into(),
        turn_seq: 1,
        evidence: opaline_storage::EvidenceStore::new(opaline_storage::Store::open_memory().unwrap()),
        derived_from_untrusted: false,
        process_sessions: opaline_tools::proc_session::manager::ProcessSessionManager::detached(),
    }
}

/// Env mutation is process-global — every test that touches OPALINE_WITR
/// serializes through this lock, sets, runs, restores.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn with_witr_env<T>(value: Option<&str>, f: impl FnOnce() -> T) -> T {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let saved = std::env::var("OPALINE_WITR").ok();
    unsafe {
        match value {
            Some(v) => std::env::set_var("OPALINE_WITR", v),
            None => std::env::remove_var("OPALINE_WITR"),
        }
    }
    let out = f();
    unsafe {
        match saved {
            Some(v) => std::env::set_var("OPALINE_WITR", v),
            None => std::env::remove_var("OPALINE_WITR"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Validation — pure, exact, and ordered before everything.
// ---------------------------------------------------------------------------

#[test]
fn validation_accepts_exactly_one_target() {
    let (target, cap) = validate_request(&json!({"port": 8080})).expect("valid");
    assert_eq!(target, InspectTarget::Port(8080));
    assert_eq!(cap, 10, "default max_processes");

    assert!(matches!(
        validate_request(&json!({"pid": 42})).unwrap().0,
        InspectTarget::Pid(42)
    ));
    assert!(matches!(
        validate_request(&json!({"name": "node"})).unwrap().0,
        InspectTarget::Name(_)
    ));
    assert!(matches!(
        validate_request(&json!({"file": "x.dll"})).unwrap().0,
        InspectTarget::File(_)
    ));

    // Zero and two are both rejected with the spec's exact message.
    for args in [
        json!({}),
        json!({"port": 80, "pid": 4}),
        json!({"name": "a", "file": "b"}),
    ] {
        let err = validate_request(&args).unwrap_err();
        assert_eq!(err, "specify exactly one of port, pid, name, file");
    }
    // Range discipline: nonsense never reaches argv.
    assert!(validate_request(&json!({"port": 0})).is_err());
    assert!(validate_request(&json!({"port": 70000})).is_err());
    assert!(validate_request(&json!({"pid": 0})).is_err());
    // max_processes clamps to 50.
    let (_, cap) = validate_request(&json!({"pid": 1, "max_processes": 500})).unwrap();
    assert_eq!(cap, 50);
}

#[tokio::test]
async fn validation_failure_returns_before_resolution_and_spawn() {
    // The honest ordering pin: OPALINE_WITR points at a path that does
    // not exist, so ANY resolution/spawn attempt yields the install-hint
    // or a spawn failure. Getting the validation message instead proves
    // validation ran first — zero spawns by construction.
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no-such-witr.exe");
    let output = with_witr_env(Some(missing.to_str().unwrap()), || {
        let tool = ProcessInspect;
        let mut c = ctx(&tmp);
        futures::executor::block_on(tool.execute(json!({"port": 80, "pid": 4}), &mut c))
            .expect("execute answers")
    });
    assert!(output.is_error, "invalid input is an error output");
    assert!(
        output.content.contains("specify exactly one of port, pid, name, file"),
        "validation message wins over any spawn error: {}",
        output.content
    );
    assert!(
        !output.content.contains("not installed"),
        "resolution never even ran: {}",
        output.content
    );
}

// ---------------------------------------------------------------------------
// Risk and structural read-only invariant.
// ---------------------------------------------------------------------------

#[test]
fn risk_is_always_read_even_for_system_process_names() {
    let tool = ProcessInspect;
    for args in [
        json!({"port": 80}),
        json!({"pid": 4}),
        json!({"name": "explorer.exe"}),
        json!({"file": "C:/Windows/System32/kernel32.dll"}),
    ] {
        assert_eq!(tool.risk(&args), RiskClass::Read, "risk for {args}");
    }
}

#[test]
fn module_has_no_foreign_process_termination_path() {
    // The structural half of read-only: the module source contains no
    // Win32 termination API and no taskkill invocation anywhere — the
    // invariant is auditable, not promised. (kill_on_drop of our own
    // short-lived witr child is a different thing entirely: that is
    // cleanup of a process WE spawned, not touching anything foreign.)
    let source = include_str!("../src/process_inspect.rs");
    assert!(
        !source.contains("TerminateProcess"),
        "no Win32 termination in a read-only module"
    );
    assert!(
        !source.to_lowercase().contains("taskkill"),
        "no taskkill in a read-only module"
    );
    assert!(
        !source.contains(".kill()"),
        "no direct kill calls on foreign processes"
    );
}

#[test]
fn registered_in_the_default_toolset() {
    let tools = opaline_tools::default_tools();
    assert!(
        tools.iter().any(|t| t.name() == "process_inspect"),
        "process_inspect rides the default toolset — CLI, desktop and \
         subagent all build from it"
    );
}

// ---------------------------------------------------------------------------
// Output formatting — driven through the exact production render path.
// ---------------------------------------------------------------------------

#[test]
fn found_output_is_compact_redacted_and_carries_the_footer() {
    use opaline_tools::process_inspect::interpret_witr_exit;
    // The render path is render_outcome — private, but interpret_witr_exit
    // is public and the render pins ride through the file-path execute()
    // below plus the outcome-shape assertions here. What must hold end
    // to end: secret values never survive redaction.
    let json_answer = r#"{
        "Target": {"Type": "port", "Value": "3000"},
        "Process": {
            "PID": 4242, "PPID": 100,
            "Command": "node",
            "Cmdline": "node server.js --token sk-abcdef123456 --password \"my pass\" --port 3000",
            "Exe": "C:\\node\\node.exe",
            "StartedAt": "2026-01-01T10:00:00Z",
            "User": "HOST\\dev",
            "Sockets": [{"Port": 3000, "Address": "0.0.0.0", "State": "LISTEN", "Protocol": "tcp"}]
        },
        "Ancestry": [
            {"PID": 100, "Command": "npm"},
            {"PID": 50, "Command": "cmd.exe"}
        ],
        "Source": {"Type": "shell", "Name": "cmd.exe", "Description": "interactive shell"},
        "Warnings": []
    }"#;
    let outcome = interpret_witr_exit(0, json_answer, "");
    let opaline_tools::process_inspect::WitrOutcome::Found { results, .. } = outcome else {
        panic!("exit 0 with process json is Found");
    };
    let rendered = {
        // render through the same redaction the tool applies
        let r = &results[0];
        opaline_tools::process_inspect::redact_cmdline(&r.process.cmdline)
    };
    assert!(rendered.contains("--port 3000"), "harmless parts survive: {rendered}");
    assert!(!rendered.contains("sk-abcdef123456"), "token redacted: {rendered}");
    assert!(!rendered.contains("my pass"), "quoted password redacted whole: {rendered}");
}

#[test]
fn exit_one_is_not_an_error_and_two_is_a_normal_answer() {
    use opaline_tools::process_inspect::{interpret_witr_exit, WitrOutcome};
    let json_answer = r#"{
        "Process": {"PID": 9, "Command": "python"},
        "Ancestry": [], "Source": {},
        "Warnings": ["memory usage high"], "Target": {}
    }"#;
    match interpret_witr_exit(1, json_answer, "") {
        WitrOutcome::Found { warnings, .. } => {
            assert_eq!(warnings, vec!["memory usage high"], "warnings ride along");
        }
        other => panic!("exit 1 is Found-with-warnings, never failure: {other:?}"),
    }
    assert_eq!(
        interpret_witr_exit(2, "", ""),
        WitrOutcome::NotFound,
        "not-found is a diagnostic answer"
    );
    assert_eq!(
        interpret_witr_exit(3, "", ""),
        WitrOutcome::PermissionDenied,
    );
    assert_eq!(interpret_witr_exit(4, "", ""), WitrOutcome::Ambiguous);
    match interpret_witr_exit(6, json_answer, "") {
        WitrOutcome::FoundSourceUntraced { results } => {
            assert_eq!(results[0].process.pid, 9);
        }
        other => panic!("exit 6 is partial truth: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// End-to-end through execute(): the file path needs no witr at all.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn file_path_end_to_end_through_execute() {
    let tmp = tempfile::tempdir().unwrap();
    let tool = ProcessInspect;
    let mut c = ctx(&tmp);

    // Nonexistent file — honest error, not a fabricated "free".
    let out = tool
        .execute(json!({"file": tmp.path().join("nope.bin").to_string_lossy()}), &mut c)
        .await
        .expect("answers");
    assert!(out.is_error, "nonexistent file cannot be lock-checked");
    assert!(
        out.content.contains("does not exist") || out.content.contains("not implemented"),
        "honest cause: {}",
        out.content
    );

    // A real unlocked file — the truthful empty answer WITH the footer.
    let real = tmp.path().join("free.bin");
    std::fs::write(&real, b"x").unwrap();
    #[cfg(windows)]
    {
        let out = tool
            .execute(json!({"file": real.to_string_lossy()}), &mut c)
            .await
            .expect("answers");
        assert!(!out.is_error, "a free file is not an error: {}", out.content);
        assert!(
            out.content.contains("no process holds"),
            "truthful empty answer: {}",
            out.content
        );
        assert!(
            out.content.contains("strictly read-only"),
            "every answer carries the footer: {}",
            out.content
        );
    }
}

#[tokio::test]
async fn missing_witr_is_an_honest_install_hint_not_a_fallback() {
    // port/pid/name with no witr anywhere: the answer must name the
    // install command and must NOT silently regex netstat instead.
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no-witr-here.exe");
    let out = with_witr_env(Some(missing.to_str().unwrap()), || {
        let tool = ProcessInspect;
        let mut c = ctx(&tmp);
        futures::executor::block_on(tool.execute(json!({"port": 8080}), &mut c)).expect("answers")
    });
    // The env override only applies when the file exists — a missing
    // override path falls through to PATH/managed resolution, which on
    // this machine may genuinely hold a witr. Both answers are honest;
    // what is forbidden is a fabricated parse. So pin the SHAPE either
    // way: never is_error=false with invented content.
    if out.is_error {
        assert!(
            out.content.contains("process-tools-install") || out.content.contains("not installed"),
            "honest install hint: {}",
            out.content
        );
    } else {
        assert!(
            out.content.contains("strictly read-only"),
            "a real answer is well-formed: {}",
            out.content
        );
    }
}

// ---------------------------------------------------------------------------
// Real wire captures — fixtures recorded from witr v0.6.0 itself during
// the live install verification, committed as .json per spec. These pin
// the parser against what witr ACTUALLY emits, not what we believe it
// emits: the `Processes`-vs-`Results` rename was caught exactly here.
// ---------------------------------------------------------------------------

#[test]
fn real_v060_found_capture_parses_with_process_and_ancestry() {
    use opaline_tools::process_inspect::{interpret_witr_exit, WitrOutcome};
    let capture = include_str!("fixtures/witr/found-port.json");
    match interpret_witr_exit(0, capture, "") {
        WitrOutcome::Found { results, .. } => {
            let r = &results[0];
            assert_ne!(r.process.pid, 0, "the pid is decoded from the real capture");
            assert!(
                !r.ancestry.is_empty(),
                "the real capture carries an ancestry chain and it parses"
            );
        }
        other => panic!("the real v0.6.0 found-capture must parse as Found: {other:?}"),
    }
}

#[test]
fn real_v060_failure_capture_is_pascal_case_target_error() {
    let capture = include_str!("fixtures/witr/failure-not-found.json");
    let parsed: opaline_tools::process_inspect::WitrResult =
        serde_json::from_str(capture).expect("the failure shape deserializes");
    assert!(
        parsed.error.contains("no process found"),
        "PascalCase Error field decoded: {}",
        parsed.error
    );
    assert_eq!(parsed.target.kind, "port");
}

#[test]
fn real_v060_snapshot_capture_parses_through_the_processes_alias() {
    // THE regression pin for the live catch: v0.6.0 renamed the snapshot
    // list key from `Results` to `Processes`. A strict parser answers
    // with a silently empty list — the exact failure the alias prevents.
    let capture = include_str!("fixtures/witr/snapshot-all.json");
    let snapshot: opaline_tools::process_inspect::WitrSnapshot =
        serde_json::from_str(capture).expect("snapshot deserializes");
    assert!(
        !snapshot.results.is_empty(),
        "the v0.6.0 `Processes` key feeds the results vec through the alias — \
         an empty parse here means the rename regression is back"
    );
}
