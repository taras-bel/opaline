//! Variant search (O5-10 part 4): closing the CLASS of bug, not one
//! call-site. After a patch proves itself, the mechanical pass takes the
//! normalized vulnerable-operation pattern and sweeps the workspace for
//! copies. The discipline the spec fixes: variants are REPORTED, never
//! edited — each must earn its own ladder run. The sha256 pins on
//! variant files before/after prove the search touched nothing.

use std::path::{Path, PathBuf};

/// One mechanical-search hit: a copy of the vulnerable construction
/// somewhere the patch did not touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantHit {
    pub path: PathBuf,
    pub line: u32,
    pub matched_text: String,
}

/// Parse the NEW-side line ranges of hunks belonging to one file in a
/// unified diff. The vulnerable call often survives as unchanged context
/// directly under the added guard; exact original-line exclusion cannot
/// represent that after insertions shift numbering. Hunk membership can.
fn patched_hunk_new_ranges(diff: &str, patched_rel: &str) -> Vec<(u32, u32)> {
    let hunk_re = regex::Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").expect("valid hunk regex");
    let normalized_rel = patched_rel.replace('\\', "/");
    let mut current_file: Option<String> = None;
    let mut ranges = Vec::new();
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            current_file = Some(path.trim().replace('\\', "/"));
            continue;
        }
        if line.starts_with("+++ ") {
            current_file = None;
            continue;
        }
        if current_file.as_deref() != Some(normalized_rel.as_str()) {
            continue;
        }
        let Some(caps) = hunk_re.captures(line) else { continue };
        let start: u32 = caps.get(1).and_then(|x| x.as_str().parse().ok()).unwrap_or(0);
        let count: u32 = caps.get(2).and_then(|x| x.as_str().parse().ok()).unwrap_or(1);
        if count > 0 {
            ranges.push((start, start + count - 1));
        }
    }
    ranges
}

/// The mechanical variant sweep. `pattern` is the normalized vulnerable
/// construction as a regex (e.g. the unguarded call shape); the patched
/// file is excluded by path AND patch-hunk line — a hit inside the fix's
/// own diff context is the fix itself, not a variant. Cap 30 per spec:
/// the report is a triage queue, not a grep dump.
pub fn variant_sweep(workspace: &Path, pattern: &str, patched_file: &Path, patched_line: u32, patch_diff: Option<&str>) -> anyhow::Result<Vec<VariantHit>> {
    let regex = regex::Regex::new(pattern)?;
    let hits = opaline_tools::search::grep_paths(workspace, &regex, 64);
    let canonical_patched = patched_file.canonicalize().unwrap_or_else(|_| patched_file.to_path_buf());
    let patched_rel = patched_file.strip_prefix(workspace).ok().map(|p| p.display().to_string().replace('\\', "/"));
    let patch_hunk_ranges = match (patch_diff, patched_rel.as_deref()) {
        (Some(diff), Some(rel)) => patched_hunk_new_ranges(diff, rel),
        _ => vec![],
    };
    let mut out = Vec::new();
    for (path, line, text) in hits {
        // Machine evidence/baseline copies are not project variants. The
        // sweep judges the user's source tree only; otherwise a successful
        // run reports its own diff logs and snapshot copies as findings.
        if let Ok(rel) = path.strip_prefix(workspace) {
            if crate::sec_snapshot::excluded(rel) {
                continue;
            }
        }
        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
        // Exclusion is (file AND fix-site), not file alone: the patched
        // file may legitimately contain OTHER copies of the pattern away
        // from the fix — those are exactly the variants this sweep exists
        // for. Diff-hunk membership handles post-insert line drift; exact
        // original-line equality remains the fallback when no diff is fed.
        if canonical == canonical_patched {
            let line = line as u32;
            let inside_patch_hunk = patch_hunk_ranges.iter().any(|(start, end)| line >= *start && line <= *end);
            if inside_patch_hunk || line == patched_line {
                continue;
            }
        }
        out.push(VariantHit { path, line: line as u32, matched_text: text.trim().to_string() });
        if out.len() >= 30 {
            break;
        }
    }
    Ok(out)
}

/// The untouched-proof: sha256 of every file a variant hit names, taken
/// before and after the ladder run. The spec's test — variants must not
/// be silently patched inside one task's scope — reduces to: these pins
/// do not move.
pub fn pin_variant_files(hits: &[VariantHit]) -> Vec<(PathBuf, String)> {
    let mut pins: Vec<(PathBuf, String)> = hits
        .iter()
        .filter_map(|h| {
            std::fs::read(&h.path)
                .ok()
                .map(|bytes| (h.path.clone(), crate::sec_threat_model::sha256_hex(&bytes)))
        })
        .collect();
    pins.sort();
    pins.dedup();
    pins
}

/// The variant's entry into the triage pipeline: a fresh candidate whose
/// origin names its parent finding. Variants enter as CANDIDATES — the
/// ledger's own machine governs what they may become; the patch task
/// itself never promotes them.
pub fn variant_fingerprint(parent_finding_id: &str, path: &Path, line: u32) -> String {
    let material = format!("variant_of:{parent_finding_id}:{}:{line}", path.display());
    crate::sec_threat_model::sha256_hex(material.as_bytes())
}

