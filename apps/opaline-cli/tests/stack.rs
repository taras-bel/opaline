//! The stacked-PR scenario (§2.5) on the real GitHub forge: a three-layer
//! stack, PRs targeting parent branches, bottom-up merge with retargeting,
//! and the restack cascade — the exact mechanics the doc specifies.
//!
//! Deterministic by design: file edits and commits are direct git, because
//! what is being verified here is fleet machinery — branch topology, PR
//! targeting, merge-time collapse — not agent judgment (the Helmor
//! scenario owns that half). One inference round proves the agent-facing
//! surface: a create-pr dispatched to a MIDDLE layer must open a PR whose
//! base is the parent branch, not main.
//!
//!   OPALINE_API_KEY=sk-... cargo test -p opaline-cli --test stack -- --ignored --nocapture
//!
//! Requires: gh authenticated (repo scope), network, OPALINE_API_KEY.

use std::path::{Path, PathBuf};
use std::time::Duration;
use std::process::Command;

const TESTBED: &str = "https://github.com/taras-bel/opaline-fleet-testbed.git";
const SLUG: &str = "taras-bel/opaline-fleet-testbed";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(
        out.status.success(),
        "git {:?} in {}: {}",
        args,
        dir.display(),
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

fn must(out: std::process::Output, what: &str) -> String {
    assert!(
        out.status.success(),
        "{what} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// gh helper — verification reads GitHub's own truth, never the fleet's
/// opinion of it.
fn gh(args: &[String]) -> String {
    let out = Command::new("gh").args(args).output().expect("gh runs");
    assert!(
        out.status.success(),
        "gh {:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The base ref of an open PR for a branch, per GitHub itself.
fn pr_base_on_github(head_branch: &str) -> Option<String> {
    let out = Command::new("gh")
        .args([
            "pr", "list",
            "--repo", SLUG,
            "--head", head_branch,
            "--json", "baseRefName,number",
        ])
        .output()
        .expect("gh runs");
    if !out.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).ok()?;
    parsed
        .as_array()?
        .first()
        .and_then(|pr| pr["baseRefName"].as_str())
        .map(|s| s.to_string())
}

fn wait_bounded(mut child: std::process::Child, budget: Duration, what: &str) -> std::process::Output {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().expect("child status readable") {
            Some(_) => return child.wait_with_output().expect("output collected"),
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

#[test]
#[ignore = "milestone verification: real GitHub, one inference round"]
fn stacked_prs_retarget_bottom_up() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the stack scenario");
        return;
    }
    let run_id = format!("{}{}", std::process::id(), &opaline_fleet::model::now_millis() % 100000);
    println!("== stack scenario run: {run_id}");
    let l1 = format!("lay1-{run_id}");
    let l2 = format!("lay2-{run_id}");
    let l3 = format!("lay3-{run_id}");
    let b1 = format!("opaline/{l1}");
    let b2 = format!("opaline/{l2}");
    let b3 = format!("opaline/{l3}");

    // ── Setup: clone testbed, register with the fleet ──
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let clone = tmp.path().join("testbed");
    let out = Command::new("git").args(["clone", TESTBED]).arg(&clone).output().expect("clone runs");
    assert!(out.status.success(), "clone: {}", String::from_utf8_lossy(&out.stderr));
    git(&clone, &["config", "user.email", "stack@opaline"]);
    git(&clone, &["config", "user.name", "Stack Scenario"]);
    git(&clone, &["fetch", "origin"]);
    if !clone.join("stack.txt").exists() {
        std::fs::write(clone.join("stack.txt"), "stack base\n").unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "-m", "stack scenario seed"]);
        git(&clone, &["push", "origin", "main"]);
    }
    must(opaline(&fleet_dir, &["repo", "add", &clone.display().to_string(), "--json"]), "repo add");

    // ── Build the three-layer stack the honest way: a layer's work lands
    // BEFORE the next layer forks — fork-time inheritance is the entire
    // semantic of stacking, and a child created earlier honestly does not
    // have it (that is what restack cascades are for). ──
    let repo_name = "testbed";
    let ws_root = fleet_dir.join("workspaces").join(repo_name);
    let mut layer_dirs: Vec<PathBuf> = Vec::new();
    let mut parent_arg: Vec<String> = Vec::new();
    for (i, name) in [&l1, &l2, &l3].iter().enumerate() {
        let mut args = vec!["workspace", "new", "--repo", repo_name, "--name", name];
        if let Some(p) = parent_arg.last() {
            args.push("--parent");
            args.push(p);
        }
        must(opaline(&fleet_dir, &args), &format!("create layer {}", i + 1));
        let dir = ws_root.join(name);
        assert!(dir.exists(), "worktree for {name} exists at {}", dir.display());
        std::fs::write(dir.join(format!("layer{}.txt", i + 1)), format!("work of layer {}\n", i + 1)).unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", &format!("layer {} work", i + 1)]);
        git(&dir, &["push", "-u", "origin", &format!("opaline/{name}")]);
        layer_dirs.push(dir);
        parent_arg.push(name.to_string());
    }
    println!("== three-layer stack built bottom-up, each forked with the parent's work in it");

    // Topology proof, the git half: layer2 inherited layer1's file at fork
    // time, layer3 the whole chain — stacking IS inheritance of committed
    // parent state.
    assert!(layer_dirs[1].join("layer1.txt").exists(), "layer2 inherited layer1's work");
    assert!(
        layer_dirs[2].join("layer1.txt").exists() && layer_dirs[2].join("layer2.txt").exists(),
        "layer3 inherited the whole chain beneath it"
    );
    println!("== fork topology verified on disk");

    // ── Restack cascade, before any merges: a fresh commit on layer 1
    // must reach BOTH descendants through `workspace restack`. ──
    std::fs::write(layer_dirs[0].join("layer1.txt"), "work of layer 1 — revised\n").unwrap();
    git(&layer_dirs[0], &["add", "."]);
    git(&layer_dirs[0], &["commit", "-m", "layer 1 revision"]);
    git(&layer_dirs[0], &["push"]);
    let restack = must(
        opaline(&fleet_dir, &["workspace", "restack", &format!("{repo_name}/{l1}"), "--json"]),
        "restack cascade",
    );
    println!("== restack output: {}", restack.lines().next().unwrap_or(""));
    // layer2 merged layer1's branch: the revision is on its disk.
    let l2_contents = std::fs::read_to_string(layer_dirs[1].join("layer1.txt")).unwrap();
    assert!(l2_contents.contains("revised"), "layer2 received the parent revision: {l2_contents}");
    // And the cascade recursed: layer3 merged layer2's branch, which
    // itself had just merged layer1 — the revision is two hops deep.
    let l3_contents = std::fs::read_to_string(layer_dirs[2].join("layer1.txt")).unwrap();
    assert!(l3_contents.contains("revised"), "layer3 received the revision through the cascade: {l3_contents}");
    // The cascade's merges are local — publish them so PRs see it.
    for dir in &layer_dirs[1..] {
        git(dir, &["push"]);
    }
    println!("== restack cascade verified two layers deep");

    // ── PR creation: layer 2's goes through the AGENT — the one inference
    // round, proving the prompt machinery targets the parent branch. ──
    let send = Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(["workspace", "run-action", &format!("{repo_name}/{l2}"), "create-pr"])
        .env("OPALINE_FLEET_DIR", &fleet_dir)
        .env("OPALINE_API_KEY", std::env::var("OPALINE_API_KEY").unwrap())
        .spawn()
        .expect("create-pr dispatch spawns");
    let out = wait_bounded(send, Duration::from_secs(600), "agent create-pr for layer 2");
    must(out, "agent create-pr for layer 2");
    assert_eq!(
        pr_base_on_github(&b2).as_deref(),
        Some(b1.as_str()),
        "the agent-opened PR for layer 2 targets layer 1's branch — not main"
    );
    println!("== agent create-pr targeted the parent branch on real GitHub");

    // Layers 1 and 3 get PRs deterministically — same gh machinery the
    // agent uses, no judgment involved.
    gh(&[
        "pr".into(), "create".into(), "--repo".into(), SLUG.into(),
        "--base".into(), "main".into(), "--head".into(), b1.clone(),
        "--title".into(), format!("stack layer 1 ({run_id})"),
        "--body".into(), "deterministic scenario PR".into(),
    ]);
    gh(&[
        "pr".into(), "create".into(), "--repo".into(), SLUG.into(),
        "--base".into(), b2.clone(), "--head".into(), b3.clone(),
        "--title".into(), format!("stack layer 3 ({run_id})"),
        "--body".into(), "deterministic scenario PR".into(),
    ]);
    assert_eq!(pr_base_on_github(&b1).as_deref(), Some("main"), "layer1 PR targets main");
    assert_eq!(pr_base_on_github(&b3).as_deref(), Some(b2.as_str()), "layer3 PR targets layer2");
    println!("== all three PRs open with correct bases");

    // ── Merge bottom-up through the production merge path — retargeting
    // is the mechanism under test. ──
    must(
        opaline(&fleet_dir, &["workspace", "run-action", &format!("{repo_name}/{l1}"), "merge"]),
        "merge layer 1",
    );
    // GitHub needs a breath to recompute after the retarget PATCH.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        pr_base_on_github(&b2).as_deref(),
        Some("main"),
        "after layer 1 merged, layer 2's PR was retargeted onto main — the stack collapsed one layer"
    );
    println!("== layer 2 retargeted onto main after layer 1 merge");

    // The local half of the collapse: layer2's parent pointer is gone —
    // its one-rule base is the default branch now.
    let list = must(opaline(&fleet_dir, &["workspace", "list", "--json"]), "workspace list");
    let rows: serde_json::Value = serde_json::from_str(&list).expect("list parses");
    let l2_row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["name"].as_str() == Some(l2.as_str()))
        .expect("layer2 row present");
    assert_eq!(
        l2_row["parent_id"].as_str().unwrap_or("x"),
        "",
        "layer2's parent collapsed to root after the merge"
    );
    println!("== parent collapse verified in the registry");

    must(
        opaline(&fleet_dir, &["workspace", "run-action", &format!("{repo_name}/{l2}"), "merge"]),
        "merge layer 2",
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        pr_base_on_github(&b3).as_deref(),
        Some("main"),
        "after layer 2 merged, layer 3's PR was retargeted onto main"
    );
    println!("== layer 3 retargeted onto main after layer 2 merge");

    must(
        opaline(&fleet_dir, &["workspace", "run-action", &format!("{repo_name}/{l3}"), "merge"]),
        "merge layer 3",
    );

    // ── Final truth: main on GitHub carries every layer's work. ──
    git(&clone, &["fetch", "origin"]);
    git(&clone, &["reset", "--hard", "origin/main"]);
    for i in 1..=3 {
        assert!(
            clone.join(format!("layer{i}.txt")).exists(),
            "main carries layer{i}'s work after the bottom-up merge"
        );
    }
    let final_contents = std::fs::read_to_string(clone.join("layer1.txt")).unwrap();
    assert!(final_contents.contains("revised"), "main carries the revised layer 1");
    println!("== STACK SCENARIO COMPLETE: 3-layer stack, agent-targeted PR, bottom-up retargeting, restack cascade");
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
