//! O5-06 — deterministic static security scanning: normalization core.
//!
//! Everything in this file is pure: no processes, no network, no scanner
//! binaries. What lives here is OUR half of two documented wire formats —
//! SARIF 2.1.0 (OASIS open spec, parsed with serde) and the osv-scanner
//! v2 JSON shape — plus the honesty rules the spec pins: paths outside
//! the workspace are rejected, secret-class findings never propagate
//! their values anywhere, severities map into three tiers without
//! vocabulary drift, and fingerprints never embed secret material.
//!
//! Execution of actual scanner binaries lives in `sec_exec.rs`; the tool
//! surface in `sec_scan_tool` — both build on these types.

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SecSeverity {
    Minor,
    Major,
    Critical,
}

impl SecSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            SecSeverity::Minor => "minor",
            SecSeverity::Major => "major",
            SecSeverity::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecFinding {
    pub scanner: String,
    pub rule_id: String,
    pub severity: SecSeverity,
    /// Workspace-relative, posix separators — never absolute, never
    /// containing `..`. Construction is impossible without confinement.
    pub path: String,
    /// 1-based line; 0 means a whole-file finding (lockfile vulnerability
    /// results have no honest line).
    pub line: u32,
    pub column: Option<u32>,
    pub title: String,
    pub detail: String,
    pub fingerprint: String,
    /// Secret-class findings are redaction-carriers: their detail is a
    /// template ("secret of type X, value hidden"), never scanner text,
    /// because scanner messages may quote the match.
    pub is_secret: bool,
}

/// Normalize a scanner-reported artifact path into the confined relative
/// form — or reject it. SARIF producers variously emit `a/b.rs`,
/// `./a/b.rs`, `file:///ws/a/b.rs` or absolute paths; the spec's rule is
/// that nothing escapes the workspace and nothing outside it is ever
/// reported as if inside. Lexical `..` is rejected even when it would
/// resolve back inside — ambiguous traversal is ambiguity, not innocence.
pub fn normalize_report_path(workspace: &std::path::Path, raw: &str) -> Result<String, String> {
    let mut text = raw.trim().replace('\\', "/");
    if let Some(rest) = text.strip_prefix("file://") {
        text = rest.to_string();
        // file:///C:/x → /C:/x on some producers — strip the lone leading
        // slash before a drive letter.
        if text.len() > 3 && text.starts_with('/') && text.as_bytes()[2] == b':' {
            text = text[1..].to_string();
        }
    }
    while let Some(rest) = text.strip_prefix("./") {
        text = rest.to_string();
    }
    if text.is_empty() {
        return Err("empty artifact path".into());
    }
    // Absolute or escaping paths get one chance: relocation under the
    // workspace root. Anything else is outside — rejected, not clamped.
    let is_absolute = text.starts_with('/') || text.starts_with("//") || (text.len() > 2 && text.as_bytes()[1] == b':');
    if is_absolute {
        // Verbatim prefixes differ between producers; strip them from
        // BOTH sides before comparison so the byte arithmetic below
        // measures real characters only. Comparison is case-insensitive
        // (NTFS is), but the reported path keeps its original casing.
        let stripped = text.trim_start_matches("//?/").to_string();
        let ws = workspace.to_string_lossy().replace('\\', "/");
        let ws = ws.trim_start_matches("//?/").trim_end_matches('/').to_string();
        let (text_lower, ws_lower) = (stripped.to_ascii_lowercase(), ws.to_ascii_lowercase());
        if let Some(rest) = text_lower.strip_prefix(&(ws_lower.clone() + "/")) {
            // Byte lengths of the lowercase and original forms are the
            // same here — casing never changes ASCII length, and the
            // paths are byte-identical up to the separator by construction.
            let cut = stripped.len() - rest.len();
            text = stripped[cut..].to_string();
        } else if text_lower == ws_lower {
            return Err("artifact path is the workspace root itself".into());
        } else {
            return Err(format!("artifact path escapes the workspace: {raw}"));
        }
    }
    for comp in text.split('/') {
        if comp == ".." {
            return Err(format!("artifact path traverses out with '..': {raw}"));
        }
    }
    Ok(text)
}

