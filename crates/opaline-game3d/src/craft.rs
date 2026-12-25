//! Craft-tool adapters: TextureCraft, MaterialCraft, SoundCraft, EffectCraft.
//!
//! All four speak MCP over stdio in headless mode — measured live in the
//! phase-0 probes (89 tools across the suite, protocol 2025-06-18). They are
//! capability providers behind the unified editor: never user-facing windows,
//! always confined to the workspace roots. SoundCraft without root flags is
//! unrestricted (per its own docs), so the confinement flags are not optional
//! here — they are the security boundary.

use anyhow::{anyhow, bail, Context, Result};
use opaline_tools::mcp_client::{McpConnection, McpServerSpec, McpToolResult};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CraftTool {
    Texture,
    Material,
    Sound,
    Effect,
}

impl CraftTool {
    pub const ALL: [CraftTool; 4] = [
        CraftTool::Texture,
        CraftTool::Material,
        CraftTool::Sound,
        CraftTool::Effect,
    ];

    pub fn id(self) -> &'static str {
        match self {
            CraftTool::Texture => "texturecraft",
            CraftTool::Material => "materialcraft",
            CraftTool::Sound => "soundcraft",
            CraftTool::Effect => "effectcraft",
        }
    }

    /// Version pinned by the design document's phase-0 measurements.
    pub fn pinned_version(self) -> &'static str {
        match self {
            CraftTool::Texture => "0.7.4",
            CraftTool::Material => "0.5.0",
            CraftTool::Sound => "0.21.0",
            CraftTool::Effect => "0.27.0",
        }
    }

    fn cli_exe(self) -> &'static str {
        let stem = match self {
            CraftTool::Texture => "texturecraft-cli",
            CraftTool::Material => "materialcraft-cli",
            CraftTool::Sound => "soundcraft-cli",
            CraftTool::Effect => "effectcraft-cli",
        };
        if cfg!(windows) {
            match stem {
                "texturecraft-cli" => "texturecraft-cli.exe",
                "materialcraft-cli" => "materialcraft-cli.exe",
                "soundcraft-cli" => "soundcraft-cli.exe",
                _ => "effectcraft-cli.exe",
            }
        } else {
            stem
        }
    }

    fn env_var(self) -> &'static str {
        match self {
            CraftTool::Texture => "OPALINE_TEXTURECRAFT",
            CraftTool::Material => "OPALINE_MATERIALCRAFT",
            CraftTool::Sound => "OPALINE_SOUNDCRAFT",
            CraftTool::Effect => "OPALINE_EFFECTCRAFT",
        }
    }

    /// The mcp invocation, per the measured per-tool confinement grammar.
    /// TextureCraft refuses to start without roots; SoundCraft is unrestricted
    /// without them — either way both roots are always passed.
    fn mcp_args(self, read_root: &Path, write_root: &Path) -> Vec<String> {
        let read = read_root.to_string_lossy().to_string();
        let write = write_root.to_string_lossy().to_string();
        match self {
            CraftTool::Texture => vec![
                "mcp".into(),
                "--headless".into(),
                "--read-root".into(),
                read,
                "--write-root".into(),
                write,
            ],
            CraftTool::Material | CraftTool::Effect => vec![
                "mcp".into(),
                "--headless".into(),
                "--automation-read-root".into(),
                read,
                "--automation-write-root".into(),
                write,
            ],
            CraftTool::Sound => vec![
                "mcp".into(),
                "--automation-read-root".into(),
                read,
                "--automation-write-root".into(),
                write,
            ],
        }
    }
}

/// Where `opaline game-tools-install` places each tool's portable zip
/// contents — one directory per tool under the shared bin root.
pub fn managed_craft_dir(tool: CraftTool) -> Option<PathBuf> {
    #[cfg(windows)]
    let root = std::env::var("APPDATA").ok().map(PathBuf::from);
    #[cfg(not(windows))]
    let root = std::env::var("HOME").ok().map(PathBuf::from);
    root.map(|r| {
        #[cfg(windows)]
        {
            r.join("opaline").join("bin").join(tool.id())
        }
        #[cfg(not(windows))]
        {
            r.join(".local").join("share").join("opaline").join("bin").join(tool.id())
        }
    })
}

