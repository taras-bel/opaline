//! Activation records — the machine-checkable half of the contract design.
//! Distinct from analytics, deliberately: activation is a property of THIS
//! conversation in THIS workspace, while analytics is long-term telemetry.

use std::fs;
use std::path::{Path, PathBuf};

/// The activation record lives in the workspace's own `.opaline/` — a
/// worktree-local fact, not project knowledge — because activation is a
/// property of THIS conversation, not of the project.
///
/// O7-05: keyed BY SESSION. The single shared `active-skills.json` meant
/// every skill ever activated in the workspace punished every future
/// session with its unmet requires forever, and parallel sessions raced
/// one read-modify-write file. Per-session files make both impossible:
/// the contract checks exactly what THIS session promised, and concurrent
/// sessions never share a write target. The legacy shared file is
/// deliberately NOT read — its contents were precisely the pollution.
pub fn activation_file(workspace: &Path, session_id: &str) -> PathBuf {
    // session ids are filename-shaped in practice; sanitize defensively
    // anyway because the id is about to become a path component.
    let safe: String = session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    workspace.join(".opaline").join(format!("active-skills-{safe}.json"))
}

pub fn record_activation(workspace: &Path, session_id: &str, slug: &str) {
    // The mutex+atomic discipline stands even though per-session files
    // removed the cross-session race: two runtimes in ONE process could
    // still drive the same resumed session.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_stale_activation_files(workspace);
    let file = activation_file(workspace, session_id);
    let mut slugs: Vec<String> = fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if !slugs.iter().any(|s| s == slug) {
        slugs.push(slug.to_string());
    }
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&slugs) {
        let tmp = file.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            // rename-over is atomic on both NTFS and POSIX for same-dir
            // pairs; a failure leaves the OLD file whole, never a hole.
            let _ = fs::rename(&tmp, &file);
        }
    }
}

pub fn activated_slugs(workspace: &Path, session_id: &str) -> Vec<String> {
    fs::read_to_string(activation_file(workspace, session_id))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Session-keyed records are tiny but accumulate forever without care.
/// Lazy bounded hygiene: every write prunes siblings older than 7 days.
/// A session resumed after that long loses its activation memory — an
/// accepted, documented edge: the alternative is an unbounded directory.
fn prune_stale_activation_files(workspace: &Path) {
    const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
    prune_activation_files_older_than(workspace, MAX_AGE)
}

/// Inner, age-parameterized so tests can exercise the scan/name/delete
/// machinery with a zero threshold instead of backdating mtimes.
fn prune_activation_files_older_than(workspace: &Path, max_age: std::time::Duration) {
    let dir = workspace.join(".opaline");
    let Ok(entries) = fs::read_dir(&dir) else { return };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let activation = name.starts_with("active-skills-");
        let confronted = name.starts_with("contract-confronted-");
        if !(activation || confronted) || !name.ends_with(".json") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(mtime) = meta.modified() else { continue };
        if now.duration_since(mtime).is_ok_and(|age| age > max_age) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The confrontation record — the loop-guard half of contract enforcement.
/// One confrontation per unique missing-report per session, durable across
/// restarts: without this the turn that ENDS the confrontation would
/// re-trigger enforcement of the same unmet state forever — a machine
/// nagging, not enforcing. The report TEXT itself is stored, not a hash:
/// reports are a handful of lines, and exact-string comparison is immune
/// to the hasher-rotation edge where an app update would silently re-arm
/// every confrontation.
fn confrontation_file(workspace: &Path, session_id: &str) -> PathBuf {
    let safe: String = session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    workspace.join(".opaline").join(format!("contract-confronted-{safe}.json"))
}

pub fn confronted_reports(workspace: &Path, session_id: &str) -> Vec<String> {
    fs::read_to_string(confrontation_file(workspace, session_id))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Returns true when this exact report was already confronted — the caller
/// must NOT confront again. Recording happens ONLY after the confrontation
/// is actually delivered: a confrontation that never reached the session
/// (dead driver, failed send) is no confrontation at all, and pretending
/// otherwise is how contracts die silently.
pub fn confrontation_already_sent(workspace: &Path, session_id: &str, report: &str) -> bool {
    confronted_reports(workspace, session_id).iter().any(|r| r == report)
}

pub fn record_confronted_report(workspace: &Path, session_id: &str, report: &str) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_stale_activation_files(workspace);
    let file = confrontation_file(workspace, session_id);
    let mut reports: Vec<String> = fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if !reports.iter().any(|r| r == report) {
        reports.push(report.to_string());
    }
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&reports) {
        let tmp = file.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &file);
        }
    }
}

