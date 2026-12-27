//! Threat-model artifact loading (O5-09 part 1): discovery, hashing,
//! and the fp_rules file. The verdicts of a triage run are only
//! reproducible when the exact trust document they were judged against
//! is pinned — every run records the SHA-256 of the threat model it
//! read, and a missing model is a loud fact in the report, never a
//! silent assumption of "everything is attacker-controlled".

use std::path::{Path, PathBuf};

/// Where the threat model was found, its raw text, and the pins.
#[derive(Debug, Clone)]
pub struct ThreatModelArtifact {
    pub path: PathBuf,
    pub text: String,
    pub sha256: String,
    /// True for the owner-reviewed `THREAT_MODEL.md`; false for the
    /// `.draft.md` the skill wrote — verdicts against a draft must say
    /// so, because the owner never confirmed the trust boundaries.
    pub owner_reviewed: bool,
}

/// Discovery order per spec: `docs/THREAT_MODEL.md` wins when present
/// (it is the committable, reviewable location); the machine-local
/// `.opaline/security/THREAT_MODEL.md` is the fallback. Drafts are
/// found in the same locations with the `.draft.md` suffix and are
/// clearly marked unreviewed.
pub fn load_threat_model(workspace: &Path) -> Option<ThreatModelArtifact> {
    let candidates = [
        (workspace.join("docs").join("THREAT_MODEL.md"), true),
        (workspace.join(".opaline").join("security").join("THREAT_MODEL.md"), true),
        (workspace.join("docs").join("THREAT_MODEL.draft.md"), false),
        (workspace.join(".opaline").join("security").join("THREAT_MODEL.draft.md"), false),
    ];
    for (path, reviewed) in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            // symlinked trust documents are a confinement question, same
            // as profiles: an attacker with write access elsewhere must
            // not reshape what the triage trusts.
            if path.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                continue;
            }
            return Some(ThreatModelArtifact {
                sha256: sha256_hex(text.as_bytes()),
                path,
                text,
                owner_reviewed: reviewed,
            });
        }
    }
    None
}

/// Extract the trust-relevant section for verifier prompts. The verifier
/// does not need the whole document — it needs "what is explicitly
/// trusted" so it can spot threat-model conflicts. We pass the document
/// section under the conventional heading if present, else the whole
/// text bounded — missing structure must not silently drop trust facts.
pub fn trust_section(text: &str, max_chars: usize) -> String {
    let lower = text.to_lowercase();
    for heading in ["## explicitly trusted", "## доверенные входы", "## explicitly trusted inputs", "## trusted inputs"] {
        if let Some(start) = lower.find(heading) {
            let after = &text[start..];
            // section ends at the next same-level heading
            let end = after[heading.len()..]
                .find("\n## ")
                .map(|i| i + heading.len())
                .unwrap_or(after.len());
            return after[..end].chars().take(max_chars).collect();
        }
    }
    text.chars().take(max_chars).collect()
}

/// fp_rules: the owner's exclusion rules, one per line with an `id:` so
/// the report can name which rule fired. Missing file is not an error —
/// most projects have no exclusions; the verifier prompt simply omits
/// the section.
pub fn load_fp_rules(workspace: &Path, custom_path: Option<&Path>) -> Option<String> {
    let path = custom_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| workspace.join(".opaline").join("security").join("fp-rules.txt"));
    if path.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        return None; // same confinement reasoning as the threat model
    }
    std::fs::read_to_string(path).ok().filter(|s| !s.trim().is_empty())
}

/// SHA-256 hex — small local helper so the triage does not pull a
/// hashing dependency shape decision into every call site.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docs_location_wins_over_machine_local() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
        std::fs::create_dir_all(tmp.path().join(".opaline/security")).unwrap();
        std::fs::write(tmp.path().join("docs/THREAT_MODEL.md"), "docs version").unwrap();
        std::fs::write(tmp.path().join(".opaline/security/THREAT_MODEL.md"), "opaline version").unwrap();
        let tm = load_threat_model(tmp.path()).unwrap();
        assert_eq!(tm.text, "docs version", "the reviewable location wins");
        assert!(tm.owner_reviewed);
        assert_eq!(tm.sha256.len(), 64, "sha256 hex is 64 chars");
    }

    #[test]
    fn drafts_load_but_are_marked_unreviewed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".opaline/security")).unwrap();
        std::fs::write(tmp.path().join(".opaline/security/THREAT_MODEL.draft.md"), "draft content").unwrap();
        let tm = load_threat_model(tmp.path()).unwrap();
        assert!(!tm.owner_reviewed, "a draft is not owner truth — the report must say so");
    }

    #[test]
    fn missing_model_is_none_not_empty_assumption() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_threat_model(tmp.path()).is_none(), "absence is explicit");
    }

    #[test]
    fn trust_section_extracts_the_heading_or_bounds_the_whole() {
        let doc = "# Threat model\n\nintro\n\n## Explicitly trusted inputs\n\nadmin config\n\n## Out of scope\n\nother\n";
        let section = trust_section(doc, 4096);
        assert!(section.contains("admin config"));
        assert!(!section.contains("Out of scope"), "the section boundary is the next heading");
        let unstructured = "no headings here at all";
        assert_eq!(trust_section(unstructured, 10), "no heading", "unstructured text is bounded, not dropped");
    }

    #[test]
    fn fp_rules_absent_is_none_present_is_text() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_fp_rules(tmp.path(), None).is_none());
        std::fs::create_dir_all(tmp.path().join(".opaline/security")).unwrap();
        std::fs::write(tmp.path().join(".opaline/security/fp-rules.txt"), "fp-1: migrations exempt\n").unwrap();
        assert_eq!(load_fp_rules(tmp.path(), None).as_deref(), Some("fp-1: migrations exempt\n"));
    }
}
