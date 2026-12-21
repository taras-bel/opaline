//! Editor detection and launch: the human reviews agent work in a REAL
//! editor, and opaline's job is to hand the workspace over — not to
//! pretend its transcript is where code gets read. RSCode leads the
//! chain because it is the Rust-native editor the fleet's users prefer;
//! anything present is honored over anything absent, and the env override
//! is the escape hatch for setups we cannot foresee.
//!
//! Detection is existence-based, never version-parsed: an editor that
//! exists is either launchable or it isn't, and the only honest test of
//! THAT is launching it — which is the caller's button click, not a
//! probe at scan time.

use std::path::{Path, PathBuf};

/// One detected editor installation.
#[derive(Debug, Clone)]
pub struct Editor {
    /// Stable id for config and tests: "rscode" | "vscode".
    pub id: String,
    /// Display name for buttons.
    pub name: String,
    /// The executable to launch. For VS Code on Windows this is the bin/
    /// shim (code.cmd), because the shim is what PATH users get and it
    /// detaches correctly; RSCode launches its exe directly.
    pub exe: PathBuf,
}

impl Editor {
    /// Open a folder (or file) in this editor. The process is spawned
    /// detached — the editor outlives opaline's frame loop by design, and
    /// waiting on it would be a category error. Stdio is null rather than
    /// inherited so a closing terminal never takes the editor with it.
    pub fn open(&self, path: &Path) -> anyhow::Result<()> {
        self.spawn(&[path.as_os_str().to_owned()])
    }

    /// Open a file at a line — the upstream-compatible `-g file:line`
    /// contract both RSCode and VS Code honor. `folder` opens alongside so
    /// the file lands inside its workspace window, not a loose one.
    pub fn open_at(&self, folder: &Path, file: &Path, line: usize) -> anyhow::Result<()> {
        let target = format!("{}:{}", file.display(), line.max(1));
        self.spawn(&[folder.as_os_str().to_owned(), "-g".into(), target.into()])
    }

    fn spawn(&self, args: &[std::ffi::OsString]) -> anyhow::Result<()> {
        let mut cmd = std::process::Command::new(&self.exe);
        cmd.args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            const DETACHED_PROCESS: u32 = 0x00000008;
            cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| anyhow::anyhow!("cannot launch {} at {}: {e}", self.name, self.exe.display()))?;
        Ok(())
    }
}

/// Editor candidates in preference order. Each entry: id, display name,
/// binary names probeable on PATH, and install-relative locations under
/// the per-user Programs dir on Windows.
const CANDIDATES: &[(&str, &str, &[&str], &[&str])] = &[
    // RSCode first: Rust-native, a fifth of the memory, and the editor
    // this fleet's users chose. The fork-fully-compatible CLI takes the
    // same path arguments as upstream.
    (
        "rscode",
        "RSCode",
        &["rscode"],
        &["RSCode/rscode.exe", "RSCode/bin/rscode.cmd"],
    ),
    (
        "vscode",
        "VS Code",
        &["code"],
        &["Microsoft VS Code/bin/code.cmd", "Microsoft VS Code/Code.exe"],
    ),
];

fn probe_path(names: &[&str]) -> Option<PathBuf> {
    let paths = std::env::var("PATH").ok()?;
    for dir in paths.split(if cfg!(windows) { ';' } else { ':' }) {
        for name in names {
            for candidate in if cfg!(windows) {
                vec![
                    PathBuf::from(dir).join(format!("{name}.cmd")),
                    PathBuf::from(dir).join(format!("{name}.exe")),
                    PathBuf::from(dir).join(name),
                ]
            } else {
                vec![PathBuf::from(dir).join(name)]
            } {
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn probe_programs(relatives: &[&str]) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let local = std::env::var("LOCALAPPDATA").ok()?;
        let base = PathBuf::from(local).join("Programs");
        for rel in relatives {
            let candidate = base.join(rel);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = relatives;
    }
    None
}

/// Every editor we can find, best first. The OPALINE_EDITOR override wins
/// outright: a user who sets it has already answered the question.
pub fn detect_editors() -> Vec<Editor> {
    let mut found = Vec::new();
    if let Ok(explicit) = std::env::var("OPALINE_EDITOR") {
        let exe = PathBuf::from(&explicit);
        if exe.exists() {
            found.push(Editor {
                id: "custom".into(),
                name: exe
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "editor".into()),
                exe,
            });
            return found;
        }
    }
    for (id, name, path_names, program_locations) in CANDIDATES {
        if let Some(exe) = probe_path(path_names).or_else(|| probe_programs(program_locations)) {
            found.push(Editor { id: id.to_string(), name: name.to_string(), exe });
        }
    }
    found
}

/// The preferred editor: first in the chain. None means no known editor
/// exists — the honest UI answer is a hidden button, not an error.
pub fn preferred_editor() -> Option<Editor> {
    detect_editors().into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chain never panics and never duplicates, whatever the machine
    /// has installed — detection is the part that must be boring.
    #[test]
    fn detection_is_boring() {
        let editors = detect_editors();
        let mut ids: Vec<&str> = editors.iter().map(|e| e.id.as_str()).collect();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "no duplicate editors: {:?}", editors.iter().map(|e| &e.id).collect::<Vec<_>>());
        for e in &editors {
            assert!(e.exe.exists(), "{} resolves to an existing binary: {}", e.id, e.exe.display());
        }
    }

    /// This machine has VS Code on PATH — the chain must find at least
    /// one editor here, or detection itself is broken. (A machine with
    /// no editors at all is legal — that case is covered by the empty
    /// chain being a valid outcome, and the UI hiding the button.)
    #[test]
    fn vscode_is_found_on_this_machine() {
        // A machine with no editors is legal — bare CI runners are exactly
        // that, and detecting nothing IS correct detection there. The test's
        // teeth live on machines that have editors: everything found must be
        // a well-formed detection. GitHub Actions sets CI universally.
        if std::env::var_os("CI").is_some() {
            eprintln!("CI runners carry no editors — detection of nothing is correct there, skipping");
            return;
        }
        let editors = detect_editors();
        assert!(
            editors.iter().any(|e| e.id == "vscode" || e.id == "rscode" || e.id == "custom"),
            "some editor detected on the dev machine: {:?}",
            editors.iter().map(|e| &e.id).collect::<Vec<_>>()
        );
    }
}
