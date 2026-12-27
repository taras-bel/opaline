//! O3-14 slice E part 2 — the `security_scan` tool: nuclei inside kern,
//! mediated so the model can never shape the scanner's argv itself.
//!
//! Off by default in the strongest sense the runtime offers: the tool is
//! not even registered unless the user has performed the explicit preload
//! action (linux binary + templates in the user-owned install dir), and
//! every invocation requires an active, unexpired, id-matching engagement
//! scope from the user's own file. The scan box gets no workspace mount
//! at all — the scanner needs only its read-only install tree and the
//! egress intersection the profile machinery computes.

use crate::framework::{cap_output, error_output, RiskClass, Tool, ToolContext, ToolOutput};
use opaline_providers::ToolSpec;
use crate::nuclei_scan::{build_nuclei_argv, parse_nuclei_jsonl, probe_nuclei_installation, NucleiReadiness, ScanPlan};
use crate::sandbox_policy::{parse_egress_target, EgressDecision, EgressTarget};
use crate::security_scope::{load_active_scope, ScopeLoad};
use serde_json::{json, Value};
use std::time::Duration;

/// Registration gate — the off-by-default contract. The tool exists in
/// the model's catalog only after the explicit user preload; nothing the
/// model does can make it appear.
pub fn scan_tool_available() -> bool {
    matches!(probe_nuclei_installation(None), NucleiReadiness::Ready { .. })
}

pub struct SecurityScan;

/// Canonicalize a model-supplied narrowing target: optional scheme strip,
/// lowercase, trailing-dot removal — then the shared egress validator,
/// exactly the normalization the scope file itself went through.
fn canonicalize_scan_target(raw: &str) -> Result<EgressTarget, String> {
    let mut host = raw.trim().to_string();
    if let Some(pos) = host.find("://") {
        host = host[pos + 3..].to_string();
    }
    // Strip any path component and userinfo — a scan target is a host.
    if let Some(at) = host.rfind('@') {
        host = host[at + 1..].to_string();
    }
    if let Some(slash) = host.find('/') {
        host = host[..slash].to_string();
    }
    // Bracketed or bare port split, mirroring the pre-check's rules.
    if host.starts_with('[') {
        if let Some(end) = host.find(']') {
            host = host[1..end].to_string();
        }
    } else if let Some(colon) = host.rfind(':') {
        if host[..colon].chars().all(|c| c.is_ascii_digit() || c == '.') || host[..colon].chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
            host = host[..colon].to_string();
        }
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("scan target {raw:?} has no host"));
    }
    parse_egress_target(&host).map_err(|e| format!("scan target {raw:?} is not a valid host: {e}"))
}

/// Render a scope target back to the string form nuclei understands.
fn render_scope_target(target: &EgressTarget) -> String {
    match target {
        EgressTarget::Domain(d) => d.clone(),
        EgressTarget::Network(n) => n.to_string(),
        EgressTarget::Any => "*".to_string(),
    }
}

