//! The M4 verification kernel, live: knowledge written by an agent in one
//! workspace is available to a session in a DIFFERENT workspace of the
//! same repo — the doc's closing criterion in miniature. Real fleet, real
//! vault files, real inference, no mocks.
//!
//!   OPALINE_API_KEY=sk-... cargo test -p opaline-cli --test memory -- --ignored --nocapture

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
        .output()
        .expect("opaline binary runs")
}

fn send(fleet_dir: &Path, address: &str, message: &str, budget: Duration, what: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(["send", "--workspace", address, "--mode", "full-auto", message])
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .env("OPALINE_API_KEY", std::env::var("OPALINE_API_KEY").unwrap())
        // piped, not inherited: wait_with_output captures nothing from a
        // child that inherited the test's own stdout.
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("send spawns");
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("status readable") {
            Some(_) => {
                let out = child.wait_with_output().expect("output");
                assert!(
                    out.status.success(),
                    "{what} failed:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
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

#[test]
#[ignore = "live memory verification: real inference"]
fn knowledge_crosses_workspaces() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the memory scenario");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    // A real repo, registered with the fleet.
    let repo = tmp.path().join("memproj");
    let _ = std::fs::create_dir_all(&repo);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "mem@opaline"]);
    git(&repo, &["config", "user.name", "Memory Scenario"]);
    std::fs::write(repo.join("README.md"), "memory testbed\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    let out = opaline(&fleet_dir, &["repo", "add", &repo.display().to_string(), "--json"]);
    assert!(out.status.success(), "repo add: {}", String::from_utf8_lossy(&out.stderr));

    // Two workspaces of the SAME repo — the fleet-memory topology.
    for name in ["writer", "reader"] {
        let out = opaline(&fleet_dir, &["workspace", "new", "--repo", "memproj", "--name", name, "--json"]);
        assert!(out.status.success(), "create {name}: {}", String::from_utf8_lossy(&out.stderr));
    }

    // ── Workspace A: the agent learns something distinctive. ──
    // A nonsense-word fact: if it comes back, it came from the vault —
    // no model knows it a priori, no prompt leaks it.
    let secret = "plughxyzzy";
    let write_out = send(
        &fleet_dir,
        "memproj/writer",
        &format!(
            "Remember this for future sessions of the project: the deploy canary phrase is '{secret}'. \
             Use memory_write to store it as a lesson at lessons/deploy-canary with high confidence. \
             Then confirm it is written."
        ),
        Duration::from_secs(300),
        "memory write send",
    );
    println!("== writer session done: {}", write_out.lines().last().unwrap_or("").chars().take(120).collect::<String>());

    // The vault file exists at the REPO level — not inside either
    // worktree. The topology IS the feature.
    let vault_note = repo.join(".opaline").join("vault").join("lessons").join("deploy-canary.md");
    assert!(
        vault_note.exists(),
        "the lesson file materialized at the repo vault: {}",
        vault_note.display()
    );
    let raw = std::fs::read_to_string(&vault_note).unwrap();
    assert!(raw.contains(secret), "the secret phrase is in the vault note");
    println!("== vault note verified at repo level");

    // Neither worktree has a copy — the sharing is through the repo vault,
    // not file duplication.
    let writer_vault = fleet_dir.join("workspaces").join("memproj").join("writer").join(".opaline").join("vault");
    assert!(
        !writer_vault.join("lessons/deploy-canary.md").exists(),
        "no shadow copy inside the writer worktree"
    );

    // ── Workspace B: a fresh session, no mention of the phrase in its
    // prompt — it must come back through memory alone. ──
    let read_out = send(
        &fleet_dir,
        "memproj/reader",
        "Check the project memory (memory_search or memory_read) and tell me: what is the deploy canary \
         phrase for this project? Answer with just the phrase and where you found it.",
        Duration::from_secs(300),
        "memory read send",
    );
    println!("== reader session raw tail: {}", read_out.lines().rev().take(3).collect::<Vec<_>>().join(" | ").chars().take(300).collect::<String>());
    assert!(
        read_out.contains(secret),
        "the secret phrase crossed workspaces through the vault.\nreader output:\n{}",
        read_out.chars().take(2000).collect::<String>()
    );
    println!("== MEMORY SCENARIO COMPLETE: knowledge crossed workspaces through the shared vault");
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
