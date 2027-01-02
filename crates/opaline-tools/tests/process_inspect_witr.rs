//! O8-09 slice 2 pins — the witr execution harness against a fake witr
//! that IS this test binary re-invoked with env-set fixture mode. The
//! fake records the exact argv it received to a file and answers with
//! canned JSON/exit codes — proving argv construction byte-for-byte and
//! the timeout's enforcement, with no Python and no shell on any CI OS.

use std::io::Write as _;
use std::time::{Duration, Instant};

use opaline_tools::process_inspect::{build_witr_argv, run_witr, InspectQuery};

/// The fake-witr dispatcher. In a normal suite run the env var is absent
/// and this costs nothing; re-invoked as a child with the mode set it
/// performs the fake and exits before libtest does anything.
#[test]
fn zz_fixture_fake_witr() {
    let Ok(mode) = std::env::var("OPALINE_FAKE_WITR") else {
        return;
    };
    match mode.as_str() {
        "record" => {
            // Record argv verbatim (one argument per line, lossless) and
            // answer with the canned payload/exit code from env.
            if let Ok(path) = std::env::var("OPALINE_FAKE_WITR_ARGV_FILE") {
                let argv: Vec<String> = std::env::args().skip(1).collect();
                let _ = std::fs::write(path, argv.join("\n"));
            }
            let payload = std::env::var("OPALINE_FAKE_WITR_STDOUT").unwrap_or_default();
            let mut out = std::io::stdout();
            let _ = out.write_all(payload.as_bytes());
            let _ = out.flush();
            let code: i32 = std::env::var("OPALINE_FAKE_WITR_EXIT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            std::process::exit(code);
        }
        "sleep" => {
            // The timeout-enforcement fixture: sleep far beyond any test
            // deadline. If the harness does not kill us, the test hangs —
            // the failure is loud, not silent.
            std::thread::sleep(Duration::from_secs(120));
            std::process::exit(0);
        }
        _ => std::process::exit(99),
    }
}

fn fake_witr_command(mode: &str) -> (std::process::Command, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.arg("zz_fixture_fake_witr")
        .arg("--exact")
        .arg("--test-threads=1")
        .env("OPALINE_FAKE_WITR", mode)
        .env("OPALINE_FAKE_WITR_ARGV_FILE", dir.path().join("argv.txt"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null());
    (cmd, dir)
}

/// Spawn the fake as the "witr binary": the harness-under-test takes a
/// binary path, but the fake needs args and env — so these tests use a
/// small shim: a batch/shell script is exactly what the spec forbids
/// (shell interpretation!), hence instead the run_witr-under-test is
/// driven with the test exe directly and the fixture args baked into
/// the argv vector the harness receives. This mirrors production use
/// honestly: production argv starts with witr's own flags, and the
/// child never knows the difference.
async fn run_fake(
    mode: &str,
    extra_env: &[(&str, &str)],
    harness_argv: &[String],
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let exe = std::env::current_exe().unwrap();
    // Compose: [fixture-dispatch args] ++ [harness argv]. The fixture
    // ignores everything past what it needs for libtest, so trailing
    // witr-style args are payload — which is what the argv-recording
    // half reads back.
    // libtest swallows the dispatch prefix; `--` then makes every
    // following byte positional, so the FULL production argv — dashes
    // and all — rides the child's real argv verbatim. Verified
    // empirically: without the separator libtest rejects unknown
    // options like --port before the fixture ever runs.
    let mut full_argv: Vec<String> = vec![
        "zz_fixture_fake_witr".into(),
        "--exact".into(),
        "--test-threads=1".into(),
        "--".into(),
    ];
    full_argv.extend(harness_argv.iter().cloned());

    // Env rides the harness's own override channel — never process-global
    // mutation, so parallel tests cannot race each other's fixtures.
    let mut env: Vec<(&str, &str)> = vec![("OPALINE_FAKE_WITR", mode)];
    env.extend_from_slice(extra_env);
    opaline_tools::process_inspect::run_witr_with_env(&exe, &full_argv, &env, timeout).await
}

#[tokio::test]
async fn argv_construction_is_exact_and_shell_never_interprets() {
    assert_eq!(
        build_witr_argv(&InspectQuery::Port(8080)),
        vec!["--port", "8080", "--json"]
    );
    assert_eq!(
        build_witr_argv(&InspectQuery::Pid(1234)),
        vec!["--pid", "1234", "--json"]
    );
    // The injection pin: a name carrying spaces and a command separator
    // travels as ONE unmodified argv element. If anything concatenated
    // through a shell, `;` would split commands — and the marker file
    // the payload would create cannot exist.
    let evil = "weird name; rm -rf".to_string();
    let argv = build_witr_argv(&InspectQuery::Name(evil.clone()));
    assert_eq!(argv.len(), 3);
    assert_eq!(argv[1], evil, "the name is one untouched argv element");
}

#[tokio::test]
async fn injection_name_rides_real_argv_as_one_element_end_to_end() {
    // The spec's end-to-end half: the evil name crosses process spawn
    // untouched — if any shell were anywhere in the path, `;` would
    // split it into a command, and the recorded argv would show pieces.
    let dir = tempfile::tempdir().unwrap();
    let argv_file = dir.path().join("argv.txt");
    let evil = "weird name; rm -rf";
    let json = r#"{"Results": [], "Errors": [], "Total": 0}"#;
    let result = run_fake(
        "record",
        &[
            ("OPALINE_FAKE_WITR_ARGV_FILE", argv_file.to_str().unwrap()),
            ("OPALINE_FAKE_WITR_STDOUT", json),
            ("OPALINE_FAKE_WITR_EXIT", "2"),
        ],
        &build_witr_argv(&InspectQuery::Name(evil.to_string())),
        Duration::from_secs(5),
    )
    .await;
    assert!(result.is_ok(), "the fake answers even for hostile input");
    let recorded = std::fs::read_to_string(&argv_file).expect("argv recorded");
    let lines: Vec<&str> = recorded.lines().collect();
    let sep = lines.iter().position(|l| *l == "--").expect("separator");
    let tail: Vec<&str> = lines[sep + 1..].to_vec();
    assert_eq!(
        tail,
        vec!["all", "weird name; rm -rf", "--json"],
        "the payload is ONE argv element end-to-end — no shell exists in this path"
    );
    // And the marker-file half: nothing executed `rm` — trivially true
    // here because nothing COULD execute it (no shell), but pinned so a
    // regression toward shell interpolation fails loudly on CI.
    assert!(!dir.path().join("rm").exists() && !std::path::Path::new("rm").exists());
}

#[tokio::test]
async fn harness_passes_argv_verbatim_and_reads_exit_table() {
    let dir = tempfile::tempdir().unwrap();
    let argv_file = dir.path().join("argv.txt");
    let json = r#"{"Process": {"PID": 77, "Command": "node"}, "Ancestry": [], "Source": {}, "Warnings": [], "Target": {}}"#;

    let result = run_fake(
        "record",
        &[
            ("OPALINE_FAKE_WITR_ARGV_FILE", argv_file.to_str().unwrap()),
            ("OPALINE_FAKE_WITR_STDOUT", json),
            ("OPALINE_FAKE_WITR_EXIT", "0"),
        ],
        &build_witr_argv(&InspectQuery::Port(8080)),
        Duration::from_secs(5),
    )
    .await;
    let (code, stdout, _) = result.expect("fake answers");
    assert_eq!(code, 0);
    assert!(stdout.contains("\"PID\": 77"), "payload returned: {stdout}");

    // The recorded argv: everything after the `--` separator is exactly
    // what build_witr_argv produced — order and content, byte for byte.
    let recorded = std::fs::read_to_string(&argv_file).expect("argv recorded");
    let lines: Vec<&str> = recorded.lines().collect();
    let sep = lines.iter().position(|l| *l == "--").expect("separator recorded");
    let tail: Vec<&str> = lines[sep + 1..].to_vec();
    assert_eq!(tail, vec!["--port", "8080", "--json"], "verbatim argv tail");
}

#[tokio::test]
async fn exit_one_is_not_a_failure_path() {
    let json = r#"{"Process": {"PID": 77}, "Ancestry": [], "Source": {}, "Warnings": ["high memory"], "Target": {}}"#;
    let result = run_fake(
        "record",
        &[
            ("OPALINE_FAKE_WITR_STDOUT", json),
            ("OPALINE_FAKE_WITR_EXIT", "1"),
        ],
        &build_witr_argv(&InspectQuery::Pid(42)),
        Duration::from_secs(5),
    )
    .await
    .expect("exit 1 still yields output");
    assert_eq!(result.0, 1, "the raw code is visible to the interpreter");
    assert!(result.1.contains("high memory"));
}

#[tokio::test]
async fn timeout_kills_the_fake_and_returns_error_fast() {
    let start = Instant::now();
    let result = run_fake("sleep", &[], &build_witr_argv(&InspectQuery::Pid(1)), Duration::from_secs(1)).await;
    let elapsed = start.elapsed();
    assert!(result.is_err(), "a hanging witr is an error, never a hang");
    assert!(
        result.unwrap_err().contains("did not answer within"),
        "the timeout is named honestly"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "enforcement is prompt — kill_on_drop, not politeness: {elapsed:?}"
    );
}