/// Contract check: which mandatory outputs are MISSING in the workspace.
///
/// O7-05: entries come in two honest shapes. A literal relative path is a
/// file or directory the skill promised to produce — plain existence. A
/// pattern with glob metacharacters (`src/**/*.rs`, `docs/*.md`) is satisfied
/// by at least one matching path under the workspace — before this, glob
/// entries were checked with literal `exists()` and could NEVER be satisfied,
/// so a skill declaring them was punished by the contract loop forever.
///
/// Patterns are confined to the workspace lexically: absolute paths of any
/// dialect and `..` segments make the entry unsatisfiable-by-construction —
/// it counts as missing forever, because verifying files OUTSIDE the
/// workspace is not the skill's business and the confrontation turn should
/// surface the nonsense rather than silently pass it.
pub fn missing_requires(workspace: &Path, requires: &[String]) -> Vec<String> {
    fn is_glob(entry: &str) -> bool {
        entry.bytes().any(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'{' | b'}'))
    }
    /// Lexical containment, cross-platform by construction: a skill written
    /// on one OS is read on another, so the check cannot rely on the host
    /// dialect alone (the vault path-validator lesson, O7-01).
    fn escapes_root(entry: &str) -> bool {
        let e = entry.replace('\\', "/");
        if e.starts_with('/') || e.starts_with("//") {
            return true; // unix absolute / UNC
        }
        let bytes = e.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return true; // windows drive absolute, both slash dialects
        }
        e.split('/').any(|seg| seg == "..")
    }

    let mut missing = Vec::new();
    let mut glob_entries: Vec<&String> = Vec::new();
    for entry in requires {
        if escapes_root(entry) {
            missing.push(entry.clone());
        } else if is_glob(entry) {
            glob_entries.push(entry);
        } else if !workspace.join(entry).exists() {
            missing.push(entry.clone());
        }
    }

    if !glob_entries.is_empty() {
        // Compile every pattern's matcher ONCE — recompiling per walked
        // file would be quadratic nonsense — then a single walk answers
        // all of them. `ignore` respects .gitignore: `src/**/*.rs` must
        // not be satisfied by target/ noise, and the walk does not pay
        // for the build tree. require_git(false): the noise filter must not
        // silently vanish in workspaces that are not git repositories.
        // Hidden files stay visible because a
        // required `.config/...` output is legitimate.
        let mut matchers: Vec<(&String, globset::GlobMatcher)> = Vec::new();
        for entry in &glob_entries {
            match globset::Glob::new(entry) {
                Ok(g) => matchers.push((entry, g.compile_matcher())),
                Err(_) => missing.push((*entry).clone()), // unparseable: unsatisfiable — surface it, never silently pass
            }
        }
        if !matchers.is_empty() {
            let mut matched = vec![false; matchers.len()];
            for result in ignore::WalkBuilder::new(workspace).hidden(false).require_git(false).build() {
                let Ok(entry) = result else { continue };
                if entry.file_type().is_some_and(|t| t.is_dir()) {
                    continue;
                }
                let Ok(rel) = entry.path().strip_prefix(workspace) else { continue };
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                for (i, (_, m)) in matchers.iter().enumerate() {
                    if !matched[i] && m.is_match(rel_str.as_str()) {
                        matched[i] = true;
                    }
                }
                if matched.iter().all(|m| *m) {
                    break; // everything satisfied — stop paying for the walk
                }
            }
            for (i, (pat, _)) in matchers.iter().enumerate() {
                if !matched[i] {
                    missing.push((*pat).clone());
                }
            }
        }
    }
    missing
}

