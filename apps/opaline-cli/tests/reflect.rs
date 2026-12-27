//! Live verification of the learning cycle's first trigger (§3.3): a
//! session does non-obvious work, `opaline reflect` resumes it, and the
//! vault gains an episode written by the agent itself — with provenance.
//! Real fleet, real inference, no mocks.
//!
//!   OPALINE_API_KEY=sk-... cargo test -p opaline-cli --test reflect -- --ignored --nocapture

use std::path::Path;
use std::time::Duration;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
}

fn opaline_ok(fleet_dir: &Path, args: &[&str], budget: Duration, what: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(args)
        .env("OPALINE_FLEET_DIR", fleet_dir)
        .env("OPALINE_API_KEY", std::env::var("OPALINE_API_KEY").unwrap())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawns");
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
#[ignore = "live reflection verification: real inference"]
fn reflection_writes_an_episode_with_provenance() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the reflection scenario");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let repo = tmp.path().join("refproj");
    let _ = std::fs::create_dir_all(&repo);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "ref@opaline"]);
    git(&repo, &["config", "user.name", "Reflect Scenario"]);
    // A non-obvious bug by design: python floor division rounds toward
    // negative infinity, so "average" of negative halves is wrong — the
    // classic gotcha a reflection SHOULD consider worth remembering.
    std::fs::write(
        repo.join("calc.py"),
        "def midpoint(a, b):\n    # the middle of two integers\n    return (a + b) // 2\n",
    )
    .unwrap();
    std::fs::write(repo.join("README.md"), "reflection testbed\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    let out = Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(["repo", "add", &repo.display().to_string(), "--json"])
        .env("OPALINE_FLEET_DIR", &fleet_dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "repo add: {}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(env!("CARGO_BIN_EXE_opaline"))
        .args(["workspace", "new", "--repo", "refproj", "--name", "fixer", "--json"])
        .env("OPALINE_FLEET_DIR", &fleet_dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "workspace new: {}", String::from_utf8_lossy(&out.stderr));

    // ── The work session: a genuine problem → diagnosis → solution arc. ──
    let work = opaline_ok(
        &fleet_dir,
        &[
            "send", "--workspace", "refproj/fixer", "--mode", "full-auto",
            "--session", "work-session",
            "midpoint(-5, 4) should be 0 or -1 depending on rounding, but our users expect the \
             arithmetic mean rounded toward zero. Check what calc.py actually computes for negative \
             inputs, figure out exactly why it is wrong, and fix it.",
        ],
        Duration::from_secs(300),
        "work session",
    );
    println!("== work session done: {}", work.lines().last().unwrap_or("").chars().take(100).collect::<String>());

    // ── The reflection trigger: same session resumed, agent distills. ──
    let refl = opaline_ok(
        &fleet_dir,
        &["reflect", "--workspace", "refproj/fixer", "--session", "work-session", "--mode", "full-auto"],
        Duration::from_secs(300),
        "reflection",
    );
    println!("== reflection output tail: {}", refl.lines().rev().take(4).collect::<Vec<_>>().join(" | ").chars().take(300).collect::<String>());

    // ── The vault must hold an episode the agent wrote itself. ──
    let episodes = repo.join(".opaline").join("vault").join("episodes");
    assert!(episodes.exists(), "episodes directory materialized: {}", episodes.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&episodes).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().map(|e| e == "md").unwrap_or(false) {
            found.push(p);
        }
    }
    assert!(!found.is_empty(), "at least one episode note exists — reflection output was:\n{}", refl.chars().take(1500).collect::<String>());
    let combined: String = found.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect::<Vec<_>>().join("\n");
    println!("== episode files: {:?}", found.iter().map(|p| p.file_name().unwrap().to_owned()).collect::<Vec<_>>());
    println!("== full episode contents:
{}", combined);
    assert!(combined.contains("type: episode") || combined.contains("type:episode"), "episode frontmatter type");
    // Provenance is mandatory per §3.2 — the session id must ride along.
    assert!(combined.contains("work-session"), "provenance carries the session id:\n{}", combined.chars().take(1200).collect::<String>());
    // The episode should reflect the actual diagnosis, not vaporware —
    // floor division was the mechanism.
    let mentions_mechanism = combined.to_lowercase().contains("floor") || combined.contains("//");
    assert!(mentions_mechanism, "the episode names the actual mechanism:\n{}", combined.chars().take(1200).collect::<String>());
    println!("== REFLECTION SCENARIO COMPLETE: episode with provenance in the vault");
}


/// The chained trigger: `--reflect` on send distills in the SAME session
/// immediately after the work turn — no separate command, no session id
/// bookkeeping on the caller. The episodes it writes must be the same
/// kind, because all triggers share the one prompt builder.
#[test]
#[ignore = "live reflection verification: real inference"]
fn reflect_flag_on_send_distills_without_a_separate_command() {
    if std::env::var("OPALINE_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        live_skip("OPALINE_API_KEY not set — the chained reflection scenario");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let repo = tmp.path().join("chainproj");
    let _ = std::fs::create_dir_all(&repo);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "chain@opaline"]);
    git(&repo, &["config", "user.name", "Chain Scenario"]);
    // Another genuine gotcha: shell redirection order — `2>&1 >file`
    // does NOT capture stderr, a classic. Small enough for one turn.
    std::fs::write(
        repo.join("run.sh"),
        "#!/bin/sh
# capture BOTH streams into build.log
build-command 2>&1 > build.log
",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "init"]);
    for args in [
        vec!["repo", "add", &repo.display().to_string(), "--json"],
        vec!["workspace", "new", "--repo", "chainproj", "--name", "fixer", "--json"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_opaline"))
            .args(&args)
            .env("OPALINE_FLEET_DIR", &fleet_dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    let out = opaline_ok(
        &fleet_dir,
        &[
            "send", "--workspace", "chainproj/fixer", "--mode", "full-auto", "--reflect",
            "run.sh tries to capture both stdout and stderr into build.log but the comment's intent              is broken — stderr does NOT end up in the file. Figure out exactly why the redirection              order defeats the intent, and fix the script.",
        ],
        Duration::from_secs(420),
        "chained reflect send",
    );
    println!("== chained output tail: {}", out.lines().rev().take(3).collect::<Vec<_>>().join(" | ").chars().take(240).collect::<String>());

    // One flag, no separate command — and the vault has an episode anyway.
    let episodes = repo.join(".opaline").join("vault").join("episodes");
    let found: Vec<_> = if episodes.exists() {
        std::fs::read_dir(&episodes)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.extension().map(|x| x == "md").unwrap_or(false))
            .collect()
    } else {
        Vec::new()
    };
    assert!(
        !found.is_empty(),
        "the chained --reflect trigger produced an episode with no separate command"
    );
    println!("== CHAINED REFLECTION COMPLETE: {} episode(s) from one send", found.len());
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
