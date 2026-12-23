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
        let _ = fs::write(file, json);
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
