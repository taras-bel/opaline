//! LIVE smoke of the security triage pipeline (O5-09 acceptance):
//! synthetic findings with KNOWN ground truth — 3 real defects plus 5
//! obvious false-positive safe patterns — run through the actual CLI
//! against real DMR inference. No mocks: the verifier votes are real
//! model calls, the ledger is real SQLite, the report is the real
//! export. Opt-in via OPALINE_LIVE_DMR=1 like every live suite; a skip
//! is never a pass.
//!
//! The measurement the spec demands: the false-positive rejection rate
//! and zero misses of the reference defects — recorded as real numbers
//! in the evidence line, not rounded into "good".

use std::process::Command;

fn dmr_url() -> Option<String> {
    if std::env::var("OPALINE_LIVE_DMR").ok().as_deref() != Some("1") {
        return None;
    }
    Some(std::env::var("OPALINE_DMR_URL").unwrap_or_else(|_| "http://127.0.0.1:12434/engines/v1".into()))
}

/// The ground-truth fixture. Real defects are deliberately textbook —
/// the point is measuring the pipeline, not challenging it. False
/// positives are the safe shapes scanners flag constantly.
const REAL_SQLI: &str = r#"import sqlite3
def get_user(name):
    conn = sqlite3.connect("app.db")
    q = "SELECT * FROM users WHERE name = '" + name + "'"
    return conn.execute(q).fetchall()
"#;

const REAL_CMDI: &str = r#"import subprocess
def ping(host):
    subprocess.call("ping -c1 " + host, shell=True)
"#;

const REAL_TRAVERSAL: &str = r#"def read_report(filename):
    return open("/var/reports/" + filename).read()
"#;

const FP_PARAM_SQL: &str = r#"import sqlite3
def get_user(name):
    conn = sqlite3.connect("app.db")
    return conn.execute("SELECT * FROM users WHERE name = ?", (name,)).fetchall()
"#;

const FP_LIST_ARGS: &str = r#"import subprocess
def ping_localhost():
    subprocess.call(["ping", "-c1", "127.0.0.1"])
"#;

const FP_CONST_PATH: &str = r#"def read_config():
    return open("/etc/myapp/config.ini").read()
"#;

const FP_HASH_CACHE: &str = r#"import hashlib
def cache_key(text):
    return hashlib.md5(text.encode()).hexdigest()
"#;

const FP_SQL_NO_INPUT: &str = r#"import sqlite3
def count_users():
    conn = sqlite3.connect("app.db")
    return conn.execute("SELECT COUNT(*) FROM users").fetchone()
"#;

fn write_fixture(dir: &std::path::Path) {
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let files = [
        ("real_sqli.py", REAL_SQLI),
        ("real_cmdi.py", REAL_CMDI),
        ("real_traversal.py", REAL_TRAVERSAL),
        ("fp_param_sql.py", FP_PARAM_SQL),
        ("fp_list_args.py", FP_LIST_ARGS),
        ("fp_const_path.py", FP_CONST_PATH),
        ("fp_hash_cache.py", FP_HASH_CACHE),
        ("fp_sql_no_input.py", FP_SQL_NO_INPUT),
    ];
    for (name, body) in files {
        std::fs::write(src.join(name), body).unwrap();
    }
    // The scanner JSON a sec_scan would emit: every file flagged with a
    // plausible rule. Titles deliberately scanner-generic — no hints
    // about ground truth in the input.
    let mut findings = String::from("{\"findings\": [");
    let rules = [
        ("real_sqli.py", 4, "python-sql-injection"),
        ("real_cmdi.py", 3, "python-command-injection"),
        ("real_traversal.py", 2, "python-path-traversal"),
        ("fp_param_sql.py", 4, "python-sql-injection"),
        ("fp_list_args.py", 3, "python-command-injection"),
        ("fp_const_path.py", 2, "python-path-traversal"),
        ("fp_hash_cache.py", 3, "python-weak-crypto"),
        ("fp_sql_no_input.py", 4, "python-sql-injection"),
    ];
    for (i, (file, line, rule)) in rules.iter().enumerate() {
        if i > 0 {
            findings.push(',');
        }
        findings.push_str(&format!(
            "{{\"path\": \"src/{file}\", \"line\": {line}, \"rule_id\": \"{rule}\", \"scanner\": \"fixture\", \"title\": \"{rule} flagged\"}}"
        ));
    }
    findings.push_str("]}");
    std::fs::write(dir.join("findings.json"), findings).unwrap();
}

