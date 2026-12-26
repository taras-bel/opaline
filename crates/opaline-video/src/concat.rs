//! Concat backend resolution and project layout.
//!
//! Concat stays an external binary and talks MCP over stdio; opaline does
//! not link or copy its engine. The resolution chain mirrors the other
//! managed tools: explicit env override first, opaline's managed install
//! second, a system install/PATH last.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The explicit override, for custom installs and development machines.
pub const ENV_CONCAT: &str = "OPALINE_CONCAT";

/// The hidden Concat project inside an opaline video workspace. Concat's
/// own project format is a folder; keeping it out of the user's file list
/// makes clear that the workspace root belongs to opaline's studio shell.
pub fn project_location(workspace: &Path) -> PathBuf {
    workspace.join(".concat")
}

pub fn project_path(workspace: &Path) -> PathBuf {
    project_location(workspace).join("edit")
}

/// Where `opaline concat-install` places the multi-file Windows build.
/// Concat is not one portable exe: its ffmpeg/whisper/onnx DLLs must sit
/// beside it, so the managed install is a directory under bin rather than
/// a loose binary in bin itself.
pub fn managed_concat_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .ok()
            .map(|root| PathBuf::from(root).join("opaline").join("bin").join("concat"))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .ok()
            .map(|root| PathBuf::from(root).join(".local").join("share").join("opaline").join("bin").join("concat"))
    }
}

/// Resolve the Concat executable: OPALINE_CONCAT → managed install →
/// well-known system install → PATH. A PATH hit is verified by executing
/// `--version`, never by filename hope.
pub fn resolve_concat() -> Option<PathBuf> {
    resolve_concat_with_override(std::env::var_os(ENV_CONCAT).map(PathBuf::from))
}

fn resolve_concat_with_override(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = if cfg!(windows) { "concat.exe" } else { "concat" };
    if let Some(dir) = managed_concat_dir() {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for candidate in system_candidates() {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if probes_concat(Path::new(exe)) || probes_concat(Path::new("concat")) {
        return Some(PathBuf::from(exe));
    }
    None
}

fn system_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(windows)]
    {
        for var in ["PROGRAMFILES", "ProgramFiles", "LOCALAPPDATA"] {
            if let Ok(root) = std::env::var(var) {
                let base = PathBuf::from(root);
                if var.eq_ignore_ascii_case("LOCALAPPDATA") {
                    out.push(base.join("Programs").join("Concat").join("concat.exe"));
                } else {
                    out.push(base.join("Concat").join("concat.exe"));
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        out.push(PathBuf::from("/Applications/Concat.app/Contents/MacOS/concat"));
    }
    out
}

fn probes_concat(path: &Path) -> bool {
    std::process::Command::new(path)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_project_layout_is_inside_the_workspace() {
        let root = Path::new("workspace");
        assert_eq!(project_location(root), Path::new("workspace/.concat"));
        assert_eq!(project_path(root), Path::new("workspace/.concat/edit"));
    }

    #[test]
    fn resolver_prefers_the_explicit_override_path() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(if cfg!(windows) { "concat.exe" } else { "concat" });
        std::fs::write(&exe, b"x").unwrap();
        assert_eq!(resolve_concat_with_override(Some(exe.clone())), Some(exe));
    }
}
