//! O3-14 slice E — nuclei as an optional external process inside kern.
//!
//! The security posture is the spec's, and it is uncompromising:
//!
//! - nuclei is NEVER linked — it is an external binary, preloaded into the
//!   user-owned cache directory by an explicit human action;
//! - it runs only inside the kern sandbox with the engagement scope active,
//!   so kern's egress proxy remains the real network controller;
//! - the argv is built by one pure function with the invariants the spec
//!   mandates: `-duc` (no update phone-home), `-ni` (no interactsh OAST
//!   callbacks — target data must never reach oast.pro/oast.live),
//!   `-jsonl -omit-raw` (machine-readable, non-leaking output), `-eh`
//!   (exclude out-of-scope hosts), rate limit and timeout from the scope;
//! - code/file/headless template execution and every cloud/dashboard/AI
//!   upload path are forbidden — and the builder structurally cannot emit
//!   them, because there is no parameter that would add them.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Flags that must never appear in a scan argv. The unit test pins this
/// table against the builder's output; the builder's real defense is
/// structural (no parameter emits them), the test is the regression lock.
pub const FORBIDDEN_FLAGS: &[&str] = &[
    "-code",
    "-file",
    "-lfa",
    "-headless",
    "-dashboard",
    "-cloud-upload",
    "-pdu",
    "-ai",
    "-llm",
];

/// Flags every scan argv must carry, per the spec: machine-readable output
/// without raw request/response leakage, no update phone-home, no
/// interactsh third-party callbacks, out-of-scope host exclusion.
pub const MANDATORY_FLAGS: &[&str] = &["-jsonl", "-omit-raw", "-duc", "-ni", "-eh"];

/// Parameters of one scan invocation, derived from the engagement scope
/// plus the user-prepared local installation. All network shaping values
/// come from the user-owned scope — never from model-controlled input.
pub struct ScanPlan<'a> {
    /// Targets the scan addresses. Every entry must already be inside the
    /// engagement scope — the caller enforces that, this builder only
    /// refuses the empty shape honestly.
    pub targets: &'a [String],
    /// Templates directory INSIDE the box (read-only mount of the user's
    /// preloaded cache). nuclei only ever sees the local directory form.
    pub templates_dir_in_box: &'a str,
    /// `scope.max_rate_per_sec` — the engagement's own rate ceiling.
    pub max_rate_per_sec: u32,
    /// Scan timeout in seconds.
    pub timeout_secs: u32,
}

/// Build the scan argv. Pure: the same plan always yields the same argv,
/// and nothing in the type system lets a caller smuggle a forbidden flag
/// in — there is no free-form args parameter anywhere in the interface.
pub fn build_nuclei_argv(plan: &ScanPlan) -> Result<Vec<String>, String> {
    if plan.targets.is_empty() {
        return Err("nuclei scan with no targets is meaningless — refusing to build argv".to_string());
    }
    if plan.max_rate_per_sec == 0 {
        return Err("scope max_rate_per_sec is zero — the engagement forbids scanning".to_string());
    }
    if plan.timeout_secs == 0 {
        return Err("scan timeout is zero — refusing an unbounded scan".to_string());
    }
    for target in plan.targets {
        // Targets must be hosts/URLs, never flag-shaped: a target starting
        // with '-' would smuggle nuclei flags through the positional list.
        if target.starts_with('-') {
            return Err(format!("scan target {target:?} is flag-shaped — refusing"));
        }
        if target.trim() != target || target.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(format!("scan target {target:?} has whitespace/control characters — refusing"));
        }
    }
    let mut argv: Vec<String> = vec!["nuclei".to_string()];
    for flag in MANDATORY_FLAGS {
        argv.push((*flag).to_string());
    }
    argv.push("-rate-limit".to_string());
    argv.push(plan.max_rate_per_sec.to_string());
    argv.push("-timeout".to_string());
    argv.push(plan.timeout_secs.to_string());
    argv.push("-t".to_string());
    argv.push(plan.templates_dir_in_box.to_string());
    for target in plan.targets {
        argv.push("-u".to_string());
        argv.push(target.clone());
    }
    // Structural invariant, checked rather than assumed: nothing in the
    // construction above may ever produce a forbidden flag. Cheap to
    // verify here because the cost of being wrong is a cloud upload.
    debug_assert!(
        !argv.iter().any(|a| FORBIDDEN_FLAGS.contains(&a.as_str())),
        "nuclei argv builder emitted a forbidden flag"
    );
    Ok(argv)
}