/// Resolve one tool's cli executable: env override → managed install.
/// The managed install normalizes flat, but the raw portable layout (one
/// nested versioned folder) is accepted too — the installer is not the only
/// way files land there.
pub fn resolve_craft(tool: CraftTool) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(tool.env_var()).map(PathBuf::from) {
        if path.is_file() {
            return Some(path);
        }
    }
    let dir = managed_craft_dir(tool)?;
    let flat = dir.join(tool.cli_exe());
    if flat.is_file() {
        return Some(flat);
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let nested = entry.path().join(tool.cli_exe());
            if nested.is_file() {
                return Some(nested);
            }
        }
    }
    None
}

/// One confined headless craft-tool session.
pub struct CraftClient {
    pub tool: CraftTool,
    conn: Arc<McpConnection>,
}

impl CraftClient {
    /// Spawn the tool headless with the workspace as both roots. Tools are
    /// short-lived session workers: open per operation batch, never pooled
    /// across workspaces.
    pub async fn spawn(tool: CraftTool, workspace: &Path) -> Result<Self> {
        let exe = resolve_craft(tool).ok_or_else(|| {
            anyhow!(
                "{} не установлен. Выполните `opaline game-tools-install` или задайте {}=/path/to/{}",
                tool.id(),
                tool.env_var(),
                tool.cli_exe()
            )
        })?;
        let spec = McpServerSpec {
            command: exe.to_string_lossy().to_string(),
            args: tool.mcp_args(workspace, workspace),
            ..Default::default()
        };
        let conn = McpConnection::spawn(tool.id(), &spec)
            .await
            .with_context(|| format!("spawn {} backend {}", tool.id(), exe.display()))?;
        Ok(Self { tool, conn })
    }

    pub fn connection(&self) -> Arc<McpConnection> {
        self.conn.clone()
    }

    /// Raw tool call with the error discipline of the family: is_error is a
    /// refusal, never a success-shaped failure.
    pub async fn call(&self, tool_name: &str, args: Value) -> Result<McpToolResult> {
        let result = self.conn.call_tool_result(tool_name, args).await?;
        if result.is_error {
            bail!(result
                .text
                .lines()
                .next()
                .unwrap_or("craft tool refused the operation")
                .to_string());
        }
        Ok(result)
    }

    pub async fn call_structured(&self, tool_name: &str, args: Value) -> Result<Value> {
        let result = self.call(tool_name, args).await?;
        if let Some(structured) = result.structured {
            return Ok(structured);
        }
        serde_json::from_str(&result.text)
            .with_context(|| format!("parse structured result of {tool_name}"))
    }

    /// Every tool name the server exposed at handshake — the adapter reads
    /// schemas rather than hardcoding them, per the design document.
    pub fn tool_names(&self) -> Vec<String> {
        self.conn.tools.iter().map(|t| t.name.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confinement_args_are_always_present() {
        let root = Path::new("ws");
        for tool in CraftTool::ALL {
            let args = tool.mcp_args(root, root);
            let joined = args.join(" ");
            assert!(
                joined.contains("read-root") && joined.contains("write-root"),
                "{} spawns without confinement — SoundCraft is unrestricted without roots",
                tool.id()
            );
        }
    }

    #[test]
    fn soundcraft_never_spawns_rootless() {
        // Regression lock for the security boundary: SoundCraft without root
        // flags is unrestricted per its own docs.
        let args = CraftTool::Sound.mcp_args(Path::new("w"), Path::new("w"));
        assert!(args.iter().any(|a| a.contains("automation-read-root")));
    }

    /// Live smoke: spawn each installed tool, expect a successful handshake
    /// and a non-empty tool list. Skips whatever is not installed.
    #[tokio::test]
    async fn live_craft_tools_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let mut any = false;
        for tool in CraftTool::ALL {
            if resolve_craft(tool).is_none() {
                eprintln!("{} not installed; smoke skipped", tool.id());
                continue;
            }
            any = true;
            let client = CraftClient::spawn(tool, dir.path()).await.expect("spawn craft tool");
            assert!(
                !client.tool_names().is_empty(),
                "{} handshook with zero tools",
                tool.id()
            );
        }
        if !any {
            eprintln!("no craft tools installed; live smoke skipped entirely");
        }
    }
}
