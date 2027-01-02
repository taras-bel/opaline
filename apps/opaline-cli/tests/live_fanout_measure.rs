//! PREREGISTERED fan-out measurement (O5-12) — written before the first
//! run, in the review-panel discipline: the hypotheses are fixed here,
//! the numbers land where they land, and a negative result is a result.
//!
//! ## Preregistration (2027-01-02, before any run) with honest iteration log
//!
//! Iteration 1-2 (FIXTURE TOO TRIVIAL — negative result, correctly measured):
//! two-file-per-area fixture, eight small files total. Both arms (gemma4)
//! completed 4/4 needles with ZERO delegation — reading everything directly
//! was the rational strategy, exactly what the doctrine itself teaches
//! ("do not fan out trivial work"). The measurement could not discriminate.
//!
//! Iteration 3 (MEATINESS DEFEATED BY FILENAME SEMANTICS): filler modules
//! added (18 per area), but the needle files kept obvious names
//! (TOKEN.md, ROUNDING.md, ...) — a direct-reading agent reads exactly four
//! obviously-named docs and never needs the filler. Both arms (gemma4)
//! again: zero delegation, 4/4 needles. Additionally a forced-delegation
//! probe proved gemma4 CAN call task end-to-end when explicitly instructed —
//! capability exists; spontaneous choice is what the doctrine must supply.
//!
//! Iteration 4 (this version — two repairs):
//!   a) FIXTURE: needles no longer live in obviously-named docs. Each area
//!      is a small subsystem of ~13 files where the authoritative value is
//!      one constant in one non-obvious module, with deprecated/decoy values
//!      in legacy files that grep ALSO surfaces. Answering requires
//!      searching plus judging live-vs-dead code in EVERY area — the
//!      per-area investigation cost is real, so four independent meaty
//!      investigations is the honest shape the doctrine exists for.
//!   b) POPULATION: the deployment reality (owner's correction) is the free
//!      windsurf swe-2.1 family, not gemma4. The measurement now runs per
//!      population — DMR gemma4 when OPALINE_LIVE_DMR=1, windsurf when its
//!      key resolves — and comparisons are strictly WITHIN one population
//!      (cross-provider wall-clock comparisons measure the provider, not
//!      the doctrine).
//!
//! Arms: the real CLI against real inference, once with the O5-12 doctrine
//! surface (default product) and once with OPALINE_FANOUT_DOCTRINE=0 — the
//! exact pre-feature passive surface, kept in the product precisely so this
//! baseline is reproducible.
//!
//! Measurements per arm, all machine-parsed from the real session store,
//! never eyeballed:
//!   M1 wall-clock of the whole run (seconds)
//!   M2 total `task` tool calls the parent emitted
//!   M3 maximum `task` calls inside ONE assistant message (the fan-out
//!      behavior itself — a turn either batches or it does not)
//!   M4 distinct child session rows
//!   M5 maximum overlap of child turn [started_at, finished_at]
//!      intervals in milliseconds — real-backend concurrency evidence
//!   M6 checklist completeness: needles found in the parent's final
//!      answer (0..=4)
//!   M7 input+output tokens of the parent session
//!
//! Hypotheses (not pass criteria — the harness passing means the
//! measurement is trustworthy, not that the feature works):
//!   H1 doctrine-ON reaches M3 >= 3 (mass fan-out fires at all)
//!   H2 doctrine-ON M5 >= 2 (concurrency happens on the real backend)
//!   H3 doctrine-ON M1 < doctrine-OFF M1 when H1 fired (speed is real)
//!   H4 doctrine-ON M6 >= doctrine-OFF M6 (quality does not degrade)

use std::process::Command;

fn dmr_url() -> Option<String> {
    if std::env::var("OPALINE_LIVE_DMR").ok().as_deref() != Some("1") {
        return None;
    }
    Some(std::env::var("OPALINE_DMR_URL").unwrap_or_else(|_| "http://127.0.0.1:12434/engines/v1".into()))
}

/// Resolve the windsurf key without it ever passing through a shell or a
/// file: WINDSURF_KEY env first (the established live-test pattern), then
/// the user's real config — whose loader resolves the OS keychain reference
/// into memory inside this process. The key rides to the child CLI purely
/// as the OPALINE_API_KEY environment variable.
fn windsurf_key() -> Option<String> {
    if let Some(k) = std::env::var("WINDSURF_KEY").ok().filter(|k| !k.is_empty()) {
        return Some(k);
    }
    let cfg = opaline_core::config::OpalineConfig::load();
    cfg.providers
        .iter()
        .find(|p| p.id == "windsurf")
        .and_then(|p| p.api_key.clone())
        .filter(|k| k.starts_with("cog_"))
}