/// One findings record from nuclei's `-jsonl` stream. Only the fields the
/// findings machinery consumes are modeled; unknown fields are tolerated
/// because nuclei versions drift.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NucleiFinding {
    #[serde(default, rename = "template-id")]
    pub template_id: String,
    #[serde(default)]
    pub host: String,
    #[serde(default, rename = "matched-at")]
    pub matched_at: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub info: Option<NucleiFindingInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NucleiFindingInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub severity: Option<String>,
}

/// Parse one JSONL output stream into findings. Blank lines are skipped;
/// malformed lines are collected rather than silently dropped — a scan
/// whose output cannot be read honestly is evidence of nothing, and the
/// caller must be able to say so.
pub fn parse_nuclei_jsonl(output: &str) -> (Vec<NucleiFinding>, Vec<String>) {
    let mut findings = Vec::new();
    let mut malformed = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<NucleiFinding>(line) {
            Ok(f) => findings.push(f),
            Err(e) => malformed.push(format!("{}: {}", e, line.chars().take(80).collect::<String>())),
        }
    }
    (findings, malformed)
}

/// The user-owned local installation layout: `<config>/nuclei/` holds the
/// linux binary (for in-box execution) and `templates/` (preloaded by an
/// explicit human action — never auto-downloaded by the agent, since the
/// download itself would be network activity outside the engagement). The
/// config root follows the same resolution as the security scope file:
/// OPALINE_CONFIG_DIR when set, otherwise ~/.opaline.
pub fn nuclei_install_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("OPALINE_CONFIG_DIR") {
        return Some(PathBuf::from(dir).join("nuclei"));
    }
    #[cfg(windows)]
    let home = std::env::var("USERPROFILE").ok();
    #[cfg(not(windows))]
    let home = std::env::var("HOME").ok();
    home.map(|h| PathBuf::from(h).join(".opaline").join("nuclei"))
}

/// Honest presence probe: what the scan path needs and what is missing.
/// The caller turns this into either an understandable install error or
/// an OPALINE-SKIP marker — never a green verification by absence.
#[derive(Debug, PartialEq, Eq)]
pub enum NucleiReadiness {
    Ready { binary: PathBuf, templates: PathBuf },
    Missing(Vec<String>),
}

