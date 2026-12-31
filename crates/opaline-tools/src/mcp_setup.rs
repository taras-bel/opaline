//! First-run machine detection and the curated MCP server catalog — the
//! onboarding half of the MCP surface. Three honest positions shape this
//! module, and they are documented here because the catalog's smallness
//! is ecosystem truth, not unfinished work:
//!
//! 1. **MCP servers exist for almost no desktop applications.** A server
//!    is a separately-written adapter, not a property of an installed
//!    app. Scanning the machine answers "which RUNTIMES and known
//!    integratable tools are present" — node, uvx, chrome, docker —
//!    because that is what determines which real servers can even run.
//! 2. **Native-tool overlap is excluded deliberately.** opaline has
//!    filesystem, git, memory, and web-fetch natively; mounting MCP
//!    duplicates costs context tax on every turn of every session and
//!    the model picks the native anyway (the shadowing lesson). The
//!    catalog carries only what ADDS surface the natives lack.
//! 3. **Archived reference servers are excluded on purpose.** The
//!    modelcontextprotocol postgres/github/slack/puppeteer reference
//!    servers were archived in May 2025 with an explicit no-security-
//!    updates notice. Auto-installing unmaintained servers would
//!    contradict the trust posture the client enforces (rug-pull
//!    digests, untrusted-output framing) at exactly the layer it
//!    matters most.
//!
//! Every catalog entry pins an exact version — `@latest` never appears,
//! because a version the user consented to is a version that was
//! reviewed, while a floating tag is a consent to whatever publishes
//! next. Servers remain `trusted: false` after installation: mounting
//! is the user's decision, annotation trust stays earned.

use std::collections::HashMap;

/// What the machine probes found. `None`/false means absent OR
/// unprobeable — the distinction rarely matters for the offer logic,
/// and pretending certainty here would be its own lie.
#[derive(Debug, Clone, Default)]
pub struct RuntimeProbes {
    pub node_version: Option<String>,
    pub uvx_version: Option<String>,
    pub docker_version: Option<String>,
    pub git_version: Option<String>,
    pub chrome_present: bool,
}