// O7-05 pins: glob-shaped requires are satisfiable, escaping ones are not.
#[cfg(test)]
mod tests {
    use super::*;

    fn ws_with(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for f in files {
            let p = dir.path().join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        dir
    }

    #[test]
    fn literal_paths_keep_existence_semantics() {
        let ws = ws_with(&["docs/guide.md"]);
        let missing = missing_requires(ws.path(), &["docs/guide.md".into(), "docs/missing.md".into()]);
        assert_eq!(missing, vec!["docs/missing.md"], "literal behavior unchanged");
    }

    #[test]
    fn glob_pattern_is_satisfied_by_one_match() {
        let ws = ws_with(&["src/main.rs", "src/lib.rs"]);
        // before the fix this entry could NEVER be satisfied — the literal
        // path `src/**/*.rs` does not exist as a file
        let missing = missing_requires(ws.path(), &["src/**/*.rs".into()]);
        assert!(missing.is_empty(), "glob satisfied by any match: {missing:?}");
    }

    #[test]
    fn glob_pattern_with_no_match_is_missing() {
        let ws = ws_with(&["src/main.rs"]);
        let missing = missing_requires(ws.path(), &["docs/**/*.md".into()]);
        assert_eq!(missing, vec!["docs/**/*.md"]);
    }

    #[test]
    fn gitignored_noise_does_not_satisfy_the_pattern() {
        // the walker respects .gitignore — a build artifact must not
        // masquerade as the skill's promised output
        let ws = ws_with(&[".gitignore", "target/debug/out.rs"]);
        std::fs::write(ws.path().join(".gitignore"), b"target/").unwrap();
        let missing = missing_requires(ws.path(), &["**/*.rs".into()]);
        assert_eq!(missing, vec!["**/*.rs"], "gitignored target/ must not satisfy: {missing:?}");
    }

    #[test]
    fn escaping_patterns_are_never_satisfiable() {
        let ws = ws_with(&["src/a.rs"]);
        for evil in ["../outside.rs", "..\\outside.rs", "/etc/passwd", "C:/win/x.rs", "c:\\win\\x.rs", "//unc/share"] {
            let missing = missing_requires(ws.path(), &[evil.to_string()]);
            assert_eq!(missing, vec![evil], "escaping entry counts as missing forever: {evil}");
        }
        // and the dotdot inside a glob is caught too
        let missing = missing_requires(ws.path(), &["src/../**/*.rs".into()]);
        assert_eq!(missing, vec!["src/../**/*.rs"]);
    }

    #[test]
    fn unparseable_glob_is_missing_not_a_pass() {
        let ws = ws_with(&["src/a.rs"]);
        let missing = missing_requires(ws.path(), &["src/[.rs".into()]);
        assert_eq!(missing, vec!["src/[.rs"], "a broken pattern surfaces instead of silently passing");
    }
}

#[cfg(test)]
mod per_session_tests {
    use super::*;

    #[test]
    fn sessions_do_not_pollute_each_others_contracts() {
        // the core O7-05 semantic: what one session promised is never
        // enforced against another session in the same workspace
        let ws = tempfile::tempdir().unwrap();
        record_activation(ws.path(), "session-a", "alpha");
        record_activation(ws.path(), "session-b", "beta");
        assert_eq!(activated_slugs(ws.path(), "session-a"), vec!["alpha"]);
        assert_eq!(activated_slugs(ws.path(), "session-b"), vec!["beta"]);
        assert!(activated_slugs(ws.path(), "session-never-ran").is_empty());
    }

    #[test]
    fn same_session_accumulates_across_activations() {
        let ws = tempfile::tempdir().unwrap();
        record_activation(ws.path(), "s", "alpha");
        record_activation(ws.path(), "s", "beta");
        record_activation(ws.path(), "s", "alpha"); // dedup
        assert_eq!(activated_slugs(ws.path(), "s"), vec!["alpha", "beta"]);
    }