#[async_trait::async_trait]
impl Tool for SecurityScan {
    fn name(&self) -> &'static str {
        "security_scan"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Run a nuclei template scan against targets inside the user's authorized \
                 security-testing scope. The scanner executes inside the kern sandbox with the \
                 engagement's egress intersection — it cannot reach anything outside the scope. \
                 Template execution flags (-code/-file/-headless) and all cloud/upload paths are \
                 structurally impossible in the mediated argv. Output lands as structured findings \
                 in .opaline/sec-scan/ — this tool returns only a compact summary. Requires an \
                 active unexpired scope in ~/.opaline/security-scope.json."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "scope_id": {"type": "string", "description": "Id of the user's security-testing scope. Targets, rate limit and expiry come from the user's file, never from this call"},
                    "targets": {"type": "array", "items": {"type": "string"}, "description": "Optional narrowing subset of the scope targets. Every entry must be inside the engagement — widening is refused"},
                    "timeout_secs": {"type": "integer", "description": "Scan timeout in seconds (default 600, max 3600)", "default": 600}
                },
                "required": ["scope_id"]
            }),
        }
    }

    fn risk(&self, _args: &Value) -> RiskClass {
        // Active scanning is intrusive by definition — always at least a
        // write-class action, even though the engagement boundary itself is
        // enforced by scope validation and kern, not by the risk label.
        RiskClass::Write
    }

    async fn execute(&self, args: Value, ctx: &mut ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(scope_id) = args.get("scope_id").and_then(Value::as_str) else {
            return Ok(error_output("missing required argument: scope_id"));
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let scope = match load_active_scope(scope_id, now) {
            ScopeLoad::Active(scope) => scope,
            ScopeLoad::Unavailable(reason) => {
                return Ok(error_output(format!("security scan refused — no active scope: {reason}")));
            }
        };
        // Targets: the model may narrow the engagement, never widen it.
        // Default is every scope target.
        let mut scan_targets: Vec<String> = Vec::new();
        if let Some(list) = args.get("targets").and_then(Value::as_array) {
            for raw in list {
                let Some(raw) = raw.as_str() else {
                    return Ok(error_output("targets entries must be strings"));
                };
                match canonicalize_scan_target(raw) {
                    Ok(target) => {
                        if !scope.covers(&target) {
                            return Ok(error_output(format!(
                                "security scan refused — target {raw:?} is outside engagement '{}'; \
                                 targets come from the user's scope file and cannot be widened by the model",
                                scope.scope_id
                            )));
                        }
                        scan_targets.push(render_scope_target(&target));
                    }
                    Err(e) => return Ok(error_output(format!("security scan refused — {e}"))),
                }
            }
            if scan_targets.is_empty() {
                return Ok(error_output("security scan refused — empty narrowing list; omit targets to scan the whole engagement"));
            }
        } else {
            for (target, _) in &scope.targets {
                scan_targets.push(render_scope_target(target));
            }
            if scan_targets.is_empty() {
                return Ok(error_output("security scan refused — the engagement has no targets"));
            }
        }
        // A wildcard scan target is meaningless for nuclei and a sign the
        // scope itself is degenerate for scanning.
        if scan_targets.iter().any(|t| t == "*") {
            return Ok(error_output("security scan refused — wildcard scope targets are not scannable; name concrete engagement hosts"));
        }

        // Environment checks come after the pure validation: a scan that
        // is refused on engagement grounds must say so even on a machine
        // without kern or nuclei — the refusal is about the scope, not
        // the local installation.
        let (binary, _templates) = match probe_nuclei_installation(None) {
            NucleiReadiness::Ready { binary, templates } => (binary, templates),
            NucleiReadiness::Missing(missing) => {
                return Ok(error_output(format!(
                    "security scan unavailable — nuclei installation incomplete:\n{}",
                    missing.join("\n")
                )));
            }
        };
        let Some(kern) = crate::shell::resolve_kern() else {
            return Ok(error_output(
                "security scan unavailable — kern is not installed; active checks never run on the host",
            ));
        };

        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(600)
            .min(3600) as u32;
        let plan = ScanPlan {
            targets: &scan_targets,
            templates_dir_in_box: "/opt/nuclei/templates",
            max_rate_per_sec: scope.max_rate_per_sec,
            timeout_secs,
        };
        let mut scan_argv = match build_nuclei_argv(&plan) {
            Ok(argv) => argv,
            Err(e) => return Ok(error_output(format!("security scan refused — {e}"))),
        };
        // Inside the box the binary rides the read-only install mount.
        scan_argv[0] = "/opt/nuclei/nuclei".to_string();

        // The egress decision flows through the same profile machinery the
        // shell uses: user sandbox policy ∩ engagement targets. A scan
        // whose network is denied wholesale is pointless — say so honestly
        // instead of charging the box for nothing.
        let shellish = json!({"command": scan_argv.join(" "), "sandbox": true, "scope_id": scope_id});
        let mut profile = crate::sandbox_policy::effective_shell_profile(&shellish, &crate::sandbox_policy::user_sandbox_policy());
        crate::security_scope::apply_scope_input(&mut profile, &shellish);
        if let Some(error) = &profile.argument_error {
            return Ok(error_output(format!("security scan refused by the shared profile: {error}")));
        }
        match &profile.effective_egress {
            EgressDecision::DenyAll => {
                return Ok(error_output(
                    "security scan pointless — the user sandbox policy grants no network to the engagement targets",
                ));
            }
            EgressDecision::AllowList(hosts) if hosts.is_empty() => {
                return Ok(error_output(
                    "security scan pointless — the egress intersection is empty; the engagement targets survive neither user policy nor scope",
                ));
            }
            _ => {}
        }

        // kern argv: no workspace mount at all, the install tree read-only,
        // the scanner argv directly after `--` — no shell layer anywhere.
        let Some(install_dir) = binary.parent().map(|p| p.to_path_buf()) else {
            return Ok(error_output("security scan unavailable — cannot resolve the nuclei install directory"));
        };
        let Some(install_wsl) = crate::shell::host_path_to_wsl(&install_dir) else {
            return Ok(error_output(format!(
                "security scan unavailable — cannot map {} into the WSL filesystem",
                install_dir.display()
            )));
        };
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let name = format!("opaline-scan-{}-{nanos}", std::process::id());
        let mut kern_argv = vec![
            "box".to_string(),
            name,
            "--image".to_string(),
            "alpine".to_string(),
            "--pull".to_string(),
            // The default image only — the scanner never needs a custom one,
            // and custom pulls are an egress channel (O3-13 invariant).
            "missing".to_string(),
            "-v".to_string(),
            format!("{install_wsl}:/opt/nuclei:ro"),
        ];
        match &profile.effective_egress {
            EgressDecision::AllowList(hosts) => {
                kern_argv.push("--egress-allow".to_string());
                kern_argv.push(hosts.join(","));
            }
            EgressDecision::DenyAll => {
                kern_argv.push("--net".to_string());
                kern_argv.push("none".to_string());
            }
            EgressDecision::Unrestricted | EgressDecision::NotApplicable => {}
        }
        kern_argv.push("--".to_string());
        kern_argv.extend(scan_argv.iter().cloned());

        // Execute with a hard outer deadline: scan timeout plus the box's
        // startup slack. Output capture is bounded by the same cap the
        // shell uses — the raw stream also lands in evidence wholesale.
        let outer = Duration::from_secs(timeout_secs as u64 + 120);
        let mut cmd = tokio::process::Command::new(kern);
        cmd.args(&kern_argv);
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        let spawned = cmd.spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return Ok(error_output(format!("security scan failed to launch kern: {e}"))),
        };
        let run = tokio::time::timeout(outer, child.wait_with_output()).await;
        let output = match run {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return Ok(error_output(format!("security scan execution error: {e}"))),
            Err(_) => {
                return Ok(error_output(format!(
                    "security scan exceeded the outer deadline of {}s — the box is ephemeral, kern reaps it",
                    outer.as_secs()
                )));
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let (findings, malformed) = parse_nuclei_jsonl(&stdout);

        // Evidence landing: raw stream + parsed findings + scan metadata,
        // project-local and compact. This is the integration point the
        // O5-06 findings machinery consumes when it lands.
        let run_id = format!("scan-{}-{}", std::process::id(), nanos);
        let evidence_dir = ctx.cwd.join(".opaline").join("sec-scan").join(&run_id);
        let mut evidence_note = String::new();
        if let Err(e) = std::fs::create_dir_all(&evidence_dir) {
            evidence_note = format!(" (evidence directory failed: {e})");
        } else {
            let _ = std::fs::write(evidence_dir.join("nuclei-raw.jsonl"), stdout.as_bytes());
            let _ = std::fs::write(
                evidence_dir.join("findings.json"),
                serde_json::to_string_pretty(&findings).unwrap_or_default(),
            );
            let _ = std::fs::write(
                evidence_dir.join("scan-meta.json"),
                serde_json::to_string_pretty(&json!({
                    "scope_id": scope.scope_id,
                    "targets": scan_targets,
                    "exit_code": output.status.code(),
                    "stderr_tail": stderr.chars().take(2000).collect::<String>(),
                    "malformed_lines": malformed.len(),
                }))
                .unwrap_or_default(),
            );
        }

        // Compact summary for the model — never the raw JSONL firehose.
        let mut by_severity: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for f in &findings {
            let sev = f
                .severity
                .clone()
                .or_else(|| f.info.as_ref().and_then(|i| i.severity.clone()))
                .unwrap_or_else(|| "unknown".to_string());
            *by_severity.entry(sev).or_default() += 1;
        }
        let mut summary = format!(
            "security scan complete — scope '{}' over {} target(s): {} finding(s)",
            scope.scope_id,
            scan_targets.len(),
            findings.len()
        );
        if !by_severity.is_empty() {
            let parts: Vec<String> = by_severity.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            summary.push_str(&format!(" ({})", parts.join(", ")));
        }
        if !malformed.is_empty() {
            summary.push_str(&format!("; {} malformed output line(s) — the scan output was not fully honest", malformed.len()));
        }
        if !output.status.success() {
            summary.push_str(&format!("; scanner exit {:?} — treat results as partial", output.status.code()));
            let tail: String = stderr.chars().take(400).collect();
            if !tail.trim().is_empty() {
                summary.push_str(&format!("; stderr: {tail}"));
            }
        }
        summary.push_str(&format!("\nevidence: {}{}", evidence_dir.display(), evidence_note));
        for f in findings.iter().take(8) {
            summary.push_str(&format!(
                "\n- [{}] {} — {}",
                f.severity.clone().or_else(|| f.info.as_ref().and_then(|i| i.severity.clone())).unwrap_or_else(|| "?".into()),
                f.template_id,
                if f.matched_at.is_empty() { &f.host } else { &f.matched_at }
            ));
        }
        if findings.len() > 8 {
            summary.push_str(&format!("\n… and {} more — see findings.json", findings.len() - 8));
        }
        Ok(cap_output(summary, 8000, "security_scan", ctx, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrowing_targets_canonicalize_before_scope_comparison() {
        let target = canonicalize_scan_target("http://Lab.Example.com./path?q=1").unwrap();
        assert!(matches!(target, EgressTarget::Domain(ref d) if d == "lab.example.com"));
        let target = canonicalize_scan_target("user@10.0.0.5:8080").unwrap();
        assert!(matches!(target, EgressTarget::Network(_)));
        assert!(canonicalize_scan_target("-headless").is_err(), "flag-shaped targets never parse");
    }

    #[test]
    fn the_schema_has_no_freeform_args_surface() {
        let tool = SecurityScan;
        let spec = tool.spec();
        let props = spec.parameters["properties"].as_object().unwrap();
        assert!(props.contains_key("scope_id"));
        // The mediated-argv invariant in schema form: there is no way to
        // pass raw nuclei flags through the tool interface.
        for key in props.keys() {
            assert!(!key.contains("args") && !key.contains("flags"), "freeform surface crept in: {key}");
        }
    }
}
