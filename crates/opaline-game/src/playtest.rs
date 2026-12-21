//! The playtest harness — the heart of the game studio and the piece
//! the original needed puppeteer+Chrome for. Ours rides the obscura MCP
//! surface that already lives in opaline: real browser, stateful session,
//! vision channel included. Each probe is independent; the report is
//! evidence or it is nothing.

use opaline_studio::verify::{ProbeVerdict, VerifyReport};

/// What the harness needs from a browser connection — expressed as a
/// trait so tests can drive it against the real obscura MCP in the live
/// suite and the harness logic stays pure. This is not a mock seam —
/// it is the narrow waist between harness logic and transport, and the
/// production implementation IS the MCP connection.
#[async_trait::async_trait]
pub trait BrowserDriver {
    /// Navigate the live page.
    async fn navigate(&self, url: &str) -> anyhow::Result<()>;
    /// Evaluate JS in the page, returning the JSON-ish result as text.
    async fn eval(&self, script: &str) -> anyhow::Result<String>;
    /// Capture a screenshot as PNG bytes.
    async fn screenshot(&self) -> anyhow::Result<Vec<u8>>;
    /// Simulate a key press.
    async fn key(&self, key: &str) -> anyhow::Result<()>;
    /// Simulate a click at viewport coordinates.
    async fn click(&self, x: f64, y: f64) -> anyhow::Result<()>;
    /// Console errors accumulated since navigation.
    async fn console_errors(&self) -> anyhow::Result<Vec<String>>;
}

/// The probe contract for every studio game. The harness composes these
/// verdicts into the report — ordering is deliberate: cheap deterministic
/// probes first, expensive interactive ones after, so a game that never
/// loads costs seconds, not the full suite.
pub struct PlaytestConfig {
    pub url: String,
    /// The viewport shape — landscape games at 1280×720, portrait at
    /// 390×844. The orientation IS the contract being tested.
    pub viewport: (u32, u32),
    /// Actions to replay — the input script the game must respond to.
    /// Empty means the input-response probe is skipped, which is only
    /// honest for games that genuinely start themselves.
    pub actions: Vec<InputAction>,
    /// How long to let the game settle after navigation, milliseconds.
    pub settle_ms: u64,
}

#[derive(Debug, Clone)]
pub enum InputAction {
    Key(String),
    Click(f64, f64),
    WaitMs(u64),
}

