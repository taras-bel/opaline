//! Workspace snapshot and diff machinery for sec-patch (O5-10).
//!
//! `git diff HEAD` is not sufficient evidence even inside git: the new
//! fail-to-pass test is usually untracked, and outside git there is no diff
//! at all. The snapshot therefore copies UTF-8 source files and pins their
//! sha256 manifest BEFORE authoring/patching. The final diff is computed
//! against that snapshot, which also means user-dirty content already
//! present at baseline is not falsely attributed to the patch.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

const MAX_FILES: usize = 20_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// A pre-patch file manifest plus copies of the file contents. The copies
/// live inside the run evidence directory, so the diff remains auditable
/// after the working tree changes again.
#[derive(Clone)]
pub struct WorkspaceSnapshot {
    pub root: PathBuf,
    pub snapshot_dir: PathBuf,
    pub manifest: BTreeMap<PathBuf, String>,
    pub skipped: Vec<String>,
}

pub struct SnapshotDiff {
    pub unified_diff: String,
    pub changed_files: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

fn secret_material(path: &Path) -> bool {
    opaline_tools::framework::is_secret_path(path)
}

pub(crate) fn excluded(rel: &Path) -> bool {
    const EXCLUDED: [&str; 8] = [
        ".git",
        ".opaline",
        "target",
        "node_modules",
        ".pytest_cache",
        "__pycache__",
        ".venv",
        "venv",
    ];
    rel.components().any(|c| match c {
        Component::Normal(name) => EXCLUDED.iter().any(|x| name == *x),
        _ => false,
    })
}

fn discover(workspace: &Path) -> Vec<PathBuf> {
    opaline_tools::search::text_file_paths(workspace, MAX_FILES)
        .into_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(workspace).ok()?.to_path_buf();
            // Secret material is never evidence and never a patch input.
            // Omitting it from both manifests is safe because sec-patch
            // children are separately forbidden to write secret paths; a
            // hidden .env diff cannot be laundered through this omission.
            if excluded(&rel) || secret_material(&path) {
                None
            } else {
                Some((path, rel))
            }
        })
        .map(|(path, _)| path)
        .collect()
}

fn rel_of(workspace: &Path, path: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(workspace).ok()?.to_path_buf();
    if excluded(&rel) { None } else { Some(rel) }
}

/// Capture the pre-change source state. Binary/unreadable files are outside
/// the patch lane by construction; oversized files are skipped loudly in
/// `skipped` rather than silently absent from the manifest.
pub fn capture_workspace_snapshot(workspace: &Path, snapshot_dir: &Path) -> anyhow::Result<WorkspaceSnapshot> {
    std::fs::create_dir_all(snapshot_dir)?;
    let mut manifest = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut total = 0u64;
    for path in discover(workspace) {
        let Some(rel) = rel_of(workspace, &path) else { continue };
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if len > MAX_FILE_BYTES {
            skipped.push(format!("{} skipped: {len} bytes exceeds per-file snapshot cap", rel.display()));
            continue;
        }
        if total + len > MAX_TOTAL_BYTES {
            skipped.push(format!("{} skipped: snapshot total cap reached", rel.display()));
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                skipped.push(format!("{} skipped: read failed: {e}", rel.display()));
                continue;
            }
        };
        if std::str::from_utf8(&bytes).is_err() {
            skipped.push(format!("{} skipped: not utf-8 text", rel.display()));
            continue;
        }
        let sha = crate::sec_threat_model::sha256_hex(&bytes);
        let copy = snapshot_dir.join(&rel);
        if let Some(parent) = copy.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&copy, &bytes)?;
        manifest.insert(rel, sha);
        total += len;
    }
    let manifest_text = manifest
        .iter()
        .map(|(rel, sha)| format!("{sha}\t{}", rel.display()))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(snapshot_dir.join("manifest.sha256"), manifest_text)?;
    Ok(WorkspaceSnapshot {
        root: workspace.to_path_buf(),
        snapshot_dir: snapshot_dir.to_path_buf(),
        manifest,
        skipped,
    })
}

