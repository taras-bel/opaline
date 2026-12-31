//! The deterministic simulator: a game's `logic.js` — a pure rules
//! module with no DOM — run headless in boa with a seeded random source.
//! This is the check of MECHANICS, separate from the browser playtest's
//! check of presentation: a game can render beautifully and still be
//! unwinnable, and pixels will never tell you that.
//!
//! The module contract, deliberately tiny:
//!
//! ```js
//! export function setup(random)        -> state
//! export function validateAction(s, a) -> bool
//! export function applyAction(s, a)    -> state (may mutate and return)
//! export function isGameOver(s)        -> bool
//! export function viewFor(s)           -> summary object
//! export function referenceRoute()     -> optional: winning action list
//! ```
//!
//! Boa does not implement ES modules in a way that serves this — the
//! loader rewrites the export syntax into a plain object literal, which
//! is exactly the transformation the original did in TS with acorn.
//! The sandbox forbids Math.random and Date.now by substitution:
//! determinism is not a request, it is the environment.

use anyhow::Context;

/// Translate the module source into sandboxed script text. The rewrite
/// is string surgery on the export forms the contract uses — function
/// exports and nothing else, because a rules module that needs more is
/// not a rules module.
pub fn sandboxed_source(logic_js: &str) -> anyhow::Result<String> {
    let mut body = logic_js.to_string();

    // Forbidden ambient sources of nondeterminism — replaced, not just
    // blocked, so a module that slips and uses them still runs, but
    // deterministically. The slip is then visible in repeated-run
    // equality instead of hidden flaky passes.
    body = body.replace("Math.random", "__seeded_random");
    body = body.replace("Date.now", "__seeded_now");

    // Rewrite every `export function name(` into `function name(`,
    // collecting the names. One pass, no cleverness — the contract
    // sanctions exactly this form and nothing else.
    let mut exports = Vec::new();
    let mut rewritten = body.clone();
    while let Some(pos) = rewritten.find("export function ") {
        let after_start = pos + "export function ".len();
        let after = &rewritten[after_start..];
        let name_end = after.find('(').context("export function without a name is not in the contract")?;
        let name = after[..name_end].trim().to_string();
        if !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            anyhow::bail!("export function '{name}' — not a plain identifier, outside the contract");
        }
        exports.push(name);
        rewritten.replace_range(pos..after_start, "function ");
    }
    // Also strip bare `export ` prefixes on const — rare in rules
    // modules, cheap to tolerate.
    rewritten = rewritten.replace("export const ", "const ");

    let export_obj = exports
        .iter()
        .map(|n| format!("{n}: typeof {n} !== 'undefined' ? {n} : undefined"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!(
        "{rewritten}\n;\n__exports = {{ {export_obj} }};"
    ))
}

pub struct Simulation {
    pub ticks: u64,
    pub final_state_json: String,
    pub game_over: bool,
}