/// Run `<bin> --version` and return the first line, trimmed. Absent
/// binaries answer None through the spawn error — no `which` helper
/// needed, the spawn failure IS the detection. Version probes hanging
/// is accepted v1 risk: these are binaries the user chose to install,
/// and `--version` on a wedged binary is a broken machine, not a
/// normal case to engineer around.
fn probe_version(bin: &str) -> Option<String> {
    let out = std::process::Command::new(bin)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

fn chrome_detected() -> bool {
    // PATH first — covers linux and power-user installs everywhere.
    for bin in ["google-chrome", "google-chrome-stable", "chrome", "chromium"] {
        if probe_version(bin).is_some() {
            return true;
        }
    }
    // Platform install locations: chrome does not put itself on PATH
    // on Windows or macOS, so presence of the binary is the probe.
    #[cfg(windows)]
    {
        for suffix in [
            r"Google\Chrome\Application\chrome.exe",
            r"Chromium\Application\chrome.exe",
        ] {
            for root in [std::env::var("ProgramFiles"), std::env::var("ProgramFiles(x86)"), std::env::var("LOCALAPPDATA")] {
                if let Ok(r) = root {
                    if std::path::Path::new(&r).join(suffix).exists() {
                        return true;
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if std::path::Path::new("/Applications/Google Chrome.app").exists() {
            return true;
        }
    }
    false
}

/// Probe the machine. Cheap and synchronous — a handful of `--version`
/// spawns, milliseconds each, run once per setup invocation.
pub fn probe_runtimes() -> RuntimeProbes {
    RuntimeProbes {
        node_version: probe_version("node"),
        uvx_version: probe_version("uvx"),
        docker_version: probe_version("docker"),
        git_version: probe_version("git"),
        chrome_present: chrome_detected(),
    }
}

/// What an entry needs beyond consent. `EnvVar` reads the process
/// environment at evaluation time — the `${VAR}` interpolation already
/// supported by the client spec means the secret never enters the json
/// file itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requirement {
    Node,
    Uvx,
    Chrome,
    EnvVar(&'static str),
}

/// How the server mounts. Stdio servers are spawned per session;
/// remote servers are endpoints opaline connects to.
#[derive(Debug, Clone)]
pub enum OfferSpec {
    Stdio { command: &'static str, args: &'static [&'static str] },
    Remote { url: &'static str, bearer_env: &'static str },
}

/// One curated offer. `capabilities` says what the agent GAINS, with
/// overlap called out honestly — a user who knows obscura exists can
/// make an informed choice. `consent_note` is the risk text: what the
/// server can do once mounted, in plain terms. Both are user-facing.
pub struct CatalogEntry {
    pub id: &'static str,
    pub server_name: &'static str,
    pub title: &'static str,
    pub capabilities: &'static str,
    pub consent_note: &'static str,
    pub requires: &'static [Requirement],
    pub spec: OfferSpec,
}

/// The curated catalog. Every entry was verified against its upstream
/// package registry at authoring time (2026-12-31): existence, license,
/// publisher, maintenance status. Versions pinned exactly.
pub fn catalog() -> &'static [CatalogEntry] {
    use Requirement as R;
    const ENTRIES: &[CatalogEntry] = &[
        CatalogEntry {
            id: "chrome-devtools",
            server_name: "chrome-devtools",
            title: "Chrome DevTools (Google)",
            capabilities: "Performance traces, network inspection, source-mapped console logs, live Chrome control. \
                Overlaps the native obscura browser on basic navigation/screenshot — the unique value is DevTools-depth \
                debugging: performance analysis, coverage, network waterfall inspection.",
            consent_note: "Exposes full browser content to the agent — pages, cookies, anything the browser session holds. \
                Chrome's own warning: do not attach it to a browser with authenticated sessions you would not hand to the agent.",
            requires: &[R::Node, R::Chrome],
            spec: OfferSpec::Stdio {
                command: "npx",
                args: &["-y", "chrome-devtools-mcp@1.17.0"],
            },
        },
        CatalogEntry {
            id: "playwright",
            server_name: "playwright",
            title: "Playwright browser automation (Microsoft)",
            capabilities: "Accessibility-tree browser automation — deterministic element refs, form filling, persistent sessions \
                across calls. Overlaps obscura on navigation/screenshot; the unique value is stateful multi-step automation \
                with a persistent profile and cross-browser coverage.",
            consent_note: "Controls a real browser with a persistent profile — logins and cookies survive across sessions by design. \
                Anything the agent does in that profile is done as you.",
            requires: &[R::Node],
            spec: OfferSpec::Stdio {
                command: "npx",
                args: &["-y", "@playwright/mcp@0.0.88"],
            },
        },
        CatalogEntry {
            id: "sequential-thinking",
            server_name: "sequential-thinking",
            title: "Sequential thinking scaffold (reference)",
            capabilities: "A structured reflective-thinking tool — the model externalizes multi-step reasoning chains with revision. \
                Honest caveat: value is debated on frontier models that reason natively; zero system access makes it the cheapest \
                experiment in the catalog.",
            consent_note: "No filesystem, network, or process access — it is a reasoning notepad, the lowest-risk entry in the catalog.",
            requires: &[R::Node],
            spec: OfferSpec::Stdio {
                command: "npx",
                args: &["-y", "@modelcontextprotocol/server-sequential-thinking@2.2.2"],
            },
        },
        CatalogEntry {
            id: "github",
            server_name: "github",
            title: "GitHub (official remote server)",
            capabilities: "Issues, PRs, code search, Actions, reviews — GitHub's own hosted MCP server. Mounted in the READ-ONLY \
                toolset: the agent can read everything the token can, mutate nothing. Write access means editing the URL \
                deliberately, which is how it should be.",
            consent_note: "Remote server operated by GitHub — your token's read access to every repo it can see, exercised by the agent. \
                Requires GITHUB_TOKEN in the environment; the token never enters the config file (interpolation at spawn).",
            requires: &[R::EnvVar("GITHUB_TOKEN")],
            spec: OfferSpec::Remote {
                url: "https://api.githubcopilot.com/mcp/readonly",
                bearer_env: "GITHUB_TOKEN",
            },
        },
    ];
    ENTRIES
}

/// Where one offer stands for this machine right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfferState {
    /// Every requirement satisfied — consent is the only missing piece.
    Ready,
    /// Something is missing; the string says exactly what, user-actionably.
    Blocked(String),
    /// Already present in the user's mcp.json — re-offering is noise.
    AlreadyConfigured,
}

/// Evaluate one requirement against the probes. Pure besides the
/// documented env-var read.
fn requirement_met(req: &Requirement, probes: &RuntimeProbes) -> Result<(), String> {
    match req {
        Requirement::Node => probes
            .node_version
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| "node.js not found — install node LTS from nodejs.org (npx ships with it)".to_string()),
        Requirement::Uvx => probes
            .uvx_version
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| "uvx not found — install uv (astral.sh) for python-based servers".to_string()),
        Requirement::Chrome => {
            if probes.chrome_present {
                Ok(())
            } else {
                Err("chrome not detected — chrome-devtools-mcp officially supports google chrome only".to_string())
            }
        }
        Requirement::EnvVar(name) => {
            if std::env::var(name).ok().filter(|v| !v.is_empty()).is_some() {
                Ok(())
            } else {
                Err(format!("{name} not set in the environment — the server cannot authenticate without it"))
            }
        }
    }
}

/// Evaluate the whole catalog against the machine. `configured` is the
/// set of server names already in the user's mcp.json — those entries
/// report AlreadyConfigured regardless of requirement state, because
/// nagging about what is already mounted is how onboarding screens
/// train users to ignore them.
pub fn evaluate_offers(probes: &RuntimeProbes, configured: &std::collections::HashSet<String>) -> Vec<(&'static CatalogEntry, OfferState)> {
    catalog()
        .iter()
        .map(|entry| {
            if configured.contains(entry.server_name) {
                return (entry, OfferState::AlreadyConfigured);
            }
            for req in entry.requires {
                if let Err(reason) = requirement_met(req, probes) {
                    return (entry, OfferState::Blocked(reason));
                }
            }
            (entry, OfferState::Ready)
        })
        .collect()
}

/// Materialize the catalog entry into a client spec. `trusted` is false
/// deliberately and unconditionally here: mounting is consent to RUN the
/// server, not to believe its self-reported annotations — those are the
/// two separate decisions the trust model keeps apart.
pub fn spec_for(entry: &CatalogEntry) -> crate::mcp_client::McpServerSpec {
    let mut spec = crate::mcp_client::McpServerSpec::default();
    match &entry.spec {
        OfferSpec::Stdio { command, args } => {
            spec.command = (*command).to_string();
            spec.args = args.iter().map(|a| (*a).to_string()).collect();
        }
        OfferSpec::Remote { url, bearer_env } => {
            spec.url = Some((*url).to_string());
            let mut headers = HashMap::new();
            // `${VAR}` interpolates at spawn time inside the client —
            // the secret lives in the user's environment, never in the
            // shareable json.
            headers.insert("Authorization".to_string(), format!("Bearer ${{{bearer_env}}}"));
            spec.headers = headers;
        }
    }
    spec
}

/// Currently configured server names from the user-level file, for
/// AlreadyConfigured evaluation. Missing/corrupt file answers empty —
/// setup must not fail because of a file it is about to write anyway.
pub fn configured_server_names() -> std::collections::HashSet<String> {
    let Some(path) = crate::mcp_client::user_mcp_path() else {
        return Default::default();
    };
    configured_server_names_at(&path)
}

/// The path-explicit half — tests never touch the user's real file.
pub fn configured_server_names_at(path: &std::path::Path) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return out;
    };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return out;
    };
    if let Some(inner) = value.get("mcpServers").cloned() {
        value = inner;
    }
    if let Some(obj) = value.as_object() {
        out.extend(obj.keys().cloned());
    }
    out
}