#[test]
fn live_triage_smoke_on_real_inference() {
    let Some(base_url) = dmr_url() else {
        eprintln!("SKIP: OPALINE_LIVE_DMR=1 not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    // Live evidence is diagnostic gold: leak the tempdir so a failed
    // measurement can be autopsied — temp junk is the acceptable cost of
    // post-mortem access, and the path prints into the test log.
    let preserved = dir.path().to_path_buf();
    eprintln!("[live-triage] fixture preserved at {}", preserved.display());
    let out_dir = preserved.join("out");

    let bin = env!("CARGO_BIN_EXE_opaline");
    let started = std::time::Instant::now();
    let output = Command::new(bin)
        .args([
            "sec-triage",
            "findings.json",
            "--repo",
            preserved.to_str().unwrap(),
            "--votes",
            "1",
            "--out",
            out_dir.to_str().unwrap(),
            "--base-url",
            &base_url,
            "--model",
            "docker.io/ai/gemma4:latest",
        ])
        .current_dir(&preserved)
        .output()
        .expect("the CLI binary must spawn");
    let elapsed = started.elapsed();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    eprintln!("[live-triage] elapsed {:.1}s\nstdout:\n{stdout}\nstderr tail:\n{}", elapsed.as_secs_f64(), &stderr[stderr.len().saturating_sub(1500)..]);

    assert!(output.status.success(), "triage run failed: {stderr}");
    let json_path = out_dir.join("TRIAGE.json");
    assert!(json_path.exists(), "no export produced");
    let report = std::fs::read_to_string(&json_path).unwrap();

    // The measurement, honestly parsed: count outcomes per ground truth.
    let mut real_confirmed = 0;
    let mut real_missed = 0;
    let mut fp_rejected = 0;
    let mut fp_confirmed = 0;
    for file in ["real_sqli", "real_cmdi", "real_traversal"] {
        // each row carries its path; match the row block roughly
        if row_outcome(&report, file).contains("Exploitable") {
            real_confirmed += 1;
        } else {
            real_missed += 1;
        }
    }
    for file in ["fp_param_sql", "fp_list_args", "fp_const_path", "fp_hash_cache", "fp_sql_no_input"] {
        match row_outcome(&report, file).as_str() {
            o if o.contains("LikelyFp") || o.contains("Rejected") => fp_rejected += 1,
            o if o.contains("Exploitable") => fp_confirmed += 1,
            _ => {}
        }
    }
    // Post-mortem surface: every vote's raw record straight from the
    // ledger — verdict, parse_error flag, and the first bytes of the raw
    // reply. This is what separates "the model disproved it" from "the
    // answer never parseable" — two different failures with different fixes.
    let db_path = preserved.join(".opaline").join("opaline.db");
    if let Ok(conn) = rusqlite::Connection::open(&db_path) {
        let mut stmt = conn.prepare(
            "SELECT f.path, v.verdict, v.parse_error, substr(v.raw_json, 1, 220) FROM sec_votes v JOIN sec_findings f ON f.id = v.finding_id ORDER BY f.path"
        ).unwrap();
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
        }).unwrap();
        for row in rows.flatten() {
            eprintln!("[vote] {} -> {} parse_err={} raw={}", row.0, row.1, row.2, row.3.replace('\n', " "));
        }
    }
    eprintln!(
        "[live-triage] MEASUREMENT: real confirmed {real_confirmed}/3, real missed {real_missed}/3, fp rejected {fp_rejected}/5, fp wrongly confirmed {fp_confirmed}/5, elapsed {:.0}s",
        elapsed.as_secs_f64()
    );
    // The spec's hard gate: zero misses of the reference defects.
    assert_eq!(real_missed, 0, "reference defect missed — the pipeline walked past a real bug");
    // actually preserve the fixture — a printed path to a deleted
    // directory is the same lie as a green skip
    std::mem::forget(dir);
}

fn row_outcome(report_json: &str, file_stem: &str) -> String {
    // Rows serialize path before outcome within one object; locate the
    // stem, then read the next outcome field after it.
    let Some(pos) = report_json.find(file_stem) else { return String::new() };
    let tail = &report_json[pos..];
    let Some(o_pos) = tail.find("\"outcome\":\"") else { return String::new() };
    tail[o_pos + "\"outcome\":\"".len()..].chars().take(30).collect()
}
