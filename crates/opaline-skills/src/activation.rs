//! Activation records — the machine-checkable half of the contract design.
//! Distinct from analytics, deliberately: activation is a property of THIS
//! conversation in THIS workspace, while analytics is long-term telemetry.

use std::fs;
use std::path::{Path, PathBuf};

/// The activation record lives in the workspace's own `.opaline/` — a
/// worktree-local fact, not project knowledge — because activation is a
/// property of THIS conversation, not of the project.
pub fn activation_file(workspace: &Path) -> PathBuf {
    workspace.join(".opaline").join("active-skills.json")
}

pub fn record_activation(workspace: &Path, slug: &str) {
    // O7-05: the read-modify-write used to race unlocked — two parallel
    // sessions in one workspace interleaved into lost updates, and the
    // contract record then lied about what fired. The process-wide mutex
    // covers in-process parallelism (the case that actually happens:
    // sessions share one runtime), and tmp+rename makes the file itself
    // atomic — a reader never sees a half-written slug list even if a
    // crash lands mid-write. Cross-PROCESS writers can still race the
    // read-modify-write window; the honest per-session redesign (record
    // in runtime state, file derived) is documented remaining work in
    // the execution plan, and the atomic write is its prerequisite
    // either way.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let file = activation_file(workspace);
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

pub fn activated_slugs(workspace: &Path) -> Vec<String> {
    fs::read_to_string(activation_file(workspace))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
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