/// SARIF level → panel tier, with the spec's secret floor: a secret-class
/// finding is never below Major no matter what the scanner thought —
/// "warning" on a live credential is vendor optimism, not a tier.
fn map_sarif_severity(level: Option<&str>, secret_class: bool) -> SecSeverity {
    let base = match level.unwrap_or("warning") {
        "error" => SecSeverity::Critical,
        "warning" => SecSeverity::Major,
        "note" | "none" => SecSeverity::Minor,
        _ => SecSeverity::Major,
    };
    if secret_class && base < SecSeverity::Major {
        SecSeverity::Major
    } else {
        base
    }
}

fn sha256_hex(parts: &[&str]) -> String {
    let mut h = sha2::Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    format!("{:x}", h.finalize())
}

/// The spec's fingerprint formula: sha256 over (rule_id, relative path,
/// normalized code line WITHOUT the secret). When the code line is not
/// obtainable the line number stands in — positionally weaker but never
/// secret-bearing; document the fallback in the fingerprint itself.
pub fn fingerprint(rule_id: &str, path: &str, line: u32, code_line: Option<&str>) -> String {
    match code_line {
        Some(code) => {
            let normalized: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
            sha256_hex(&[rule_id, path, &normalized])
        }
        None => sha256_hex(&[rule_id, path, &format!("line:{line}")]),
    }
}

// ── SARIF 2.1.0 ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct SarifLog {
    runs: Option<Vec<SarifRun>>,
}

#[derive(Deserialize)]
struct SarifRun {
    tool: Option<SarifTool>,
    results: Option<Vec<SarifResult>>,
}

#[derive(Deserialize)]
struct SarifTool {
    driver: Option<SarifDriver>,
}

#[derive(Deserialize)]
struct SarifDriver {
    rules: Option<Vec<SarifRule>>,
}

#[derive(Deserialize)]
struct SarifRule {
    id: Option<String>,
    #[serde(rename = "shortDescription")]
    short_description: Option<SarifMessage>,
}

#[derive(Deserialize)]
struct SarifResult {
    #[serde(rename = "ruleId")]
    rule_id: Option<String>,
    level: Option<String>,
    message: Option<SarifMessage>,
    locations: Option<Vec<SarifLocation>>,
}

#[derive(Deserialize)]
struct SarifMessage {
    text: Option<String>,
}

#[derive(Deserialize)]
struct SarifLocation {
    #[serde(rename = "physicalLocation")]
    physical_location: Option<SarifPhysicalLocation>,
}

#[derive(Deserialize)]
struct SarifPhysicalLocation {
    #[serde(rename = "artifactLocation")]
    artifact_location: Option<SarifArtifactLocation>,
    region: Option<SarifRegion>,
}

#[derive(Deserialize)]
struct SarifArtifactLocation {
    uri: Option<String>,
}

#[derive(Deserialize)]
struct SarifRegion {
    #[serde(rename = "startLine")]
    start_line: Option<u32>,
    #[serde(rename = "startColumn")]
    start_column: Option<u32>,
    #[serde(rename = "snippet")]
    snippet: Option<SarifMessage>,
}