pub fn probe_nuclei_installation(config_dir_override: Option<&Path>) -> NucleiReadiness {
    let mut missing = Vec::new();
    let base = config_dir_override.map(|h| h.join("nuclei")).or_else(nuclei_install_dir);
    let Some(base) = base else {
        return NucleiReadiness::Missing(vec!["cannot locate ~/.opaline — home directory unknown".to_string()]);
    };
    // The in-box binary must be a LINUX binary: kern boxes are Linux even
    // when the host is Windows, so the presence check looks for the plain
    // `nuclei` name, never `.exe`.
    let binary = base.join("nuclei");
    if !binary.is_file() {
        missing.push(format!(
            "{} — linux nuclei binary not found; download the linux-amd64 release manually and place it here (explicit user action, never agent-driven)",
            binary.display()
        ));
    }
    let templates = base.join("templates");
    if !templates.is_dir() {
        missing.push(format!(
            "{} — nuclei-templates directory not found; preloading templates is an explicit user action",
            templates.display()
        ));
    }
    if missing.is_empty() {
        NucleiReadiness::Ready { binary, templates }
    } else {
        NucleiReadiness::Missing(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan<'a>(targets: &'a [String]) -> ScanPlan<'a> {
        ScanPlan { targets, templates_dir_in_box: "/opt/nuclei-templates", max_rate_per_sec: 10, timeout_secs: 600 }
    }

    #[test]
    fn argv_carries_every_mandatory_flag() {
        let targets = vec!["http://lab.example.com".to_string()];
        let argv = build_nuclei_argv(&plan(&targets)).unwrap();
        for flag in MANDATORY_FLAGS {
            assert!(argv.iter().any(|a| a == flag), "mandatory flag {flag} missing from {argv:?}");
        }
    }

    #[test]
    fn argv_never_contains_forbidden_flags() {
        let targets = vec!["http://lab.example.com".to_string(), "http://10.0.0.5".to_string()];
        let argv = build_nuclei_argv(&plan(&targets)).unwrap();
        for forbidden in FORBIDDEN_FLAGS {
            assert!(
                !argv.iter().any(|a| a == forbidden || a.starts_with(&format!("{forbidden}="))),
                "forbidden flag {forbidden} present in {argv:?}"
            );
        }
        // Defense in depth on the values too: nothing cloud-shaped may
        // appear anywhere in the argv, even as a stray value.
        assert!(!argv.iter().any(|a| a.contains("cloud") || a.contains("dashboard")), "{argv:?}");
    }

    #[test]
    fn rate_limit_and_timeout_come_from_the_scope() {
        let targets = vec!["http://lab.example.com".to_string()];
        let mut p = plan(&targets);
        p.max_rate_per_sec = 7;
        p.timeout_secs = 123;
        let argv = build_nuclei_argv(&p).unwrap();
        let rl = argv.iter().position(|a| a == "-rate-limit").unwrap();
        assert_eq!(argv[rl + 1], "7");
        let to = argv.iter().position(|a| a == "-timeout").unwrap();
        assert_eq!(argv[to + 1], "123");
    }

    #[test]
    fn templates_are_the_local_directory_form_only() {
        let targets = vec!["http://lab.example.com".to_string()];
        let argv = build_nuclei_argv(&plan(&targets)).unwrap();
        let t = argv.iter().position(|a| a == "-t").unwrap();
        assert_eq!(argv[t + 1], "/opt/nuclei-templates");
        // Never a remote templates source.
        assert!(!argv.iter().any(|a| a.starts_with("-tu") || a == "-update-templates"));
    }

    #[test]
    fn degenerate_plans_are_refused() {
        assert!(build_nuclei_argv(&plan(&[])).is_err(), "empty target list must refuse");
        let targets = vec!["http://x".to_string()];
        let mut p = plan(&targets);
        p.max_rate_per_sec = 0;
        assert!(build_nuclei_argv(&p).is_err(), "zero rate limit must refuse");
        let mut p = plan(&targets);
        p.timeout_secs = 0;
        assert!(build_nuclei_argv(&p).is_err(), "zero timeout must refuse");
        let evil = vec!["-headless".to_string()];
        assert!(build_nuclei_argv(&plan(&evil)).is_err(), "flag-shaped target must refuse");
        let whitespace = vec!["http://x\n evil".to_string()];
        assert!(build_nuclei_argv(&plan(&whitespace)).is_err(), "control chars must refuse");
    }

    #[test]
    fn jsonl_parse_is_honest_about_malformed_lines() {
        let output = concat!(
            "{\"template-id\":\"cve-2021-41773\",\"host\":\"http://lab\",\"matched-at\":\"http://lab/cgi-bin\",\"severity\":\"high\",\"info\":{\"name\":\"Apache Path Traversal\"}}\n",
            "\n",
            "this is not json\n",
            "{\"template-id\":\"x\"}\n"
        );
        let (findings, malformed) = parse_nuclei_jsonl(output);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].template_id, "cve-2021-41773");
        assert_eq!(findings[0].severity.as_deref(), Some("high"));
        assert_eq!(malformed.len(), 1, "the malformed line must surface, not vanish");
    }

    #[test]
    fn readiness_reports_exactly_what_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let probe = probe_nuclei_installation(Some(tmp.path()));
        let NucleiReadiness::Missing(missing) = probe else { panic!("empty dir must not be ready") };
        assert!(missing.iter().any(|m| m.contains("linux nuclei binary")), "{missing:?}");
        assert!(missing.iter().any(|m| m.contains("templates")), "{missing:?}");
    }

    #[test]
    fn readiness_flips_when_installation_is_complete() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nuclei");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nuclei"), b"fake-binary").unwrap();
        std::fs::create_dir_all(dir.join("templates")).unwrap();
        // probe with home = tmp means base = tmp/nuclei — so the layout is
        // tmp/nuclei/nuclei and tmp/nuclei/templates, exactly what we built.
        assert!(
            matches!(probe_nuclei_installation(Some(tmp.path())), NucleiReadiness::Ready { .. }),
            "complete installation must be ready"
        );
        // The windows binary must not count: inside kern the host .exe is useless.
        let tmp2 = tempfile::tempdir().unwrap();
        let dir2 = tmp2.path().join("nuclei");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(dir2.join("nuclei.exe"), b"windows-binary").unwrap();
        std::fs::create_dir_all(dir2.join("templates")).unwrap();
        let probe = probe_nuclei_installation(Some(tmp2.path()));
        assert!(matches!(probe, NucleiReadiness::Missing(_)), "a host .exe must not count as the in-box binary");
    }
}
