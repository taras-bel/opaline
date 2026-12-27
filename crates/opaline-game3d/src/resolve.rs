//! Pulsar engine resolution and project layout.
//!
//! The engine stays an external process and talks MCP over HTTP; opaline
//! does not link or copy it. The resolution chain mirrors the other managed
//! tools: explicit env override first, opaline's managed install second, a
//! Pulsar Hub install third. There is no PATH probe: the engine binary is
//! useless without the shared libraries beside it, so a bare exe on PATH
//! is never a valid install.

use std::path::{Path, PathBuf};

/// The explicit override, for custom installs and development machines.
/// Points at the engine executable itself (`pulsar_engine.exe`), which must
/// keep its sibling DLLs — the engine does not start without them.
pub const ENV_PULSAR: &str = "OPALINE_PULSAR";

/// The hidden Pulsar project inside an opaline game3d workspace. The engine
/// owns everything under it: generated Cargo files, the SDK mirror, import
/// artifacts. Users edit game code in the workspace-visible `src/` that the
/// engine syncs, never inside `.pulsar/`.
pub fn project_location(workspace: &Path) -> PathBuf {
    // One definition of the hidden tree — project.rs owns it; every other
    // module defers here so the layout can never fork.
    crate::project::hidden_project_dir(workspace)
}

/// Where `opaline game-tools-install` places the Windows release zip's
/// contents. Like Concat, the engine is a directory install: `pulsar_engine.exe`
/// plus its shared libraries.
pub fn managed_pulsar_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .ok()
            .map(|root| PathBuf::from(root).join("opaline").join("bin").join("pulsar"))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .ok()
            .map(|root| PathBuf::from(root).join(".local").join("share").join("opaline").join("bin").join("pulsar"))
    }
}

fn engine_exe_name() -> &'static str {
    if cfg!(windows) { "pulsar_engine.exe" } else { "pulsar_engine" }
}

/// Resolve the engine executable: OPALINE_PULSAR → managed install →
/// Pulsar Hub installs (newest version first). Validation is structural —
/// the exe must have its library siblings — never filename hope.
pub fn resolve_pulsar() -> Option<PathBuf> {
    resolve_pulsar_with_override(std::env::var_os(ENV_PULSAR).map(PathBuf::from))
}

fn resolve_pulsar_with_override(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if looks_like_install(&path) {
            return Some(path);
        }
    }
    if let Some(dir) = managed_pulsar_dir() {
        let candidate = dir.join(engine_exe_name());
        if looks_like_install(&candidate) {
            return Some(candidate);
        }
    }
    hub_installs().into_iter().find(|p| looks_like_install(p))
}

/// A plausible engine binary: the file exists and at least one of the
/// shared libraries the release ships sits beside it. The libraries move
/// with the exe in every valid layout; their absence means a copied orphan.
fn looks_like_install(exe: &Path) -> bool {
    if !exe.is_file() {
        return false;
    }
    let Some(dir) = exe.parent() else { return false };
    // wgpui/helio are the large rendering libraries every release layout
    // carries; a dev checkout build instead has the exe under target/ with
    // the checkout's own structure — accepted as an install too, since
    // build-linked is a supported shape.
    const SIBLINGS: &[&str] = &["wgpui_dylib.dll", "helio_dylib.dll", "libwgpui_dylib.so", "wgpui_dylib.dylib"];
    SIBLINGS.iter().any(|s| dir.join(s).is_file())
        || dir.join("manifest.json").is_file()
        || in_cargo_target(exe)
}

fn in_cargo_target(exe: &Path) -> bool {
    exe.components().any(|part| part.as_os_str() == "target")
}

/// Installs the Pulsar Hub manages: `%LOCALAPPDATA%\Programs\Pulsar\<version>`
/// on Windows, `~/.local/share/pulsar/<version>` on Linux, `/Applications/Pulsar`
/// on macOS. Newest first so a stale install never shadows the current one.
fn hub_installs() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(root) = std::env::var("LOCALAPPDATA") {
            roots.push(PathBuf::from(root).join("Programs").join("Pulsar"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME") {
            roots.push(PathBuf::from(home).join(".local").join("share").join("pulsar"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        roots.push(PathBuf::from("/Applications/Pulsar"));
    }
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for root in roots {
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let exe = entry.path().join(engine_exe_name());
                if exe.is_file() {
                    found.push((entry.file_name().to_string_lossy().to_string(), exe));
                }
            }
        }
    }
    // Version directories sort lexically well enough for the semver-ish
    // names the Hub uses (v0.3.3 style); newest first.
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, exe)| exe).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_project_layout_is_inside_the_workspace() {
        let root = Path::new("workspace");
        assert_eq!(project_location(root), Path::new("workspace/.opaline/game3d/pulsar"));
    }

    #[test]
    fn explicit_override_wins_when_structured_like_an_install() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(engine_exe_name());
        std::fs::write(&exe, b"x").unwrap();
        std::fs::write(dir.path().join("manifest.json"), b"{}").unwrap();
        assert_eq!(resolve_pulsar_with_override(Some(exe.clone())), Some(exe));
    }

    #[test]
    fn orphan_exe_without_libraries_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(engine_exe_name());
        std::fs::write(&exe, b"x").unwrap();
        assert!(!looks_like_install(&exe), "a copied orphan exe is not a usable install");
    }
}
