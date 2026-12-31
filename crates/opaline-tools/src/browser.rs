//! Browser tools: the agent reads and verifies the web through Obscura —
//! a headless browser engine written in Rust, driven as an external binary
//! with the same discipline as git/gh: no linked browser engine in our
//! process, no version entanglement, and a missing binary is a clean
//! error with install instructions, never a broken build.
//!
//! The M12 verification shape is what these tools exist for: the agent
//! checks the web UI of a workspace's dev server in a real browser —
//! extraction as markdown for reading, PNG screenshots into the evidence
//! index for seeing, --eval for the interaction slice a one-shot CLI can
//! honestly do. Deep session automation (click sequences across pages)
//! belongs to the CDP serve mode and is deliberately not here yet.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput, SEARCH_CAP};
use opaline_providers::ToolSpec;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

fn ok(text: String) -> ToolOutput {
    ToolOutput { content: text, evidence: None, is_error: false , images: Vec::new() }
}

/// Binary resolution order: explicit env, PATH, the managed install dir.
/// The managed dir is where `opaline browser install` (and eventually the
/// installer) puts it — resolution never hardcodes a dev-machine path,
/// because the binary the USER has is the binary that matters.
pub fn resolve_browser() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OPALINE_BROWSER") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    for name in ["obscura.exe", "obscura"] {
        if let Ok(paths) = std::env::var("PATH") {
            for dir in paths.split(if cfg!(windows) { ';' } else { ':' }) {
                let candidate = PathBuf::from(dir).join(name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let managed = PathBuf::from(appdata).join("opaline").join("bin").join("obscura.exe");
            if managed.exists() {
                return Some(managed);
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            for managed in [
                PathBuf::from(&home).join(".local/share/opaline/bin/obscura"),
                PathBuf::from(&home).join(".opaline/bin/obscura"),
            ] {
                if managed.exists() {
                    return Some(managed);
                }
            }
        }
    }
    None
}

const MISSING_BROWSER_MSG: &str = "obscura binary not found — the browser tools drive it as an external \
     binary (OPALINE_BROWSER env, PATH, or the managed %APPDATA%/opaline/bin install). \
     Download: https://github.com/h4ckf0r0day/obscura/releases";

/// Generous capture ceiling for one browser invocation. The tool layer
/// caps what reaches the CONTEXT (evidence spillover carries the rest);
/// this cap is memory protection against a hostile or broken page that
/// writes forever — past it the drain discards, because a full pipe is
/// the deadlock this module exists to prevent.
const BROWSER_CAPTURE_CAP: usize = 4 * 1024 * 1024;

/// Drain one pipe to EOF on its own thread, capturing up to `cap` bytes
/// and DISCARDING past it. The discard is the point: a pipe whose reader
/// stops reading fills its kernel buffer (~64K) and the writer blocks —
/// which is exactly the deadlock the pre-drain implementation hit on any
/// page larger than the buffer, dying by timeout on healthy fetches.
fn drain_pipe(mut pipe: impl std::io::Read + Send + 'static, cap: usize) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::with_capacity(cap.min(8192));
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let room = cap.saturating_sub(buf.len());
                    if room > 0 {
                        buf.extend_from_slice(&chunk[..n.min(room)]);
                    }
                    // else: drained and discarded — backpressure is the enemy.
                }
                Err(_) => break,
            }
        }
        buf
    })
}

/// One browser subprocess with a hard deadline. The browser is a network
/// client against arbitrary pages — a page that never settles must cost
/// the timeout, never the session. Output capture is manual AND drained
/// concurrently because the deadline is meaningless twice over if
/// grandchildren can hold the pipes open or the child blocks writing into
/// a full one. On unix the child leads its own process group, so the
/// timeout path kills the tree — an orphaned renderer grandchild is not
/// a casualty the deadline accepts.
fn run_browser(args: &[&str], timeout: Duration) -> anyhow::Result<std::process::Output> {
    let Some(bin) = resolve_browser() else {
        anyhow::bail!(MISSING_BROWSER_MSG);
    };
    run_browser_bin(&bin, args, timeout)
}

