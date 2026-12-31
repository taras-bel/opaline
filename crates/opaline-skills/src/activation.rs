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
/// v1 is literal paths only — a requires entry is a file or directory the
/// skill promised to produce.
pub fn missing_requires(workspace: &Path, requires: &[String]) -> Vec<String> {
    requires
        .iter()
        .filter(|r| !workspace.join(r).exists())
        .cloned()
        .collect()
}
