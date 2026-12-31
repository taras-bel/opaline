//! Game domain tests. The simulator tests run the REAL logic.js of the
//! bundled meteor-shower template — the content and the machinery are
//! verified against each other, because a template that fails the
//! harness is a bug in one of them and either way the suite must say so.

use opaline_game::manifest::GameManifest;
use opaline_game::simulate::{run_scripted, sandboxed_source};

fn logic_js() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/game-templates/meteor-shower/logic.js");
    std::fs::read_to_string(path).expect("the bundled template's logic.js must exist")
}

#[test]
fn bundled_manifest_passes_its_own_contract() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studios/game-templates/meteor-shower");
    let manifest = GameManifest::load(&dir).expect("the bundled game must pass its own gate");
    assert_eq!(manifest.id, "meteor-shower");
    assert!(manifest.has_logic_module);
    assert_eq!(manifest.remix.params.len(), 2);
    assert_eq!(manifest.remix.skins.len(), 2);
}

#[test]
fn sandbox_rewrite_strips_exports_and_collects_names() {
    let src = sandboxed_source("export function setup(r) { return {}; }\nexport function isGameOver(s) { return true; }\nconst x = 1;\n").unwrap();
    assert!(!src.contains("export function"), "no export syntax survives into the sandbox");
    assert!(src.contains("setup:"), "the exports object carries setup");
    assert!(src.contains("isGameOver:"), "the exports object carries isGameOver");
}

#[test]
fn determinism_proof_same_seed_same_outcome() {
    // The simulator's entire reason to exist: two runs with the same
    // seed must produce byte-identical finals — otherwise Math.random
    // leakage means the environment is lying about determinism.
    let logic = logic_js();
    let a = run_scripted(&logic, 42, &[], 500).unwrap();
    let b = run_scripted(&logic, 42, &[], 500).unwrap();
    assert_eq!(a.final_state_json, b.final_state_json, "same seed, same outcome — or the sandbox leaks");
    assert_eq!(a.ticks, b.ticks);
}

#[test]
fn reference_pilot_outlives_idling_decisively() {
    let logic = logic_js();
    // Idle: explicit idle actions every tick — scripted input has
    // precedence over the pilot, so these force the no-input behavior.
    // The ship parks mid-field and the meteor field — the SAME field
    // every run — eventually hits it.
    let idle_actions: Vec<serde_json::Value> = (0..2000).map(|_| serde_json::json!({"type": "idle"})).collect();
    let idle = run_scripted(&logic, 42, &idle_actions, 2000).unwrap();
    // Pilot: an empty script — actions run out instantly and the
    // module's reactive referencePilot flies the rest.
    let pilot = run_scripted(&logic, 42, &[], 2000).unwrap();

    eprintln!(
        "[sim] idle: over={} ticks={} final={} | pilot: over={} ticks={} final={}",
        idle.game_over, idle.ticks, idle.final_state_json, pilot.game_over, pilot.ticks, pilot.final_state_json
    );
    assert!(
        pilot.ticks > idle.ticks * 2 || pilot.ticks >= 1000,
        "the pilot must decisively outlive idling — pilot {} ticks vs idle {} ticks",
        pilot.ticks,
        idle.ticks
    );
}

/// O8-37 regression lock: the LCG seed install arithmetic must wrap, not
/// panic. `(seed as u32) + 1` with seed = u64::MAX overflows u32 in debug
/// builds — a meaningless arithmetic accident killing the simulation.
#[test]
fn extreme_seeds_do_not_panic_the_environment_install() {
    let logic = logic_js();
    // Must return (any outcome), never panic.
    let sim = run_scripted(&logic, u64::MAX, &[], 50).unwrap();
    assert!(sim.ticks > 0);
    // And wrapping arithmetic stays deterministic — same extreme seed,
    // same outcome.
    let again = run_scripted(&logic, u64::MAX, &[], 50).unwrap();
    assert_eq!(sim.final_state_json, again.final_state_json);
}