/// The executable half, split from resolution so tests can drive the
/// drain discipline against fixture binaries without mutating the
/// process-wide environment (a data race under parallel test runners).
fn run_browser_bin(bin: &std::path::Path, args: &[&str], timeout: Duration) -> anyhow::Result<std::process::Output> {
    let mut command = std::process::Command::new(bin);
    command
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(not(windows))]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    crate::process_tree::assign_to_kill_job(pid);
    // Drain BEFORE polling: the try_wait loop below can only ever observe
    // a running child as long as these threads keep the pipes empty.
    let stdout_pipe = child.stdout.take().expect("stdout piped");
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let stdout_drain = drain_pipe(stdout_pipe, BROWSER_CAPTURE_CAP);
    let stderr_drain = drain_pipe(stderr_pipe, BROWSER_CAPTURE_CAP);
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if start.elapsed() > timeout {
                    // Tree first, direct child second — on unix the child
                    // is the group leader, on Windows taskkill /T walks
                    // the tree; the kill() belt covers a leader that
                    // some raspbian of reality detached from its group.
                    crate::process_tree::kill_process_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_drain.join();
                    let _ = stderr_drain.join();
                    anyhow::bail!("browser timed out after {}s", timeout.as_secs());
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    };
    let stdout = stdout_drain.join().unwrap_or_default();
    let stderr = stderr_drain.join().unwrap_or_default();
    Ok(std::process::Output { status, stdout, stderr })
}

/// Blocking subprocess inside an async tool: the runtime's tool execution
/// is async, the browser binary is sync — bridge honestly onto the
/// blocking pool rather than pretending the wait is free.
async fn run_browser_async(args: Vec<String>, timeout: Duration) -> anyhow::Result<std::process::Output> {
    tokio::task::spawn_blocking(move || run_browser(&args.iter().map(String::as_str).collect::<Vec<_>>(), timeout))
        .await?
}

// ── browser_fetch ────────────────────────────────────────────────────

pub struct BrowserFetch;

#[async_trait::async_trait]
impl Tool for BrowserFetch {
    fn name(&self) -> &'static str {
        "browser_fetch"
    }

    /// Rendered pages are attacker-controlled prose by construction — the
    /// entire point of the tool is reading content written by someone
    /// else. The runtime frames the result as untrusted data (O6-07).
    fn untrusted_result_origin(&self) -> Option<&str> {
        Some("browser_fetch")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Fetch a URL in a real headless browser (JS executes, SPA hydration happens) and return \
                 the page as markdown. Use for reading web pages, checking dev-server UIs, extracting documentation. \
                 For binary resources or APIs use shell curl instead — this tool is for RENDERED pages."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "The URL to fetch"},
                    "wait": {"type": "number", "description": "Extra settle seconds for heavy SPAs (default adaptive 5s cap)"},
                    "format": {"type": "string", "description": "markdown (default) | text | html | links"}
                },
                "required": ["url"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Network egress with the URL as payload — reads the web but talks
        // to arbitrary hosts, so the permission engine sees it as a write
        // rather than a silent local read.
        RiskClass::Write
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(url) = args.get("url").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: url"));
        };
        let format = args.get("format").and_then(Value::as_str).unwrap_or("markdown");
        let mut cmd = vec!["fetch".to_string(),
            // Private-network access is allowed at the TOOL layer because
            // dev-server verification (localhost:N) is the primary use case
            // this browser exists for — and the permission engine, not the
            // network perimeter, is opaline's control plane: the URL is
            // visible in every permission prompt.
            "--allow-private-network".to_string(), url.to_string(), "--dump".to_string(), format.to_string()];
        if let Some(wait) = args.get("wait").and_then(Value::as_f64) {
            cmd.push("--wait".to_string());
            cmd.push(format!("{wait}"));
        }
        match run_browser_async(cmd, Duration::from_secs(90)).await {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                // A rendered page is unbounded context — same contract as
                // grep/read: the window carries the cap, the evidence
                // index carries the whole document for evidence_fetch.
                Ok(cap_output(stdout.to_string(), SEARCH_CAP, "browser_fetch", ctx, false))
            }
            Ok(out) => Ok(error_output(format!(
                "browser fetch failed: {}",
                String::from_utf8_lossy(&out.stderr).chars().take(600).collect::<String>()
            ))),
            Err(e) => Ok(error_output(format!("{e:#}"))),
        }
    }
}

// ── browser_screenshot ───────────────────────────────────────────────

pub struct BrowserScreenshot;