/// Run a scripted simulation: the rules module plus a list of actions
/// applied in order. `max_ticks` bounds the loop — an unwinnable game
/// must not cost the universe.
pub fn run_scripted(logic_js: &str, seed: u64, actions: &[serde_json::Value], max_ticks: u64) -> anyhow::Result<Simulation> {
    use boa_engine::{Context as BoaContext, Source};

    let source = sandboxed_source(logic_js)?;
    let mut ctx = BoaContext::default();

    // Install the seeded environment before the module evaluates.
    // A 32-bit LCG in float arithmetic — adequate for game logic, exact
    // in doubles, and identical on every platform the simulator runs on.
    let env = format!(
        "var __lcg_state = {}; function __seeded_random(){{ __lcg_state = (__lcg_state * 1664525 + 1013904223) % 4294967296; return __lcg_state / 4294967296; }} var __seeded_now = function(){{ return {}; }};",
        // Wrapping by design: any bit pattern is a valid LCG seed, and
        // u32::MAX+1 must not panic debug builds over a meaningless
        // arithmetic accident.
        (seed as u32).wrapping_add(1),
        seed.wrapping_mul(1000)
    );
    ctx.eval(Source::from_bytes(&env)).map_err(|e| anyhow::anyhow!("seeded env install failed: {e}"))?;

    ctx.eval(Source::from_bytes(&source)).map_err(|e| anyhow::anyhow!("logic.js evaluation failed: {e}"))?;

    let mut has = |name: &str| -> bool {
        ctx.eval(Source::from_bytes(&format!("typeof __exports.{name} === 'function'")))
            .map(|v| v.as_boolean().unwrap_or(false))
            .unwrap_or(false)
    };
    for required in ["setup", "validateAction", "applyAction", "isGameOver"] {
        if !has(required) {
            anyhow::bail!("logic.js is missing the required export '{required}'");
        }
    }

    // Setup with the seeded random — the seed is the simulator's, the
    // module's job is to consume it or ignore it deterministically.
    ctx.eval(Source::from_bytes("var __state = __exports.setup(__seeded_random);"))
        .map_err(|e| anyhow::anyhow!("setup() threw: {e}"))?;

    let mut ticks = 0u64;
    let mut game_over = false;
    let mut action_iter = actions.iter();
    loop {
        let over = ctx
            .eval(Source::from_bytes("__exports.isGameOver(__state)"))
            .map_err(|e| anyhow::anyhow!("isGameOver() threw: {e}"))?
            .as_boolean()
            .unwrap_or(false);
        if over {
            game_over = true;
            break;
        }
        if ticks >= max_ticks {
            break;
        }
        // Pilot precedence: when the module ships a referencePilot AND
        // the script has no explicit action for this tick, the pilot
        // flies — reactive routes cannot be static action lists, and a
        // survival game is exactly a reactive route.
        let scripted = action_iter.next().cloned();
        let action = match scripted {
            Some(a) => a,
            None => {
                let piloted = ctx
                    .eval(Source::from_bytes(
                        "typeof __exports.referencePilot === 'function' ? JSON.stringify(__exports.referencePilot(__state)) : null",
                    ))
                    .map_err(|e| anyhow::anyhow!("referencePilot() threw: {e}"))?;
                match piloted.as_string().map(|s| s.to_std_string_escaped()) {
                    Some(json_text) if json_text != "null" => {
                        serde_json::from_str(&json_text).unwrap_or(serde_json::json!({"type": "idle"}))
                    }
                    _ => serde_json::json!({"type": "idle"}),
                }
            }
        };
        let action_json = serde_json::to_string(&action)?;
        let valid = ctx
            .eval(Source::from_bytes(&format!("__exports.validateAction(__state, {action_json})")))
            .map_err(|e| anyhow::anyhow!("validateAction() threw: {e}"))?
            .as_boolean()
            .unwrap_or(false);
        if valid {
            ctx.eval(Source::from_bytes(&format!("__state = __exports.applyAction(__state, {action_json}) || __state;")))
                .map_err(|e| anyhow::anyhow!("applyAction() threw: {e}"))?;
        }
        ticks += 1;
    }

    let final_state_json = ctx
        .eval(Source::from_bytes("JSON.stringify(__exports.viewFor ? __exports.viewFor(__state) : __state)"))
        .map_err(|e| anyhow::anyhow!("state serialization failed: {e}"))?
        .as_string()
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_else(|| "{}".into());

    Ok(Simulation { ticks, final_state_json, game_over })
}

/// The reference-route contract: the module's own winning route must
/// actually win, and idling must not. A game whose reference route loses
/// is broken in a way no pixel inspection can see — this is exactly the
/// probe that justifies the simulator's existence.
pub fn verify_reference_route(logic_js: &str, seed: u64, route: &[serde_json::Value], max_ticks: u64) -> anyhow::Result<ReferenceVerdict> {
    let won = run_scripted(logic_js, seed, route, max_ticks)?;
    let idle = run_scripted(logic_js, seed, &[], max_ticks)?;
    Ok(ReferenceVerdict {
        reference_wins: won.game_over,
        idle_loses: !idle.game_over,
        reference_ticks: won.ticks,
        idle_ticks: idle.ticks,
        reference_final: won.final_state_json,
        idle_final: idle.final_state_json,
    })
}

pub struct ReferenceVerdict {
    pub reference_wins: bool,
    pub idle_loses: bool,
    pub reference_ticks: u64,
    pub idle_ticks: u64,
    pub reference_final: String,
    pub idle_final: String,
}