/// Apply the selected entries to the USER-level mcp.json. Probes the
/// real machine — the convenience wrapper for the CLI and the GUI.
pub fn apply_selection(entries: &[&CatalogEntry]) -> anyhow::Result<Vec<String>> {
    let Some(path) = crate::mcp_client::user_mcp_path() else {
        anyhow::bail!("no home directory for ~/.opaline/mcp.json");
    };
    let probes = probe_runtimes();
    apply_selection_at(entries, &path, &probes)
}

/// The path-and-probes-explicit half — tests never touch the user's
/// real file nor depend on what the host happens to have installed.
///
/// Backup is written BEFORE the first mutation. Entries whose
/// requirements are unmet are REFUSED with their block reason — the
/// evaluation gate in the UI is a convenience, this is the enforcement:
/// applying over a missing runtime is how the user ends up with a
/// server that errors on every session start, and a caller skipping
/// evaluation must not bypass that.
pub fn apply_selection_at(
    entries: &[&CatalogEntry],
    path: &std::path::Path,
    probes: &RuntimeProbes,
) -> anyhow::Result<Vec<String>> {
    let configured = configured_server_names_at(path);
    let evaluated = evaluate_offers(probes, &configured);
    if path.exists() {
        let backup = path.with_extension("json.mcp-setup-bak");
        let _ = std::fs::copy(&path, &backup);
    }
    let mut installed = Vec::new();
    for entry in entries {
        if let Some((_, state)) = evaluated.iter().find(|(e, _)| e.id == entry.id) {
            match state {
                OfferState::Ready => {}
                OfferState::Blocked(reason) => {
                    anyhow::bail!("{} refused: {reason}", entry.id);
                }
                OfferState::AlreadyConfigured => {
                    // Re-applying over oneself is a no-op write of the
                    // same spec — harmless, and exactly what an
                    // upgrade-the-pin flow needs. Not a refusal.
                }
            }
        }
        let spec = spec_for(entry);
        crate::mcp_client::upsert_mcp_server_at(path, entry.server_name, &spec)?;
        installed.push(entry.server_name.to_string());
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_pins_exact_versions_never_latest() {
        for entry in catalog() {
            if let OfferSpec::Stdio { args, .. } = &entry.spec {
                for arg in args.iter() {
                    assert!(
                        !arg.ends_with("@latest") && *arg != "@latest",
                        "{}: floating @latest is consent-to-whatever-publishes-next, not a reviewed version",
                        entry.id
                    );
                }
            }
        }
    }

    #[test]
    fn catalog_entries_have_honest_user_facing_text() {
        for entry in catalog() {
            assert!(!entry.capabilities.is_empty(), "{} capabilities", entry.id);
            assert!(!entry.consent_note.is_empty(), "{} consent note", entry.id);
            assert!(!entry.server_name.is_empty());
        }
    }

    #[test]
    fn apply_refuses_blocked_entries_with_the_reason() {
        // No node in these probes — every stdio entry is blocked, and
        // the write must refuse BEFORE touching the file.
        let probes = RuntimeProbes {
            node_version: None,
            uvx_version: None,
            docker_version: None,
            git_version: None,
            chrome_present: false,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let entry = &catalog()[0]; // chrome-devtools — requires node+chrome
        let err = apply_selection_at(&[entry], &path, &probes).unwrap_err();
        assert!(
            err.to_string().contains("node"),
            "refusal carries the actionable reason, got: {err}"
        );
        assert!(!path.exists(), "a refused apply writes nothing");
    }

    #[test]
    fn apply_writes_ready_entries_and_backup() {
        let probes = RuntimeProbes {
            node_version: Some("v22.1.0".into()),
            uvx_version: None,
            docker_version: None,
            git_version: None,
            chrome_present: true,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, "{}").unwrap();
        let entry = catalog().iter().find(|e| e.id == "chrome-devtools").unwrap();
        let installed = apply_selection_at(&[entry], &path, &probes).unwrap();
        assert_eq!(installed, vec!["chrome-devtools"]);
        assert!(path.with_extension("json.mcp-setup-bak").exists(), "backup precedes mutation");
        let names = configured_server_names_at(&path);
        assert!(names.contains("chrome-devtools"));
    }

    #[test]
    fn evaluation_matrix_covers_ready_blocked_configured() {
        let probes = RuntimeProbes {
            node_version: Some("v22.1.0".into()),
            uvx_version: None,
            docker_version: None,
            git_version: None,
            chrome_present: true,
        };
        let mut configured = std::collections::HashSet::new();
        configured.insert("playwright".to_string());
        let offers = evaluate_offers(&probes, &configured);
        let by_id: std::collections::HashMap<&str, &OfferState> =
            offers.iter().map(|(e, s)| (e.id, s)).collect();
        // chrome-devtools: node+chrome present → Ready
        assert_eq!(by_id["chrome-devtools"], &OfferState::Ready);
        // playwright: configured already — even though node is present
        assert_eq!(by_id["playwright"], &OfferState::AlreadyConfigured);
        // github: env var almost certainly absent in test envs — but if
        // the host happens to export it, Ready is equally correct. The
        // assertion is on the MACHINERY, not the environment: either it
        // is Ready or it is Blocked with the token named in the reason.
        match by_id["github"] {
            OfferState::Ready => {}
            OfferState::Blocked(reason) => assert!(reason.contains("GITHUB_TOKEN"), "{reason}"),
            other => panic!("github offer is never AlreadyConfigured here: {other:?}"),
        }
    }

    #[test]
    fn blocked_entries_name_the_fix() {
        let probes = RuntimeProbes::default(); // nothing present
        let offers = evaluate_offers(&probes, &Default::default());
        for (entry, state) in offers {
            match entry.id {
                "chrome-devtools" | "playwright" | "sequential-thinking" => {
                    // node missing is the first requirement for all three
                    match state {
                        OfferState::Blocked(reason) => assert!(reason.contains("node"), "{}: {reason}", entry.id),
                        other => panic!("{} should be blocked without node: {other:?}", entry.id),
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn materialized_specs_never_carry_secrets_and_never_trust() {
        for entry in catalog() {
            let spec = spec_for(entry);
            assert!(!spec.trusted, "{}: annotation trust is earned, not bundled", entry.id);
            for (k, v) in &spec.headers {
                assert!(
                    !v.is_empty() && v.contains("${"),
                    "{k} in {} must interpolate at spawn, never embed a value",
                    entry.id
                );
            }
        }
    }

    #[test]
    fn apply_roundtrip_preserves_existing_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        // pre-existing user entry with a foreign shape
        std::fs::write(
            &path,
            r#"{"mcpServers": {"devin": {"url": "https://mcp.devin.ai/mcp", "headers": {"Authorization": "Bearer x"}}}}"#,
        )
        .unwrap();
        let entry = catalog().iter().find(|e| e.id == "sequential-thinking").unwrap();
        let spec = spec_for(entry);
        crate::mcp_client::upsert_mcp_server_at(&path, entry.server_name, &spec).unwrap();
        // both entries exist, foreign fields intact
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(value.pointer("/mcpServers/devin/headers/Authorization").is_some(), "foreign entry preserved");
        assert!(
            value.pointer("/mcpServers/sequential-thinking/command").is_some(),
            "new entry mounted"
        );
        // configured names see both
        let names = configured_server_names_at(&path);
        assert!(names.contains("devin") && names.contains("sequential-thinking"));
    }
}
