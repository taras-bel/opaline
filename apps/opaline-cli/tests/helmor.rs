//! The Helmor scenario — the M3 milestone verification bar, exactly as the
//! product doc writes it: three workspaces in parallel, a conflict resolved
//! by the agent, PRs created and merged, auto-archive — repeatable from the
//! CLI, on the real GitHub forge, with evidence receipts on the PRs.
//!
//! Every fleet operation goes through the actual `opaline` binary — this
//! test is a user of the CLI, not a library consumer wearing a costume.
//! Agent steps run against production inference. Ignored by default: it
//! costs real tokens and real minutes; run it deliberately:
//!
//!   OPALINE_API_KEY=sk-... cargo test -p opaline-cli --test helmor -- --ignored --nocapture
//!
//! Requires: gh authenticated (repo scope), network, OPALINE_API_KEY.

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::process::Command;

const TESTBED: &str = "https://github.com/taras-bel/opaline-fleet-testbed.git";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(
        out.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn opaline(fleet_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .output()
        .expect("opaline binary runs")
}

/// Like `opaline` but spawned — for parallel dispatch.
fn opaline_spawn(fleet_dir: &Path, args: &[&str]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .spawn()
        .expect("opaline binary spawns")
}


/// wait_with_output has no timeout — a hung child is a deadlock, not a
/// failure. Inference rounds take minutes, so the budget is generous;
/// exceeding it means the process is stuck, which IS the bug we're here
/// to catch (the send-exit regression proved exactly that).
fn wait_bounded(mut child: std::process::Child, budget: Duration, what: &str) -> std::process::Output {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("child status readable") {
            Some(_) => {
                // Reap output through the standard plumbing.
                return child.wait_with_output().expect("output collected");
            }
            None => {
                if start.elapsed() > budget {
                    let _ = child.kill();
                    panic!("{what} exceeded its {budget:?} budget — the process hung");
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

fn must(out: std::process::Output, what: &str) -> String {
    assert!(
        out.status.success(),
        "{what} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
#[ignore = "milestone verification: real tokens, real GitHub, tens of minutes"]
fn helmor_scenario_end_to_end() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the Helmor scenario");
        return;
    }
    let run_id = format!("{}{}", std::process::id(), &opaline_fleet::model::now_millis() % 100000);
    let alpha = format!("alpha-{run_id}");
    let beta = format!("beta-{run_id}");
    let gamma = format!("gamma-{run_id}");
    println!("== helmir scenario run: {run_id}");

    // ── Setup: clone the testbed, seed the conflict file, push main ──
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let clone = tmp.path().join("testbed");
    let out = Command::new("git")
        .args(["clone", TESTBED])
        .arg(&clone)
        .output()
        .expect("clone runs");
    assert!(out.status.success(), "clone: {}", String::from_utf8_lossy(&out.stderr));
    git(&clone, &["config", "user.email", "helmor@opaline"]);
    git(&clone, &["config", "user.name", "Helmor Scenario"]);
    git(&clone, &["fetch", "origin"]);

    // calc.txt: the shared conflict surface. Line 2 is what alpha and beta
    // will both rewrite — incompatibly.
    let calc = "line one\nline two — untouched\nline three\n";
    std::fs::write(clone.join("calc.txt"), calc).unwrap();
    git(&clone, &["add", "."]);
    // Only commit if calc.txt doesn't exist upstream yet — reruns share the repo.
    let status = git(&clone, &["status", "--porcelain"]);
    if !status.is_empty() {
        git(&clone, &["commit", "-m", "scenario seed"]);
        git(&clone, &["push", "origin", "main"]);
    }

    // ── Register and create three workspaces, all through the CLI ──
    must(
        opaline(&fleet_dir, &["repo", "add", &clone.display().to_string()]),
        "repo add",
    );
    for name in [&alpha, &beta, &gamma] {
        must(
            opaline(&fleet_dir, &["workspace", "new", "--repo", "testbed", "--name", name]),
            "workspace new",
        );
    }
    println!("== three workspaces provisioned");

    // ── Parallel work: conflicting edits in alpha/beta, independent in gamma ──
    let task = |file_edit: &str| file_edit.to_string();
    let mut children = Vec::new();
    for (name, msg) in [
        (&alpha, task("In calc.txt, change line 2 to exactly: ALPHA was here. Change nothing else. Then stop.")),
        (&beta, task("In calc.txt, change line 2 to exactly: BETA rules this file. Change nothing else. Then stop.")),
        (&gamma, task("Create a file notes.md containing a one-line note about the weather. Then stop.")),
    ] {
        let address = format!("testbed/{name}");
        children.push((
            name.clone(),
            opaline_spawn(&fleet_dir, &["send", "--workspace", &address, &msg, "--mode", "full-auto"]),
        ));
    }
    for (name, child) in children {
        let out = wait_bounded(child, Duration::from_secs(12 * 60), "work send");
        assert!(
            out.status.success(),
            "work send for {name} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        println!("== work done in {name}");
    }

    // ── Ship phase 1: commit&push all three, in parallel — the agent-
    // dispatched actions through run-action, per the doc ──
    let mut children = Vec::new();
    for name in [&alpha, &beta, &gamma] {
        let address = format!("testbed/{name}");
        children.push((
            name.clone(),
            opaline_spawn(&fleet_dir, &["workspace", "run-action", &address, "commit-push"]),
        ));
    }
    for (name, child) in children {
        let out = wait_bounded(child, Duration::from_secs(5 * 60), "commit-push");
        assert!(
            out.status.success(),
            "commit-push for {name} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        println!("== pushed {name}");
    }

    // ── Ship phase 2: create PRs in parallel. Bodies must carry the
    // evidence receipt the milestone bar demands. ──
    let mut children = Vec::new();
    for name in [&alpha, &beta, &gamma] {
        let address = format!("testbed/{name}");
        children.push((
            name.clone(),
            opaline_spawn(&fleet_dir, &["workspace", "run-action", &address, "create-pr"]),
        ));
    }
    for (name, child) in children {
        let out = wait_bounded(child, Duration::from_secs(12 * 60), "create-pr");
        assert!(
            out.status.success(),
            "create-pr for {name} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        println!("== PR created for {name}");
    }

    // PRs exist on the real forge — verify with gh directly, not our own client.
    for branch_suffix in [&alpha, &beta, &gamma] {
        let branch = format!("opaline/{branch_suffix}");
        let out = Command::new("gh")
            .args(["pr", "list", "--repo", "taras-bel/opaline-fleet-testbed", "--head", &branch, "--json", "number,title"])
            .output()
            .expect("gh runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("\"number\""), "no PR for {branch}: {stdout}");
    }
    println!("== all three PRs exist on github");

    // ── Merge alpha first — auto-archive must shelve its workspace ──
    let address = format!("testbed/{alpha}");
    let out = must(
        opaline(&fleet_dir, &["workspace", "run-action", &address, "merge", "--json"]),
        "merge alpha",
    );
    println!("== alpha merged: {}", out.lines().next().unwrap_or(""));

    let listing = must(opaline(&fleet_dir, &["workspace", "list", "--json"]), "list");
    let rows: serde_json::Value = serde_json::from_str(&listing).expect("list json parses");
    let alpha_row = rows
        .as_array()
        .and_then(|a| a.iter().find(|r| r["name"].as_str() == Some(&alpha)))
        .expect("alpha row exists");
    assert_eq!(
        alpha_row["status"].as_str(),
        Some("archived"),
        "archive-on-merge must shelve alpha: {alpha_row}"
    );
    println!("== auto-archive verified on alpha");

    // ── Beta now conflicts with main. Pull latest creates the conflict;
    // the agent resolves it — the scenario's centerpiece. ──
    let address = format!("testbed/{beta}");
    let beta_path: PathBuf = {
        let row = rows
            .as_array()
            .and_then(|a| a.iter().find(|r| r["name"].as_str() == Some(&beta)))
            .expect("beta row");
        PathBuf::from(row["path"].as_str().unwrap())
    };
    // Pull latest — merge of origin/main into beta's branch. The conflict
    // is EXPECTED here: pull_latest surfaces it as state, not failure.
    let _ = opaline(&fleet_dir, &["workspace", "run-action", &address, "pull-latest"]);
    let conflicts = git(&beta_path, &["diff", "--name-only", "--diff-filter=U"]);
    assert!(
        conflicts.contains("calc.txt"),
        "calc.txt must be conflicted after pull-latest, got: {conflicts:?}"
    );
    println!("== conflict materialized in beta — dispatching the resolver");

    {
        let child = opaline_spawn(&fleet_dir, &["workspace", "run-action", &address, "resolve-conflicts"]);
        let out = wait_bounded(child, Duration::from_secs(12 * 60), "resolve-conflicts");
        assert!(
            out.status.success(),
            "resolve-conflicts beta failed:
stdout: {}
stderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // The resolution is real: no conflict markers, both intents present.
    let resolved = std::fs::read_to_string(beta_path.join("calc.txt")).expect("calc.txt readable");
    assert!(!resolved.contains("<<<<<<<"), "conflict markers survived: {resolved}");
    println!("== beta conflicts resolved by the agent");

    // ── Merge beta and gamma — the road's end ──
    for name in [&beta, &gamma] {
        let address = format!("testbed/{name}");
        must(
            opaline(&fleet_dir, &["workspace", "run-action", &address, "merge"]),
            "merge final",
        );
        println!("== merged {name}");
    }

    // ── Final verification on the forge's truth ──
    // main carries both intents — the agent's resolution made it through.
    git(&clone, &["fetch", "origin", "main"]);
    git(&clone, &["reset", "--hard", "origin/main"]);
    let final_calc = std::fs::read_to_string(clone.join("calc.txt")).expect("calc.txt on main");
    assert!(
        final_calc.contains("ALPHA"),
        "alpha's intent lost on main: {final_calc}"
    );
    assert!(
        final_calc.contains("BETA"),
        "beta's intent lost on main — resolution failed: {final_calc}"
    );

    // All three workspaces archived.
    let listing = must(opaline(&fleet_dir, &["workspace", "list", "--json"]), "final list");
    let rows: serde_json::Value = serde_json::from_str(&listing).unwrap();
    for name in [&alpha, &beta, &gamma] {
        let row = rows
            .as_array()
            .and_then(|a| a.iter().find(|r| r["name"].as_str() == Some(name)))
            .expect("row exists");
        assert_eq!(
            row["status"].as_str(),
            Some("archived"),
            "{name} must be archived at the end"
        );
    }

    // Evidence receipt on at least one PR — the milestone bar's paperwork.
    let branch = format!("opaline/{alpha}");
    let out = Command::new("gh")
        .args([
            "pr", "list", "--repo", "taras-bel/opaline-fleet-testbed",
            "--head", &branch, "--state", "all", "--json", "body",
        ])
        .output()
        .expect("gh runs");
    let body = String::from_utf8_lossy(&out.stdout);
    assert!(
        body.to_lowercase().contains("evidence"),
        "PR body must carry the evidence receipt: {body}"
    );

    println!("== HELMOR SCENARIO COMPLETE: 3 parallel workspaces, agent-resolved conflict, 3 merged PRs, auto-archive, evidence receipt");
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