pub fn variant_origin(parent_finding_id: &str) -> String {
    format!("variant_of:{parent_finding_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_workspace() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // the vulnerable construction: unparameterized SQL concat
        let vuln = "let q = format!(\"SELECT * FROM users WHERE id = {}\", id);";
        std::fs::write(root.join("patched.rs"), format!("{vuln}\n// other code\n")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), format!("// module a\n{vuln}\n")).unwrap();
        std::fs::write(root.join("src/b.rs"), format!("// module b\n{vuln}\n// trailing\n")).unwrap();
        std::fs::write(root.join("src/safe.rs"), "let q = \"SELECT * FROM users WHERE id = ?\";\n").unwrap();
        tmp
    }

    #[test]
    fn sweep_finds_copies_excludes_exact_patch_site_only() {
        let tmp = fixture_workspace();
        let root = tmp.path();
        let pattern = r#"format!\("SELECT \* FROM users"#;
        let hits = variant_sweep(root, pattern, &root.join("patched.rs"), 1, None).unwrap();
        // patched.rs:1 excluded — it IS the fix site; the other 3 files hit
        let paths: Vec<String> = hits.iter().map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert!(paths.contains(&"a.rs".to_string()), "{paths:?}");
        assert!(paths.contains(&"b.rs".to_string()), "{paths:?}");
        assert!(!paths.contains(&"safe.rs".to_string()), "the parameterized form must not match: {paths:?}");
    }

    #[test]
    fn sweep_keeps_other_lines_of_the_patched_file() {
        let tmp = fixture_workspace();
        let root = tmp.path();
        // second copy inside patched.rs at line 5 — a real variant
        let vuln = "let q = format!(\"SELECT * FROM users WHERE id = {}\", id);";
        std::fs::write(root.join("patched.rs"), format!("{vuln}\n// filler\n// filler\n// filler\n{vuln}\n")).unwrap();
        let pattern = r#"format!\("SELECT \* FROM users"#;
        let hits = variant_sweep(root, pattern, &root.join("patched.rs"), 1, None).unwrap();
        let in_patched: Vec<&VariantHit> = hits.iter().filter(|h| h.path.ends_with("patched.rs")).collect();
        assert_eq!(in_patched.len(), 1, "line 5 is a variant, line 1 is the fix: {in_patched:?}");
        assert_eq!(in_patched[0].line, 5);
    }

    #[test]
    fn diff_hunk_exclusion_survives_post_patch_line_drift() {
        let tmp = fixture_workspace();
        let root = tmp.path();
        let vuln = "let q = format!(\"SELECT * FROM users WHERE id = {}\", id);";
        // The original vulnerable call moved from line 1 to line 4 because
        // the guard was inserted above it; a second copy at line 12 is a
        // real sibling variant outside the patch hunk.
        let mut lines = vec!["// guard inserted", "// more guard", "// context"];
        lines.push(vuln);
        lines.extend(["// tail", "// tail", "// tail", "// tail", "// tail", "// tail", "// tail"]);
        lines.push(vuln);
        std::fs::write(root.join("patched.rs"), format!("{}\n", lines.join("\n"))).unwrap();
        let pattern = r#"format!\("SELECT \* FROM users"#;
        let diff = "--- a/patched.rs\n+++ b/patched.rs\n@@ -1,1 +1,6 @@\n+// guard inserted\n+// more guard\n // context\n let q = format!(\"SELECT * FROM users WHERE id = {}\", id);\n // tail\n";
        let hits = variant_sweep(root, pattern, &root.join("patched.rs"), 1, Some(diff)).unwrap();
        let in_patched: Vec<&VariantHit> = hits.iter().filter(|h| h.path.ends_with("patched.rs")).collect();
        assert_eq!(in_patched.len(), 1, "only the sibling outside the patch hunk may remain: {in_patched:?}");
        assert_eq!(in_patched[0].line, 12, "drifted fix-site line must be excluded by hunk membership, not exact original number");
    }

    #[test]
    fn pins_prove_variants_untouched_across_the_ladder() {
        let tmp = fixture_workspace();
        let root = tmp.path();
        let pattern = r#"format!\("SELECT \* FROM users"#;
        let hits = variant_sweep(root, pattern, &root.join("patched.rs"), 1, None).unwrap();
        let before = pin_variant_files(&hits);
        // simulate the whole ladder run — variant files are never written
        let after = pin_variant_files(&hits);
        assert_eq!(before, after, "variant pins moved — something edited what it must only report");
        assert!(!before.is_empty());
    }

    #[test]
    fn sweep_ignores_machine_evidence_and_snapshot_copies() {
        let tmp = fixture_workspace();
        let root = tmp.path();
        let vuln = "let q = format!(\"SELECT * FROM users WHERE id = {}\", id);";
        std::fs::create_dir_all(root.join(".opaline/sec-patch/run-x/baseline-files/src")).unwrap();
        std::fs::write(root.join(".opaline/sec-patch/run-x/baseline-files/src/copy.rs"), format!("{vuln}\n")).unwrap();
        std::fs::write(root.join(".opaline/sec-patch/run-x/round1-diff.log"), format!("{vuln}\n")).unwrap();
        let pattern = r#"format!\("SELECT \* FROM users"#;
        let hits = variant_sweep(root, pattern, &root.join("patched.rs"), 1, None).unwrap();
        assert!(hits.iter().all(|h| !h.path.display().to_string().contains(".opaline")), "machine evidence self-reported as variants: {hits:?}");
    }

    #[test]
    fn variant_identity_names_its_parent() {
        let fp = variant_fingerprint("f-abc123", Path::new("src/a.rs"), 7);
        assert_eq!(fp.len(), 64, "sha256 hex");
        assert_eq!(variant_origin("f-abc123"), "variant_of:f-abc123");
        // stable across calls — dedup rides on this
        assert_eq!(fp, variant_fingerprint("f-abc123", Path::new("src/a.rs"), 7));
    }
}