fn current_manifest(workspace: &Path) -> BTreeMap<PathBuf, String> {
    let mut out = BTreeMap::new();
    for path in discover(workspace) {
        let Some(rel) = rel_of(workspace, &path) else { continue };
        if let Ok(bytes) = std::fs::read(&path) {
            if std::str::from_utf8(&bytes).is_ok() {
                out.insert(rel, crate::sec_threat_model::sha256_hex(&bytes));
            }
        }
    }
    out
}

impl WorkspaceSnapshot {
    /// Unified diff of the current workspace against the pre-patch snapshot.
    /// Added files (notably the security repro test) are real diff entries;
    /// pre-existing dirty files that did not move never appear.
    pub fn diff_since(&self) -> SnapshotDiff {
        let current = current_manifest(&self.root);
        let mut rels = BTreeSet::new();
        rels.extend(self.manifest.keys().cloned());
        rels.extend(current.keys().cloned());

        let mut unified = String::new();
        let mut changed_files = Vec::new();
        let mut warnings = self.skipped.clone();
        for rel in rels {
            let before_sha = self.manifest.get(&rel);
            let after_sha = current.get(&rel);
            if before_sha == after_sha {
                continue;
            }
            changed_files.push(rel.clone());
            let before_text = match before_sha {
                Some(_) => std::fs::read_to_string(self.snapshot_dir.join(&rel)).unwrap_or_default(),
                None => String::new(),
            };
            let after_text = match after_sha {
                Some(_) => match std::fs::read_to_string(self.root.join(&rel)) {
                    Ok(text) => text,
                    Err(e) => {
                        warnings.push(format!("{}: current file unreadable while diffing: {e}", rel.display()));
                        continue;
                    }
                },
                None => String::new(),
            };
            let rel_display = rel.display().to_string().replace('\\', "/");
            // Real unified-diff semantics: creations and deletions come
            // from /dev/null. The report is meant to be reviewable AND
            // applicable evidence, not a lookalike text dump.
            let before_header = if before_sha.is_some() { format!("a/{rel_display}") } else { "/dev/null".to_string() };
            let after_header = if after_sha.is_some() { format!("b/{rel_display}") } else { "/dev/null".to_string() };
            let diff = similar::TextDiff::from_lines(&before_text, &after_text);
            unified.push_str(
                &diff
                    .unified_diff()
                    .header(&before_header, &after_header)
                    .to_string(),
            );
        }
        if !warnings.is_empty() {
            unified.push_str("\n# snapshot warnings\n");
            for warning in &warnings {
                unified.push_str(&format!("# {warning}\n"));
            }
        }
        SnapshotDiff { unified_diff: unified, changed_files, warnings }
    }
}

