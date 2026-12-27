//! End-to-end proof of the kill-job contract: a probe process assigns
//! its child to its OWN job object and is then killed ungracefully.
//! The child — a grandchild of this test — must die with the probe,
//! because that is the entire point: trees die with their owner,
//! however the owner dies.

#![cfg(windows)]

use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Probe mode, re-invoked as this same test binary: spawn a long-lived
/// child, assign it to our job, then sleep forever. The outer test kills
/// us; the kernel must take the child down with our corpse.
#[test]
fn probe_spawns_child_then_waits_forever() {
    if std::env::var("OPALINE_JOB_PROBE").is_err() {
        return; // outer invocation — the real test drives below
    }
    let child = Command::new("ping")
        .args(["-t", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("ping spawns");
    opaline_core::process_tree::assign_to_kill_job(child.id());
    println!("probe ready, child pid {}", child.id());
    // Sleep forever — the outer test kills us ungracefully.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn ping_running() -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq ping.exe", "/NH"])
        .output()
        .expect("tasklist runs");
    String::from_utf8_lossy(&out.stdout).to_lowercase().contains("ping.exe")
}

#[test]
fn tree_dies_with_the_ungracefully_killed_owner() {
    if std::env::var("OPALINE_JOB_PROBE").is_ok() {
        return; // probe mode — the probe test above runs instead
    }
    // Hygiene: no stray pings from earlier crashed runs.
    let pings_before = ping_running();

    let exe = std::env::current_exe().unwrap();
    let mut probe: Child = Command::new(exe)
        .args(["probe_spawns_child_then_waits_forever", "--exact", "--nocapture"])
        .env("OPALINE_JOB_PROBE", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Give the probe time to spawn+assign its ping.
    let mut ping_seen = pings_before;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(250));
        if ping_running() != pings_before {
            ping_seen = true;
            break;
        }
    }
    assert!(ping_seen, "the probe's ping never appeared — setup broken, verdict meaningless");

    // The ungraceful death: no cleanup, no drop order, a hard kill.
    probe.kill().unwrap();
    let _ = probe.wait();

    // The kernel closes the probe's job handle — ping must die within
    // a short grace (job teardown is immediate, but scheduling is not).
    let mut died = false;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(250));
        if ping_running() == pings_before {
            died = true;
            break;
        }
    }
    if !died {
        // Never leave litter behind a failing test.
        let _ = Command::new("taskkill").args(["/F", "/IM", "ping.exe"]).output();
    }
    assert!(died, "the grandchild survived its owner's ungraceful death — the job contract is broken");
}