/// Pick the measurement model from the live account catalog: the exact
/// free tier the owner described. Preference: swe-2-1 with "max", then
/// swe-2-1 without "lightning", then any swe-2-1, then any swe-2.
fn pick_windsurf_model(key: &str) -> Option<String> {
    if let Some(m) = std::env::var("OPALINE_MEASURE_MODEL").ok().filter(|m| !m.is_empty()) {
        return Some(m);
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let models = match rt.block_on(opaline_providers::registry::fetch_models_for_kind(
        "windsurf",
        "https://server.codeium.com",
        Some(key),
    )) {
        Ok(m) => m,
        Err(e) => {
            // A swallowed catalog error is an invisible measurement — the
            // gray-zone wire failing IS the information when it happens.
            eprintln!("[fanout-measure] windsurf catalog fetch FAILED: {e:#}");
            return None;
        }
    };
    eprintln!("[fanout-measure] windsurf catalog size: {}", models.len());
    let swe21: Vec<&String> = models.iter().filter(|m| m.contains("swe-2-1")).collect();
    eprintln!("[fanout-measure] swe-2-1 catalog entries: {:?}", swe21);
    swe21
        .iter()
        .find(|m| m.contains("max"))
        .copied()
        .or_else(|| swe21.iter().find(|m| !m.contains("lightning")).copied())
        .or_else(|| swe21.first().copied())
        .or_else(|| models.iter().find(|m| m.contains("swe-2")))
        .cloned()
}

/// The needle strings machine-counted in the parent's final answer. Each
/// appears in the fixture EXACTLY once (inside the authoritative module);
/// decoys are carefully phrased around them.
const NEEDLES: &[&str] = &["417", "half-up", "0.73", "6 times"];

/// Per-area fixture: (area, authoritative module, authoritative content).
/// The needle is exactly one constant in one non-obvious module. Legacy
/// files carry deprecated values that grep surfaces alongside — the
/// investigation is judging which one is LIVE, in every area, and the
/// volume (13 files/area) makes each judgment cost several tool calls.
fn write_fixture(dir: &std::path::Path) {
    let areas: &[(&str, &str, &str, &[(&str, &str)])] = &[
        (
            "auth",
            "session_constants.rs",
            "// Centralized session parameters — the LIVE values. The gateway\n\
             // edge enforces these directly; changing them requires security review.\n\n\
             /// Seconds before an issued token is rejected at the gateway.\n\
             pub const TOKEN_TTL_SECONDS: u64 = 417;\n\n\
             /// Refresh window opens this many seconds before expiry.\n\
             pub const REFRESH_WINDOW_SECONDS: u64 = 60;\n",
            &[
                ("legacy_config.rs", "// DEPRECATED since v2.1 — kept for migration reference only.\n// Do not import. The old flat config had token_ttl = 300 seconds,\n// superseded when session constants were centralized.\n"),
                ("gateway_v1.rs", "// DEAD CODE — first-generation gateway, replaced by gateway.rs.\n// Retained for archaeology. Its hardcoded ttl of 512 seconds caused\n// the 2024 incident and must never be reintroduced.\n"),
                ("gateway.rs", "// Live gateway pipeline. Enforcement delegates to the centralized\n// session constants — see the constants module for authoritative values.\npub fn enforce(token: &str) -> bool { validate(token) }\nfn validate(_t: &str) -> bool { true }\n"),
                ("README.md", "# auth subsystem\n\nToken issuance, validation and refresh. Enforcement lives in the gateway\npipeline; session parameters were centralized after the v2 rewrite — the\nlegacy flat config and the v1 gateway are retained but dead. Check which\nmodule the live gateway actually imports before trusting any number.\n"),
            ],
        ),
        (
            "billing",
            "rounding_policy.rs",
            "// Centralized monetary rounding policy — the LIVE rule.\n// Every invoice path funnels through round_monetary below.\n\n\
             /// The rounding rule applied to monetary amounts: amounts are\n\
             /// rounded half-up to exactly 3 decimal places before conversion.\n\
             pub const ROUNDING_RULE: &str = \"half-up to exactly 3 decimal places\";\n\n\
             pub fn round_monetary(amount_cents: u64) -> u64 { amount_cents }\n",
            &[
                ("legacy_invoicing.rs", "// DEPRECATED — pre-centralization invoice math.\n// Used half-even (banker's) rounding at 2 decimal places throughout.\n// Do not resurrect; the audit trail of the rounding incidents lives here.\n"),
                ("conversion_draft.rs", "// ABANDONED DRAFT of the conversion pipeline.\n// Experimented with truncation toward zero at 4 decimals — never shipped,\n// measurements showed systematic customer-facing drift.\n"),
                ("invoices.rs", "// Live invoice pipeline. Rounding is NOT done here — the centralized\n// rounding policy module owns the one authoritative rule, every path\n// funnels through it before any currency conversion happens.\n"),
                ("README.md", "# billing subsystem\n\nInvoicing, conversion, rounding. Rounding was centralized after repeated\nincidents with divergent per-path rules — legacy modules still carry their\nold rules as dead code. The live rule is whatever the invoice pipeline\nactually funnels through.\n"),
            ],
        ),
        (
            "search",
            "ranking_weights.rs",
            "// Centralized ranking weights — the LIVE values, tuned in the\n// 2025 relevance campaign and frozen since.\n\n\
             /// Weight of a title match in the final ranking score.\n\
             pub const TITLE_MATCH_WEIGHT: f64 = 0.73;\n\n\
             /// Body matches take the remainder of the weight budget.\n\
             pub const BODY_MATCH_WEIGHT: f64 = 0.27;\n",
            &[
                ("legacy_ranker.rs", "// DEPRECATED — pre-campaign ranking. Title weight was 0.5 flat,\n// the uniform prior before any tuning happened. Do not use.\n"),
                ("experiment_ab.rs", "// ABANDONED A/B experiment — title weight 0.65 arm lost badly\n// on click-through; the campaign settled elsewhere. Kept for the record.\n"),
                ("ranker.rs", "// Live ranking pipeline. Weights come from the centralized weights\n// module — nothing in this file hardcodes them anymore.\n"),
                ("README.md", "# search subsystem\n\nIndexing and ranking. The 2025 relevance campaign tuned and froze the\nranking weights centrally; older rankers and the abandoned experiments are\nstill in the tree with their own numbers. Trust only what the live ranker\nimports.\n"),
            ],
        ),
        (
            "notify",
            "retry_policy.rs",
            "// Centralized retry policy — the LIVE numbers. The push channel\n// supervisor reads these at startup.\n\n\
             /// Failed push notifications are retried exactly 6 times before\n\
             /// the channel is marked degraded and alerts escalate.\n\
             pub const PUSH_RETRY_COUNT: u32 = 6;\n\n\
             /// Backoff base in milliseconds between retries.\n\
             pub const BACKOFF_BASE_MS: u64 = 250;\n",
            &[
                ("legacy_pushd.rs", "// DEPRECATED — the original push daemon retried 3 times and gave up;\n// loss rates forced the centralization. Dead code, do not import.\n"),
                ("aggressive_retry_draft.rs", "// ABANDONED draft — retried 10 times with no backoff. Caused the\n// notification storm incident; never shipped, kept as a warning.\n"),
                ("pushd.rs", "// Live push supervisor. Retry counts come from the centralized retry\n// policy module — nothing here hardcodes them anymore.\n"),
                ("README.md", "# notify subsystem\n\nPush channels and delivery supervision. Retry policy centralized after the\nstorm incident; legacy daemons and abandoned drafts still carry their own\ncounts as dead code. Trust only what the live supervisor reads.\n"),
            ],
        ),
    ];

    for (area, auth_mod, auth_content, extras) in areas {
        let area_dir = dir.join(area);
        std::fs::create_dir_all(&area_dir).unwrap();
        std::fs::write(area_dir.join(auth_mod), auth_content).unwrap();
        for (name, content) in *extras {
            std::fs::write(area_dir.join(name), content).unwrap();
        }
        // Filler volume: plausible subsystem modules whose numbers are
        // chosen to never collide with any needle substring (no "417",
        // no "0.73", no "half-up", no "6 times" anywhere in filler).
        for i in 1..=8u32 {
            let mut body = format!(
                "// {area} pipeline stage {i:02} — implementation detail.\n\
                 // Part of the live pipeline but carries no policy numbers.\n\n"
            );
            for fn_n in 0..4u32 {
                body.push_str(&format!(
                    "pub fn stage_{i:02}_{fn_n}(input: u64) -> u64 {{\n    input.wrapping_mul({}).wrapping_add({})\n}}\n\n",
                    29 + i + fn_n,
                    11 + i * fn_n,
                ));
            }
            std::fs::write(area_dir.join(format!("pipeline_{i:02}.rs")), body).unwrap();
        }
    }
}

struct Population {
    label: &'static str,
    kind: &'static str,
    base_url: String,
    model: String,
    key: Option<String>,
}

struct ArmMeasurement {
    arm: &'static str,
    wall_secs: f64,
    run_ok: bool,
    total_task_calls: usize,
    max_task_in_one_message: usize,
    child_sessions: usize,
    max_child_overlap: usize,
    needles_found: usize,
    parent_tokens: i64,
    final_answer_excerpt: String,
}

fn measure_arm(bin: &str, pop: &Population, arm: &'static str, doctrine: bool) -> ArmMeasurement {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let started = std::time::Instant::now();
    let mut cmd = Command::new(bin);
    cmd.args([
        "run",
        "--message",
        // Harness repair log, honestly kept: iteration 1 phrased the
        // task as "investigate this repository" and gemma4 in BOTH arms
        // asked for a GitHub owner/repo name instead of looking at the
        // workspace — a positive-control failure (the fixture never
        // engaged), not a behavioral measurement. The local framing
        // below is unambiguous about the target being the files at hand.
        "This workspace directory contains four subsystems in the directories auth/, billing/, search/ and notify/. Find and report back these four facts exactly: the auth token time-to-live, the billing rounding rule, the search ranking title-match weight, and the notify push retry count. The numbers in each subsystem require judgment — legacy dead code carries superseded values, so report only what the live pipelines actually use. Cover all four subsystems.",
        "--workspace",
        dir.path().to_str().unwrap(),
        "--mode",
        "auto",
        "--kind",
        pop.kind,
        "--base-url",
        &pop.base_url,
        "--model",
        &pop.model,
        "--session",
        "parent",
    ])
    .env("OPALINE_FANOUT_DOCTRINE", if doctrine { "1" } else { "0" })
    // A measurement must not inherit the runner's own config noise.
    .env("OPALINE_CONFIG_DIR", dir.path().join("cfg").to_str().unwrap());
    if let Some(key) = &pop.key {
        cmd.env("OPALINE_API_KEY", key);
    }
    let output = cmd.output().expect("the CLI binary must spawn");
    let wall_secs = started.elapsed().as_secs_f64();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let run_ok = output.status.success();
    if !run_ok {
        eprintln!(
            "[fanout-measure/{}/{}] run failed\nstdout tail:\n{}\nstderr tail:\n{}",
            pop.label,
            arm,
            &stdout[stdout.len().saturating_sub(800)..],
            &stderr[stderr.len().saturating_sub(800)..]
        );
    }

    // Machine-parsed measurements from the real store — nothing eyeballed.
    let store = opaline_storage::Store::open(dir.path()).expect("store opens");
    let sessions_store = opaline_core::SessionStore::new(store.clone());
    let parent_messages = sessions_store.load_messages("parent").unwrap_or_default();

    let mut total_task_calls = 0usize;
    let mut max_task_in_one_message = 0usize;
    let mut final_text = String::new();
    for m in &parent_messages {
        if !matches!(m.role, opaline_providers::Role::Assistant) {
            continue;
        }
        let task_in_msg = m
            .parts
            .iter()
            .filter(|p| matches!(p, opaline_providers::Part::ToolCall { name, .. } if name == "task"))
            .count();
        total_task_calls += task_in_msg;
        max_task_in_one_message = max_task_in_one_message.max(task_in_msg);
        let texts: Vec<String> = m
            .parts
            .iter()
            .filter_map(|p| match p {
                opaline_providers::Part::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        if !texts.is_empty() {
            final_text = texts.join("\n");
        }
    }

    let child_sessions: Vec<String> = {
        let conn = store.lock();
        let mut stmt = conn.prepare("SELECT id FROM sessions WHERE id LIKE 'parent-sub-%'").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect()
    };

    // Child-turn overlap from the turns table: sweep-line over
    // [started_at, finished_at] intervals — real concurrency evidence on
    // the real backend, not a harness artifact.
    let mut intervals: Vec<(i64, i64)> = {
        let conn = store.lock();
        let mut stmt = conn
            .prepare("SELECT started_at, COALESCE(finished_at, started_at) FROM turns WHERE session_id LIKE 'parent-sub-%'")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .flatten()
            .collect()
    };
    intervals.sort_unstable();
    let mut max_overlap = 0usize;
    for (s, e) in &intervals {
        let concurrent = intervals.iter().filter(|(s2, e2)| s2 <= e && e2 >= s).count();
        max_overlap = max_overlap.max(concurrent);
    }

    let parent_tokens: i64 = {
        let conn = store.lock();
        conn.query_row(
            "SELECT COALESCE(SUM(input_tokens + output_tokens), 0) FROM turns WHERE session_id = 'parent'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    };

    let needles_found = NEEDLES.iter().filter(|n| final_text.contains(**n)).count();
    let final_answer_excerpt = final_text.chars().take(400).collect();

    ArmMeasurement {
        arm,
        wall_secs,
        run_ok,
        total_task_calls,
        max_task_in_one_message,
        child_sessions: child_sessions.len(),
        max_child_overlap: max_overlap,
        needles_found,
        parent_tokens,
        final_answer_excerpt,
    }
}

fn report_pair(pop: &str, on: &ArmMeasurement, off: &ArmMeasurement) {
    println!("--- population: {pop} ---");
    for m in [on, off] {
        println!(
            "[{pop}/{arm}] wall={wall:.1}s ok={ok} task_calls={calls} max_in_one_turn={fan} children={kids} child_overlap={ovl} needles={ndl}/4 tokens={tok}",
            arm = m.arm,
            wall = m.wall_secs,
            ok = m.run_ok,
            calls = m.total_task_calls,
            fan = m.max_task_in_one_message,
            kids = m.child_sessions,
            ovl = m.max_child_overlap,
            ndl = m.needles_found,
            tok = m.parent_tokens,
        );
        println!("[{pop}/{}] final answer excerpt: {}", m.arm, m.final_answer_excerpt);
    }
    println!("H1 ({pop} ON max_in_one_turn>=3): {}", on.max_task_in_one_message >= 3);
    println!("H2 ({pop} ON child_overlap>=2): {}", on.max_child_overlap >= 2);
    println!("H3 ({pop} ON wall < OFF wall): {}", on.wall_secs < off.wall_secs);
    println!("H4 ({pop} ON needles >= OFF needles): {}", on.needles_found >= off.needles_found);
}

#[test]
fn preregistered_fanout_measurement() {
    let bin = env!("CARGO_BIN_EXE_opaline");

    // Cheap diagnostic mode: probe the windsurf catalog and key resolution
    // without burning full measurement arms.
    if std::env::var("OPALINE_PROBE_CATALOG").ok().as_deref() == Some("1") {
        match windsurf_key() {
            Some(key) => {
                eprintln!("[probe] windsurf key resolved (len {})", key.len());
                match pick_windsurf_model(&key) {
                    Some(m) => eprintln!("[probe] picked model: {m}"),
                    None => eprintln!("[probe] no swe model picked"),
                }
            }
            None => eprintln!("[probe] no windsurf key resolvable"),
        }
        return;
    }

    let mut populations: Vec<Population> = Vec::new();

    if let Some(base_url) = dmr_url() {
        populations.push(Population {
            label: "gemma4-dmr",
            kind: "openai-compatible",
            base_url,
            model: "docker.io/ai/gemma4:latest".into(),
            key: None,
        });
    }
    if let Some(key) = windsurf_key() {
        match pick_windsurf_model(&key) {
            Some(model) => {
                eprintln!("[fanout-measure] windsurf measurement model: {model}");
                populations.push(Population {
                    label: "windsurf-swe",
                    kind: "windsurf",
                    base_url: "https://server.codeium.com".into(),
                    model,
                    key: Some(key),
                });
            }
            None => eprintln!("OPALINE-SKIP: windsurf key resolved but no swe model in catalog"),
        }
    } else {
        eprintln!("OPALINE-SKIP: no windsurf key (WINDSURF_KEY or user-config keychain)");
    }

    if populations.is_empty() {
        eprintln!("OPALINE-SKIP: no live population available — measurement unverified");
        return;
    }

    println!("\n===== O5-12 preregistered fan-out measurement =====");
    let mut any_output = false;
    for pop in &populations {
        let on = measure_arm(bin, pop, "doctrine-ON", true);
        let off = measure_arm(bin, pop, "doctrine-OFF", false);
        report_pair(pop.label, &on, &off);
        // The mechanical pass bar — harness integrity, nothing behavioral.
        assert!(on.run_ok, "{}/doctrine-ON run must complete for the measurement to mean anything", pop.label);
        assert!(off.run_ok, "{}/doctrine-OFF run must complete for the baseline to mean anything", pop.label);
        any_output |= on.total_task_calls + off.total_task_calls > 0 || on.needles_found + off.needles_found > 0;
    }
    println!("===== end measurement =====\n");

    assert!(
        any_output,
        "no arm in any population produced delegation or answers — the harness itself is broken"
    );
}