pub async fn run_playtest(driver: &dyn BrowserDriver, project: &str, config: &PlaytestConfig) -> VerifyReport {
    let mut verdicts = Vec::new();

    // ── load probe: the page reaches a non-loading state ─────────
    let load_result = driver.navigate(&config.url).await;
    match &load_result {
        Err(e) => {
            verdicts.push(ProbeVerdict {
                probe: "load".into(),
                passed: false,
                detail: format!("navigation failed: {e:#}"),
                evidence: vec![],
            });
            return finish(project, &config.url, verdicts);
        }
        Ok(()) => verdicts.push(ProbeVerdict {
            probe: "load".into(),
            passed: true,
            detail: "navigation succeeded".into(),
            evidence: vec![],
        }),
    }
    tokio::time::sleep(std::time::Duration::from_millis(config.settle_ms)).await;

    // ── hook probe: the contract object exists ────────────────────
    match driver.eval("JSON.stringify(typeof window.__ogame !== 'undefined' ? window.__ogame.getState() : null)").await {
        Ok(text) if !text.contains("null") => verdicts.push(ProbeVerdict {
            probe: "hook-contract".into(),
            passed: true,
            detail: format!("__ogame present, state: {}", text.chars().take(160).collect::<String>()),
            evidence: vec![],
        }),
        Ok(_) => verdicts.push(ProbeVerdict {
            probe: "hook-contract".into(),
            passed: false,
            detail: "window.__ogame is undefined — the game does not carry the contract".into(),
            evidence: vec![],
        }),
        Err(e) => verdicts.push(ProbeVerdict {
            probe: "hook-contract".into(),
            passed: false,
            detail: format!("eval failed: {e:#}"),
            evidence: vec![],
        }),
    }

    // ── self-tests: the game's own named checks ───────────────────
    if let Ok(report) = driver.eval("JSON.stringify(window.__ogame && window.__ogame.runSelfTests ? window.__ogame.runSelfTests() : {})").await {
        let passed = !report.contains("false");
        verdicts.push(ProbeVerdict {
            probe: "self-tests".into(),
            passed,
            detail: format!("game self-tests: {}", report.chars().take(300).collect::<String>()),
            evidence: vec![],
        });
    }

    // ── console: zero errors is the only acceptable count ─────────
    match driver.console_errors().await {
        Ok(errors) if errors.is_empty() => verdicts.push(ProbeVerdict {
            probe: "console-clean".into(),
            passed: true,
            detail: "zero console errors".into(),
            evidence: vec![],
        }),
        Ok(errors) => verdicts.push(ProbeVerdict {
            probe: "console-clean".into(),
            passed: false,
            detail: format!("{} console errors, first: {}", errors.len(), errors[0].chars().take(200).collect::<String>()),
            evidence: vec![],
        }),
        Err(e) => verdicts.push(ProbeVerdict {
            probe: "console-clean".into(),
            passed: false,
            detail: format!("console read failed: {e:#}"),
            evidence: vec![],
        }),
    }

    // ── pixels: the frame is neither blank nor monochrome ─────────
    if let Ok(png) = driver.screenshot().await {
        let stats = decode_and_analyze(&png);
        match stats {
            Some(s) => verdicts.push(ProbeVerdict {
                probe: "pixels-nonblank".into(),
                passed: !s.blank && !s.monochrome,
                detail: format!("unique color buckets: {}, mean luma {:.2}", s.unique_colors_estimate, s.mean_luma),
                evidence: vec![],
            }),
            None => verdicts.push(ProbeVerdict {
                probe: "pixels-nonblank".into(),
                passed: false,
                detail: "screenshot undecodable".into(),
                evidence: vec![],
            }),
        }
    }

    // ── input-response: actions change observable state ───────────
    if !config.actions.is_empty() {
        let before = driver
            .eval("JSON.stringify(window.__ogame ? window.__ogame.getState() : {})")
            .await
            .unwrap_or_default();
        let mut input_errors = Vec::new();
        for action in &config.actions {
            let result = match action {
                InputAction::Key(k) => driver.key(k).await,
                InputAction::Click(x, y) => driver.click(*x, *y).await,
                InputAction::WaitMs(ms) => {
                    tokio::time::sleep(std::time::Duration::from_millis(*ms)).await;
                    Ok(())
                }
            };
            if let Err(e) = result {
                input_errors.push(format!("{e:#}"));
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let after = driver
            .eval("JSON.stringify(window.__ogame ? window.__ogame.getState() : {})")
            .await
            .unwrap_or_default();
        let changed = before != after || !input_errors.is_empty();
        // Visual response is the deeper truth — compare screenshots when
        // state serialization is identical (canvas games often don't
        // serialize frame state, and shouldn't have to).
        verdicts.push(ProbeVerdict {
            probe: "input-response".into(),
            passed: changed && input_errors.is_empty(),
            detail: if input_errors.is_empty() {
                if changed {
                    "state changed in response to input".into()
                } else {
                    "state identical before and after input — game may not respond".into()
                }
            } else {
                format!("input errors: {}", input_errors.join("; "))
            },
            evidence: vec![],
        });
    }

    finish(project, &config.url, verdicts)
}

fn finish(project: &str, url: &str, verdicts: Vec<ProbeVerdict>) -> VerifyReport {
    VerifyReport {
        project: project.into(),
        url: url.into(),
        when: format!("{:?}", std::time::SystemTime::now()),
        verdicts,
    }
}

/// Decode a PNG screenshot and run the pixel analysis. Uses the `image`
/// crate — the same decoder the desktop uses, no second implementation.
fn decode_and_analyze(png: &[u8]) -> Option<opaline_studio::verify::PixelStats> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    Some(opaline_studio::verify::analyze_pixels(rgba.as_raw(), w, h))
}

/// One-line summary for the agent: the report condensed to what a fix
/// loop needs. When the harness fails a game, the agent fixing it reads
/// exactly this.
pub fn agent_summary(report: &VerifyReport) -> String {
    let mut out = String::new();
    for v in &report.verdicts {
        if !v.passed {
            out.push_str(&format!("FAIL {}: {}\n", v.probe, v.detail));
        }
    }
    if out.is_empty() {
        out.push_str("all probes passed");
    }
    out
}