/// Parse a SARIF 2.1.0 report. Returns (findings, warnings) — warnings
/// are the honest account of what was dropped and why (escape attempts,
/// unlocated results); broken JSON is an Err, never a panic.
///
/// `secret_scanner`: when true EVERY rule of this scanner is secret-class
/// (gitleaks/trivy-secret shape). `code_line_of` resolves the exact file
/// line for fingerprinting — the tool layer reads the workspace, tests
/// pass fixtures; None degrades fingerprints to the positional form.
pub fn parse_sarif_report(
    scanner: &str,
    workspace: &std::path::Path,
    bytes: &[u8],
    secret_scanner: bool,
    code_line_of: &dyn Fn(&str, u32) -> Option<String>,
) -> anyhow::Result<(Vec<SecFinding>, Vec<String>)> {
    let log: SarifLog = serde_json::from_slice(bytes)
        .map_err(|e| anyhow::anyhow!("not a parseable SARIF report: {e}"))?;
    let mut findings = Vec::new();
    let mut warnings = Vec::new();
    for run in log.runs.unwrap_or_default() {
        // Rule metadata: shortDescription is the honest title source —
        // result.message may quote the matched secret verbatim.
        let rule_titles: std::collections::HashMap<String, String> = run
            .tool
            .as_ref()
            .and_then(|t| t.driver.as_ref())
            .and_then(|d| d.rules.as_ref())
            .map(|rules| {
                rules
                    .iter()
                    .filter_map(|r| {
                        Some((
                            r.id.clone()?,
                            r.short_description.as_ref().and_then(|m| m.text.clone()).unwrap_or_default(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for result in run.results.unwrap_or_default() {
            let rule_id = result.rule_id.clone().unwrap_or_else(|| scanner.to_string());
            let Some(loc) = result.locations.as_ref().and_then(|l| l.first()) else {
                warnings.push(format!("{scanner}/{rule_id}: result without any location — dropped"));
                continue;
            };
            let Some(phys) = loc.physical_location.as_ref() else {
                warnings.push(format!("{scanner}/{rule_id}: location without physicalLocation — dropped"));
                continue;
            };
            let Some(uri) = phys.artifact_location.as_ref().and_then(|a| a.uri.as_ref()) else {
                warnings.push(format!("{scanner}/{rule_id}: no artifact uri — dropped"));
                continue;
            };
            let path = match normalize_report_path(workspace, uri) {
                Ok(p) => p,
                Err(e) => {
                    warnings.push(format!("{scanner}/{rule_id}: {e} — dropped"));
                    continue;
                }
            };
            let region = phys.region.as_ref();
            let line = region.and_then(|r| r.start_line).unwrap_or(0);
            let column = region.and_then(|r| r.start_column);
            let snippet = region.and_then(|r| r.snippet.as_ref()).and_then(|s| s.text.as_deref());
            // Secret-class findings fingerprint positionally, period: the
            // snippet can quote the secret itself, and even one-way-hashed
            // the spec's formula is the code line WITHOUT the secret —
            // positional is the only honest input left.
            let code_line = if secret_scanner {
                None
            } else {
                snippet.map(str::to_string).or_else(|| if line > 0 { code_line_of(&path, line) } else { None })
            };

            let (title, detail) = if secret_scanner {
                // The template IS the whole disclosure: scanner message
                // text never propagates for secret-class rules, because
                // producers differ in what they quote. The type of the
                // secret — the rule id — is the actionable part.
                (
                    format!("{rule_id}: secret value hidden"),
                    format!("a secret matching rule '{rule_id}' was found in {path} at line {line}; the value itself is redacted by design — rotate it, then remove it"),
                )
            } else {
                let message = result.message.as_ref().and_then(|m| m.text.clone()).unwrap_or_default();
                let title = rule_titles.get(&rule_id).cloned().filter(|t| !t.is_empty()).unwrap_or_else(|| rule_id.clone());
                (title, message)
            };
            findings.push(SecFinding {
                scanner: scanner.to_string(),
                rule_id: rule_id.clone(),
                severity: map_sarif_severity(result.level.as_deref(), secret_scanner),
                path: path.clone(),
                line,
                column,
                title,
                detail,
                fingerprint: fingerprint(&rule_id, &path, line, code_line.as_deref()),
                is_secret: secret_scanner,
            });
        }
    }
    Ok((findings, warnings))
}

// ── osv-scanner v2 JSON ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct OsvReport {
    results: Option<Vec<OsvSource>>,
}

#[derive(Deserialize)]
struct OsvSource {
    source: Option<OsvSourceInfo>,
    packages: Option<Vec<OsvPackage>>,
}

#[derive(Deserialize)]
struct OsvSourceInfo {
    path: Option<String>,
}

#[derive(Deserialize)]
struct OsvPackage {
    package: Option<OsvPackageInfo>,
    vulnerabilities: Option<Vec<OsvVuln>>,
    groups: Option<Vec<OsvGroup>>,
}

#[derive(Deserialize)]
struct OsvPackageInfo {
    name: Option<String>,
    version: Option<String>,
    ecosystem: Option<String>,
}

#[derive(Deserialize)]
struct OsvVuln {
    id: Option<String>,
    summary: Option<String>,
    severity: Option<Vec<OsvSeverityEntry>>,
    database_specific: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct OsvSeverityEntry {
    score: Option<String>,
}

#[derive(Deserialize)]
struct OsvGroup {
    ids: Option<Vec<String>>,
}

/// Severity from CVSS when parseable: >= 9.0 critical, >= 7.0 major,
/// below minor. Absent scoring: a dependency with a known advisory is
/// never noise — Major stands, because "we don't know how bad" is not
/// "not bad". database_specific.severity (CRITICAL/HIGH/MODERATE/LOW)
/// takes precedence when present — the database's own judgment over
/// arithmetic.
fn osv_severity(v: &OsvVuln) -> SecSeverity {
    if let Some(db) = v.database_specific.as_ref() {
        if let Some(sev) = db.get("severity").and_then(|s| s.as_str()) {
            return match sev.to_ascii_uppercase().as_str() {
                "CRITICAL" => SecSeverity::Critical,
                "HIGH" | "MODERATE" | "MEDIUM" => SecSeverity::Major,
                _ => SecSeverity::Minor,
            };
        }
    }
    for entry in v.severity.iter().flatten() {
        if let Some(score) = entry.score.as_ref() {
            // CVSS vector strings carry the score only in v4; v3 vectors
            // don't embed a number — then the honest fallback stands.
            if let Ok(n) = score.parse::<f32>() {
                return if n >= 9.0 {
                    SecSeverity::Critical
                } else if n >= 7.0 {
                    SecSeverity::Major
                } else {
                    SecSeverity::Minor
                };
            }
        }
    }
    SecSeverity::Major
}

/// Parse osv-scanner v2 `--format json` output. Dependency advisories
/// are whole-file findings: line 0 honestly, because OSV knows nothing
/// about line positions in a lockfile and inventing one is fabrication.
pub fn parse_osv_report(
    workspace: &std::path::Path,
    bytes: &[u8],
) -> anyhow::Result<(Vec<SecFinding>, Vec<String>)> {
    let report: OsvReport = serde_json::from_slice(bytes)
        .map_err(|e| anyhow::anyhow!("not a parseable osv-scanner report: {e}"))?;
    let mut findings = Vec::new();
    let mut warnings = Vec::new();
    for source in report.results.unwrap_or_default() {
        let raw_path = source.source.as_ref().and_then(|s| s.path.clone()).unwrap_or_default();
        let path = match normalize_report_path(workspace, &raw_path) {
            Ok(p) => p,
            Err(e) => {
                warnings.push(format!("osv-scanner: {e} — source dropped"));
                continue;
            }
        };
        for pkg in source.packages.unwrap_or_default() {
            let info = pkg.package.as_ref();
            let name = info.and_then(|i| i.name.clone()).unwrap_or_else(|| "?".into());
            let version = info.and_then(|i| i.version.clone()).unwrap_or_else(|| "?".into());
            let ecosystem = info.and_then(|i| i.ecosystem.clone()).unwrap_or_else(|| "?".into());
            // Groups collapse aliased duplicates at the source: one
            // advisory identity, one finding. The reporter is the FIRST
            // member actually present in the vulnerability list — never
            // a canonical id that might not itself be listed, because
            // skipping towards an absent canonical would silently drop
            // the finding entirely.
            let mut id_to_group: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for (gi, group) in pkg.groups.iter().flatten().enumerate() {
                if let Some(ids) = group.ids.as_ref() {
                    for id in ids {
                        id_to_group.insert(id.clone(), gi);
                    }
                }
            }
            let mut groups_reported: std::collections::HashSet<usize> = std::collections::HashSet::new();
            for vuln in pkg.vulnerabilities.unwrap_or_default() {
                let Some(id) = vuln.id.clone() else { continue };
                if let Some(gi) = id_to_group.get(&id) {
                    if !groups_reported.insert(*gi) {
                        continue;
                    }
                }
                let severity = osv_severity(&vuln);
                let summary = vuln.summary.clone().unwrap_or_else(|| id.clone());
                findings.push(SecFinding {
                    scanner: "osv-scanner".to_string(),
                    rule_id: id.clone(),
                    severity,
                    path: path.clone(),
                    line: 0,
                    column: None,
                    title: format!("{id}: {name} {version} ({ecosystem})"),
                    detail: format!(
                        "dependency {name} {version} has a known advisory: {summary}. Upgrade the dependency; the exact line is the lockfile entry for '{name}'"
                    ),
                    fingerprint: fingerprint(&id, &path, 0, Some(&format!("{name} {version}"))),
                    is_secret: false,
                });
            }
        }
    }
    Ok((findings, warnings))
}

/// Dedup by the spec's key (rule_id, path, line) — first occurrence
/// wins; scanners overlapping in coverage must not multiply the noise.
pub fn dedup_findings(findings: Vec<SecFinding>) -> Vec<SecFinding> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for f in findings {
        if seen.insert((f.rule_id.clone(), f.path.clone(), f.line)) {
            out.push(f);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> std::path::PathBuf {
        // A workspace path shape deliberately mixing separators — the
        // normalization must be separator-agnostic in both directions.
        std::path::PathBuf::from(r"D:\ws\proj")
    }

    const SARIF_FIXTURE: &str = r##"{
      "version": "2.1.0",
      "runs": [{
        "tool": {"driver": {"name": "fakescan", "rules": [
          {"id": "no-shell-format", "shortDescription": {"text": "shell command built with format!"}},
          {"id": "hardcoded-key", "shortDescription": {"text": "hardcoded API key"}}
        ]}},
        "results": [
          {"ruleId": "no-shell-format", "level": "error", "message": {"text": "command injection risk"},
           "locations": [{"physicalLocation": {"artifactLocation": {"uri": "src/main.rs"}, "region": {"startLine": 12, "startColumn": 5}}}]},
          {"ruleId": "no-shell-format", "level": "warning", "message": {"text": "same rule, warning tier"},
           "locations": [{"physicalLocation": {"artifactLocation": {"uri": "src/lib.rs"}, "region": {"startLine": 30}}}]},
          {"ruleId": "note-rule", "level": "note", "message": {"text": "minor observation"},
           "locations": [{"physicalLocation": {"artifactLocation": {"uri": "src/x.rs"}, "region": {"startLine": 3}}}]},
          {"ruleId": "escape-rule", "level": "error", "message": {"text": "outside"},
           "locations": [{"physicalLocation": {"artifactLocation": {"uri": "../outside.rs"}, "region": {"startLine": 1}}}]},
          {"ruleId": "no-shell-format", "level": "error", "message": {"text": "duplicate of the first"},
           "locations": [{"physicalLocation": {"artifactLocation": {"uri": "src/main.rs"}, "region": {"startLine": 12, "startColumn": 5}}}]}
        ]
      }]
    }"##;

    fn no_resolver(_: &str, _: u32) -> Option<String> {
        None
    }

    #[test]
    fn sarif_levels_map_to_three_tiers() {
        let (findings, warnings) = parse_sarif_report("fakescan", &ws(), SARIF_FIXTURE.as_bytes(), false, &no_resolver).unwrap();
        let main = findings.iter().find(|f| f.path == "src/main.rs").unwrap();
        assert_eq!(main.severity, SecSeverity::Critical, "error → Critical");
        let lib = findings.iter().find(|f| f.path == "src/lib.rs").unwrap();
        assert_eq!(lib.severity, SecSeverity::Major, "warning → Major");
        let note = findings.iter().find(|f| f.rule_id == "note-rule").unwrap();
        assert_eq!(note.severity, SecSeverity::Minor, "note → Minor");
        assert!(warnings.iter().any(|w| w.contains("escape-rule")), "the escape attempt is a named warning: {warnings:?}");
    }

    #[test]
    fn traversal_paths_are_rejected_not_clamped() {
        assert!(normalize_report_path(&ws(), "../outside.rs").is_err());
        assert!(normalize_report_path(&ws(), "a/../../b.rs").is_err());
        assert!(normalize_report_path(&ws(), "/etc/passwd").is_err());
        // and the legitimate forms pass
        assert_eq!(normalize_report_path(&ws(), "src/main.rs").unwrap(), "src/main.rs");
        assert_eq!(normalize_report_path(&ws(), "./src/main.rs").unwrap(), "src/main.rs");
        assert_eq!(normalize_report_path(&ws(), "src\\win.rs").unwrap(), "src/win.rs");
    }

    #[test]
    fn absolute_paths_inside_the_workspace_relativize_outside_ones_die() {
        let inside = normalize_report_path(&ws(), r"D:\ws\proj\src\main.rs").unwrap();
        assert_eq!(inside, "src/main.rs", "absolute-inside becomes relative");
        let inside_posix = normalize_report_path(&ws(), "file:///D:/ws/proj/src/lib.rs").unwrap();
        assert_eq!(inside_posix, "src/lib.rs");
        assert!(normalize_report_path(&ws(), r"D:\ws\other\main.rs").is_err(), "a sibling workspace is outside");
        assert!(normalize_report_path(&ws(), r"D:\ws\proj-evil\main.rs").is_err(), "prefix-similarity is not containment");
    }

    #[test]
    fn dedup_merges_identical_keys_and_broken_json_errors_without_panic() {
        let (findings, _) = parse_sarif_report("fakescan", &ws(), SARIF_FIXTURE.as_bytes(), false, &no_resolver).unwrap();
        let before = findings.len();
        let deduped = dedup_findings(findings);
        assert_eq!(deduped.len(), before - 1, "the exact (rule, path, line) duplicate merged");
        assert!(parse_sarif_report("x", &ws(), b"{not json", false, &no_resolver).is_err(), "broken JSON is Err, never a panic");
        assert!(parse_sarif_report("x", &ws(), b"", false, &no_resolver).is_err());
    }

    #[test]
    fn secret_findings_carry_no_scanner_text_anywhere() {
        // canary-driven proof: the scanner DID quote the canary in its
        // message — the normalized finding must not propagate it in any field
        let canary = "AKIA-CANARY-99887766";
        let sarif = format!(
            r##"{{"version":"2.1.0","runs":[{{"tool":{{"driver":{{"name":"gleaks","rules":[]}}}},"results":[
              {{"ruleId":"aws-key","level":"warning","message":{{"text":"exposed key {canary} in plain sight"}},
               "locations":[{{"physicalLocation":{{"artifactLocation":{{"uri":"keys.txt"}},"region":{{"startLine":7,"snippet":{{"text":"key = {canary}"}}}}}}}}]}}
            ]}}]}}"##
        );
        let (findings, _) = parse_sarif_report("gitleaks", &ws(), sarif.as_bytes(), true, &no_resolver).unwrap();
        assert_eq!(findings.len(), 1);
        let f = &findings[0];
        assert!(f.is_secret);
        assert!(!f.title.contains(canary), "title clean: {}", f.title);
        assert!(!f.detail.contains(canary), "detail clean: {}", f.detail);
        assert!(!format!("{f:?}").contains(canary), "even the Debug shape carries nothing");
        // the secret floor: warning-level secret is Major, never below
        assert_eq!(f.severity, SecSeverity::Major, "secret floor lifts warning to Major");
        // and the snippet — which carried the canary — never reaches the
        // fingerprint: secret findings fingerprint positionally, period
        let positional = fingerprint("aws-key", "keys.txt", 7, None);
        assert_eq!(f.fingerprint, positional, "secret fingerprints never ingest the snippet");
    }

    #[test]
    fn osv_report_groups_aliases_and_maps_severity() {
        let fixture = r##"{
          "results": [{
            "source": {"path": "D:\\ws\\proj\\Cargo.lock", "type": "lockfile"},
            "packages": [{
              "package": {"name": "openssl", "version": "0.10.55", "ecosystem": "crates.io"},
              "vulnerabilities": [
                {"id": "GHSA-aaaa-1111", "summary": "memory corruption", "database_specific": {"severity": "CRITICAL"}},
                {"id": "RUSTSEC-2024-0001", "summary": "same cve, other hat", "database_specific": {"severity": "CRITICAL"}},
                {"id": "GHSA-bbbb-2222", "summary": "minor leak", "database_specific": {"severity": "LOW"}}
              ],
              "groups": [
                {"ids": ["GHSA-aaaa-1111", "RUSTSEC-2024-0001"], "aliases": ["CVE-2024-0001"]}
              ]
            }]
          }]
        }"##;
        let (findings, warnings) = parse_osv_report(&ws(), fixture.as_bytes()).unwrap();
        assert!(warnings.is_empty(), "clean parse: {warnings:?}");
        assert_eq!(findings.len(), 2, "the aliased pair collapsed to one: {findings:?}");
        let crit = findings.iter().find(|f| f.detail.contains("memory corruption")).unwrap();
        assert_eq!(crit.severity, SecSeverity::Critical, "database CRITICAL → Critical");
        assert_eq!(crit.line, 0, "lockfile advisories are honest whole-file findings");
        assert!(crit.title.contains("openssl 0.10.55"), "the dependency identity is the title: {}", crit.title);
        let low = findings.iter().find(|f| f.detail.contains("minor leak")).unwrap();
        assert_eq!(low.severity, SecSeverity::Minor, "LOW → Minor");
        assert_ne!(crit.fingerprint, low.fingerprint);
    }
}