/// Copy the workspace into an isolated run directory for a dynamic PoC.
/// `.opaline` is deliberately excluded: it is agent/evidence state, not
/// project input, and excluding it also makes recursive-copy tricks
/// impossible when the run directory itself lives under `.opaline`.
/// Returns loud warnings for skipped oversized/unreadable files.
pub fn copy_workspace_for_isolated_run(workspace: &Path, dest: &Path) -> anyhow::Result<Vec<String>> {
    const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
    const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
    std::fs::create_dir_all(dest)?;
    let mut warnings = Vec::new();
    let mut total = 0u64;
    for path in opaline_tools::search::file_paths(workspace, MAX_FILES) {
        let Some(rel) = rel_of(workspace, &path) else { continue };
        // Isolated copies are for reproducing the defect with synthetic
        // canaries, not for cloning the developer's credentials. This skip
        // is deliberate rather than a completeness warning: if the target
        // honestly cannot run without real secrets, the PoC must fail
        // honestly instead of evidence becoming a second secret store.
        if secret_material(&path) {
            continue;
        }
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if len > MAX_FILE_BYTES {
            warnings.push(format!("{} skipped: {len} bytes exceeds isolated-copy file cap", rel.display()));
            continue;
        }
        if total + len > MAX_TOTAL_BYTES {
            warnings.push(format!("{} skipped: isolated-copy total cap reached", rel.display()));
            continue;
        }
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::copy(&path, &target) {
            Ok(_) => total += len,
            Err(e) => warnings.push(format!("{} skipped: copy failed: {e}", rel.display())),
        }
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_diff_includes_untracked_repro_but_not_preexisting_dirty_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/vuln.py"), "def f():\n    return insecure_join(x)\n").unwrap();
        // This file is dirty/user-authored at baseline. Because it does not
        // move during the patch, it must not be attributed to the patch diff.
        std::fs::write(root.join("USER_DIRTY.txt"), "user work in progress\n").unwrap();
        let snap_dir = root.join(".opaline/sec-patch-test/baseline");
        let snap = capture_workspace_snapshot(root, &snap_dir).unwrap();
        assert!(snap_dir.join("manifest.sha256").exists());

        std::fs::write(root.join("src/vuln.py"), "def f():\n    return safe_join(x)\n").unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("tests/test_sec.py"), "def test_sec():\n    assert safe\n").unwrap();
        std::fs::write(root.join(".opaline/evidence.log"), "machine noise\n").unwrap();

        let diff = snap.diff_since();
        assert!(diff.unified_diff.contains("src/vuln.py"), "{}", diff.unified_diff);
        assert!(diff.unified_diff.contains("-    return insecure_join(x)"), "{}", diff.unified_diff);
        assert!(diff.unified_diff.contains("+    return safe_join(x)"), "{}", diff.unified_diff);
        assert!(diff.unified_diff.contains("tests/test_sec.py"), "untracked repro missing: {}", diff.unified_diff);
        assert!(diff.unified_diff.contains("--- /dev/null\n+++ b/tests/test_sec.py"), "new repro must be an applicable creation diff: {}", diff.unified_diff);
        assert!(!diff.unified_diff.contains("USER_DIRTY.txt"), "pre-existing dirty content misattributed: {}", diff.unified_diff);
        assert!(!diff.unified_diff.contains("evidence.log"), ".opaline machine evidence leaked into patch diff: {}", diff.unified_diff);
    }

    #[test]
    fn secret_material_never_enters_snapshots_or_isolated_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(".env"), "API_KEY=sk-live-secret\n").unwrap();
        std::fs::write(root.join("id_rsa"), "private key\n").unwrap();
        std::fs::write(root.join("src.py"), "print('ok')\n").unwrap();
        let snap = capture_workspace_snapshot(root, &root.join(".opaline/snap")).unwrap();
        assert!(!snap.manifest.contains_key(std::path::Path::new(".env")));
        assert!(!snap.manifest.contains_key(std::path::Path::new("id_rsa")));
        assert!(snap.manifest.contains_key(std::path::Path::new("src.py")));
        assert!(!root.join(".opaline/snap/.env").exists());
        assert!(!root.join(".opaline/snap/id_rsa").exists());

        let dest = tmp.path().join("isolated");
        let warnings = copy_workspace_for_isolated_run(root, &dest).unwrap();
        assert!(warnings.is_empty(), "deliberate secret exclusion is not copy incompleteness: {warnings:?}");
        assert!(!dest.join(".env").exists());
        assert!(!dest.join("id_rsa").exists());
        assert!(dest.join("src.py").exists());
    }

    #[test]
    fn deleted_files_are_diffed_as_removals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("old.txt"), "gone\n").unwrap();
        let snap = capture_workspace_snapshot(root, &root.join(".opaline/snap")).unwrap();
        std::fs::remove_file(root.join("old.txt")).unwrap();
        let diff = snap.diff_since();
        assert!(diff.unified_diff.contains("old.txt"), "{}", diff.unified_diff);
        assert!(diff.unified_diff.contains("-gone"), "{}", diff.unified_diff);
        assert!(diff.unified_diff.contains("+++ /dev/null"), "deletion must be an applicable removal diff: {}", diff.unified_diff);
    }
}