    #[test]
    fn session_id_is_sanitized_into_the_filename() {
        let ws = tempfile::tempdir().unwrap();
        record_activation(ws.path(), "evil/../session", "alpha");
        // no traversal: the file is inside .opaline with a sanitized name
        let names: Vec<String> = std::fs::read_dir(ws.path().join(".opaline"))
            .unwrap().flatten()
            .map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("active-skills-") && !names[0].contains(".."),
            "sanitized: {names:?}");
        // and it reads back through the same key
        assert_eq!(activated_slugs(ws.path(), "evil/../session"), vec!["alpha"]);
    }

    #[test]
    fn stale_records_are_pruned_on_write() {
        // zero threshold: every sibling is stale — exercises the scan,
        // the active-skills-* name gate and the deletion honestly,
        // without backdating mtimes through an extra dependency
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join(".opaline");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("active-skills-ancient.json"), "[\"old\"]").unwrap();
        std::fs::write(dir.join("unrelated-state.json"), "{}").unwrap();
        prune_activation_files_older_than(ws.path(), std::time::Duration::ZERO);
        assert!(!dir.join("active-skills-ancient.json").exists(), "stale activation record pruned");
        assert!(dir.join("unrelated-state.json").exists(), "non-activation files untouched");
    }
}

#[cfg(test)]
mod confrontation_tests {
    use super::*;

    #[test]
    fn a_confronted_report_is_not_confronted_twice() {
        let ws = tempfile::tempdir().unwrap();
        assert!(!confrontation_already_sent(ws.path(), "s", "report-a"));
        record_confronted_report(ws.path(), "s", "report-a");
        assert!(confrontation_already_sent(ws.path(), "s", "report-a"),
            "THE loop guard: the confrontation turn's own end must not re-fire");
        // a CHANGED report is new information, not nagging — it re-arms.
        assert!(!confrontation_already_sent(ws.path(), "s", "report-a-plus-new-missing"));
    }

    #[test]
    fn recording_is_idempotent_and_atomic() {
        let ws = tempfile::tempdir().unwrap();
        record_confronted_report(ws.path(), "s", "r1");
        record_confronted_report(ws.path(), "s", "r1");
        record_confronted_report(ws.path(), "s", "r2");
        let reports = confronted_reports(ws.path(), "s");
        assert_eq!(reports, vec!["r1".to_string(), "r2".to_string()], "no duplicates");
        let entries: Vec<String> = fs::read_dir(ws.path().join(".opaline")).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        assert!(!entries.iter().any(|e| e.ends_with(".tmp")), "no torn-write residue: {entries:?}");
    }

    #[test]
    fn confrontation_records_are_per_session() {
        let ws = tempfile::tempdir().unwrap();
        record_confronted_report(ws.path(), "session-a", "r1");
        assert!(confrontation_already_sent(ws.path(), "session-a", "r1"));
        assert!(!confrontation_already_sent(ws.path(), "session-b", "r1"),
            "another session's enforcement is its own business");
    }

    #[test]
    fn session_id_sanitization_cannot_escape_the_directory() {
        let ws = tempfile::tempdir().unwrap();
        record_confronted_report(ws.path(), "evil/../session", "r1");
        assert!(confrontation_already_sent(ws.path(), "evil/../session", "r1"));
        // traversal is impossible by construction: the separators became
        // underscores, so exactly ONE file exists and it lives INSIDE
        // .opaline — nothing materialized at the workspace root or beyond.
        let inside: Vec<String> = fs::read_dir(ws.path().join(".opaline")).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        assert_eq!(inside.iter().filter(|n| n.starts_with("contract-confronted-")).count(), 1,
            "one record, inside: {inside:?}");
        assert!(!ws.path().join("contract-confronted-evil").exists(),
            "nothing escaped toward the workspace root");
    }

    #[test]
    fn stale_confrontation_records_prune_with_activation_records() {
        let ws = tempfile::tempdir().unwrap();
        record_confronted_report(ws.path(), "old-session", "r1");
        let file = ws.path().join(".opaline").join("contract-confronted-old-session.json");
        assert!(file.exists());
        prune_activation_files_older_than(ws.path(), std::time::Duration::ZERO);
        assert!(!file.exists(), "confrontation records share the bounded hygiene");
    }
}