#[async_trait::async_trait]
impl Tool for BrowserScreenshot {
    fn name(&self) -> &'static str {
        "browser_screenshot"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Capture a PNG screenshot of a URL rendered in the real browser — the way to SEE a \
                 dev-server UI rather than guess it. The image lands in the evidence index; the returned reference \
                 is what you cite. Use after starting a dev server to verify the UI actually renders."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "The URL to capture"},
                    "wait": {"type": "number", "description": "Extra settle seconds before capture"},
                    "return_image": {"type": "boolean", "description": "Attach the capture as an image you can SEE (default false — images are expensive context; opt in when you need to verify layout, color, or rendering rather than just the DOM). Requires a vision-capable model to be useful."}
                },
                "required": ["url"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        RiskClass::Write
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(url) = args.get("url").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: url"));
        };
        // The capture lands in the workspace's own .opaline/shots — the
        // evidence index is text-only, and a PNG is exactly what it cannot
        // hold. The path IS the reference: the agent cites it, the user
        // opens it, and when vision tooling lands the bytes are already
        // where vision would look.
        let shots = ctx.cwd.join(".opaline").join("shots");
        let _ = std::fs::create_dir_all(&shots);
        let shot = shots.join(format!("shot-{}.png", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)));
        let mut cmd = vec![
            "fetch".to_string(),
            // Private-network access is allowed at the TOOL layer because
            // dev-server verification (localhost:N) is the primary use case
            // this browser exists for — and the permission engine, not the
            // network perimeter, is opaline's control plane: the URL is
            // visible in every permission prompt.
            "--allow-private-network".to_string(),
            url.to_string(),
            "--screenshot".to_string(),
            shot.display().to_string(),
            "--dump".to_string(),
            "text".to_string(),
        ];
        if let Some(wait) = args.get("wait").and_then(Value::as_f64) {
            cmd.push("--wait".to_string());
            // obscura's --wait parses as an integer — a float like 1.5 is
            // a hard CLI error, so the tool rounds up: asking for part of
            // a second means you wanted at least that much settling.
            cmd.push(format!("{}", wait.ceil() as u64));
        }
        match run_browser_async(cmd, Duration::from_secs(90)).await {
            Ok(out) if out.status.success() && shot.exists() => {
                let bytes_len = std::fs::metadata(&shot).map(|m| m.len()).unwrap_or(0);
                if bytes_len == 0 {
                    let _ = std::fs::remove_file(&shot);
                    return Ok(error_output("screenshot capture produced an empty file"));
                }
                let mut out = ok(format!(
                    "screenshot captured: {} ({} bytes PNG)\nThis file path is the reference — cite it when reporting what the UI looks like.",
                    shot.display(),
                    bytes_len
                ));
                // The vision channel: opt-in because images are expensive
                // context. The bytes are already on disk — attaching them
                // is a read + base64, no second capture.
                if args.get("return_image").and_then(Value::as_bool).unwrap_or(false) {
                    match std::fs::read(&shot) {
                        Ok(bytes) => {
                            use base64::Engine;
                            out.images.push(("image/png".into(), base64::engine::general_purpose::STANDARD.encode(&bytes)));
                            out.content.push_str("\nThe capture is attached as an image — describe what you actually see in it.");
                        }
                        Err(e) => out.content.push_str(&format!("\n[image attach failed: {e}]")),
                    }
                }
                Ok(out)
            }
            Ok(out) => Ok(error_output(format!(
                "screenshot failed: {}",
                String::from_utf8_lossy(&out.stderr).chars().take(600).collect::<String>()
            ))),
            Err(e) => Ok(error_output(format!("{e:#}"))),
        }
    }
}

// ── browser_eval ─────────────────────────────────────────────────────

pub struct BrowserEval;

#[async_trait::async_trait]
impl Tool for BrowserEval {
    fn name(&self) -> &'static str {
        "browser_eval"
    }

    /// Script results are shaped by the page's own JavaScript context —
    /// attacker-controllable output, framed untrusted like fetch (O6-07).
    fn untrusted_result_origin(&self) -> Option<&str> {
        Some("browser_eval")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Fetch a URL in the real browser and evaluate JavaScript in the settled page — \
                 document.title, DOM queries, form reads, localStorage inspection. Returns the JSON-serialized \
                 result. For multi-step interaction sequences say so in your answer: deep automation is not \
                 this tool's slice yet."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string"},
                    "script": {"type": "string", "description": "JavaScript evaluated in the page; the completion value is returned"}
                },
                "required": ["url", "script"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Arbitrary JS in arbitrary pages is the strongest capability of
        // the three — same egress class, honestly labeled.
        RiskClass::Write
    }

    async fn execute(&self, args: Value, _ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(url) = args.get("url").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: url"));
        };
        let Some(script) = args.get("script").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: script"));
        };
        let cmd = vec![
            "fetch".to_string(),
            // Private-network access is allowed at the TOOL layer because
            // dev-server verification (localhost:N) is the primary use case
            // this browser exists for — and the permission engine, not the
            // network perimeter, is opaline's control plane: the URL is
            // visible in every permission prompt.
            "--allow-private-network".to_string(),
            url.to_string(),
            "--eval".to_string(),
            script.to_string(),
        ];
        match run_browser_async(cmd, Duration::from_secs(90)).await {
            Ok(out) if out.status.success() => Ok(ok(String::from_utf8_lossy(&out.stdout).to_string())),
            Ok(out) => Ok(error_output(format!(
                "browser eval failed: {}",
                String::from_utf8_lossy(&out.stderr).chars().take(600).collect::<String>()
            ))),
            Err(e) => Ok(error_output(format!("{e:#}"))),
        }
    }
}
// ── O4-20 regression locks ───────────────────────────────────────────

#[cfg(test)]
mod drain_tests {
    /// The pre-drain implementation deadlocked deterministically: a child
    /// writing more than the kernel pipe buffer (~64K) blocked on write,
    /// try_wait never observed an exit, and the healthy fetch died at the
    /// timeout. This fixture floods 200K — three buffers deep — and the
    /// drain discipline must return it in a fraction of the timeout.

    fn flood_invocation() -> Option<(std::path::PathBuf, Vec<String>)> {
        #[cfg(windows)]
        {
            let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into());
            let bin = std::path::PathBuf::from(comspec);
            if !bin.exists() {
                return None;
            }
            Some((
                bin,
                vec![
                    "/c".into(),
                    "powershell".into(),
                    "-NoProfile".into(),
                    "-Command".into(),
                    "[Console]::Out.Write(('x' * 200000))".into(),
                ],
            ))
        }
        #[cfg(not(windows))]
        {
            let bin = std::path::PathBuf::from("/bin/sh");
            if !bin.exists() {
                return None;
            }
            Some((
                bin,
                vec![
                    "-c".into(),
                    "head -c 200000 /dev/zero | tr '\\0' 'x'".into(),
                ],
            ))
        }
    }

    #[test]
    fn a_flooding_child_neither_deadlocks_nor_times_out() {
        let Some((bin, args)) = flood_invocation() else {
            eprintln!("OPALINE-SKIP: no shell fixture for the flood test");
            return;
        };
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let start = std::time::Instant::now();
        let out = super::run_browser_bin(&bin, &arg_refs, std::time::Duration::from_secs(15))
            .expect("a healthy flood completes — the pre-drain code deadlocked into the timeout");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "drained flood is fast, not timeout-shaped: {:?}",
            start.elapsed()
        );
        assert!(
            out.stdout.len() >= 200_000,
            "the whole flood is captured: {} bytes",
            out.stdout.len()
        );
    }

    #[test]
    fn an_over_cap_flood_is_truncated_but_still_drained() {
        let Some((bin, mut args)) = flood_invocation() else {
            eprintln!("OPALINE-SKIP: no shell fixture");
            return;
        };
        // Bigger than the capture cap: the drain must not choke, must not
        // block the writer, and memory stays bounded by the cap.
        #[cfg(not(windows))]
        {
            args[1] = "head -c 6000000 /dev/zero | tr '\\0' 'y'".into();
        }
        #[cfg(windows)]
        {
            args[4] = "[Console]::Out.Write(('y' * 6000000))".into();
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = super::run_browser_bin(&bin, &arg_refs, std::time::Duration::from_secs(20))
            .expect("an over-cap flood still completes");
        assert_eq!(
            out.stdout.len(),
            super::BROWSER_CAPTURE_CAP,
            "capture is exactly capped, the rest drained-and-discarded"
        );
    }
}
