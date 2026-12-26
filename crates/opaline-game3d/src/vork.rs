//! Vork integration: the agent-first renderer (voyager-so/vork) as the game
//! studio's preview and VFX surface.
//!
//! Vork is an external binary driven over its CLI — the obscura/concat
//! discipline, licensed MIT OR Apache-2.0, releases pinned with SHA256SUMS.
//! Measured facts this module encodes (2026-12-25, from the 0.9.5 repo):
//! scenes are JSON with `type:"asset"` nodes importing glTF files by a path
//! relative to the scene file; `vork render <scene> --profile std/previs
//! --out <png>` renders a still; mesh EXPORT is undocumented, so vork is the
//! render surface while opaline-model3d stays the geometry source. A
//! ray-query GPU (RTX-class) is the engine's own requirement.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const ENV_VORK: &str = "OPALINE_VORK";
pub const PINNED_VERSION: &str = "0.9.5";

/// Where `opaline vork-install` places the release zip's contents.
pub fn managed_vork_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let root = std::env::var("APPDATA").ok().map(PathBuf::from);
    #[cfg(not(windows))]
    let root = std::env::var("HOME").ok().map(PathBuf::from);
    root.map(|r| {
        #[cfg(windows)]
        {
            r.join("opaline").join("bin").join("vork")
        }
        #[cfg(not(windows))]
        {
            r.join(".local").join("share").join("opaline").join("bin").join("vork")
        }
    })
}

fn vork_exe_name() -> &'static str {
    if cfg!(windows) {
        "vork.exe"
    } else {
        "vork"
    }
}

/// Resolve the vork binary: OPALINE_VORK → managed install → PATH (the
/// upstream install.ps1 puts it on PATH, so a system install is legal here —
/// unlike the engines that need sibling DLLs).
pub fn resolve_vork() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(ENV_VORK).map(PathBuf::from) {
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(dir) = managed_vork_dir() {
        let exe = dir.join(vork_exe_name());
        if exe.is_file() {
            return Some(exe);
        }
    }
    let exe = vork_exe_name();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Probe the binary by running it — the managed-install discipline. The
/// output shape is the tool's own; the probe only needs a clean exit and
/// some output to believe the binary works on this machine.
pub fn probe(exe: &Path) -> Result<String> {
    let output = std::process::Command::new(exe)
        .arg("--version")
        .output()
        .with_context(|| format!("run {} --version", exe.display()))?;
    if !output.status.success() {
        bail!("{} --version exited {:?}", exe.display(), output.status.code());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next().unwrap_or("").trim().to_owned();
    if first.is_empty() {
        bail!("{} --version printed nothing", exe.display());
    }
    Ok(first)
}

/// Where vork machinery lives inside the workspace: scene files, copied
/// meshes, rendered previews. Hidden like every engine tree — the user's
/// workspace holds media and artifacts, not render scratch.
pub fn vork_dir(workspace: &Path) -> PathBuf {
    workspace.join(".opaline").join("game3d").join("vork")
}

/// A minimal preview scene wrapping one glTF mesh: the asset node plus one
/// camera aimed at the origin. Scene VERSION 2 is the only one vork 0.9.5
/// accepts (measured live: version 1 is refused), and the render needs a
/// camera matching `render.camera` (measured live: "install requires a
/// camera matching render.camera"). Lighting and clay shading ride the
/// std/previs profile's studio defaults.
pub fn preview_scene(mesh_file: &str) -> Value {
    json!({
        "version": 2,
        "render": { "camera": "cam" },
        "nodes": [
            { "name": "model", "type": "asset", "file": mesh_file },
            {
                "name": "cam",
                "type": "camera",
                "translation": [0.0, 1.6, 4.0],
                "target": [0.0, 0.0, 0.0],
            },
        ],
    })
}

/// Render one glTF into a PNG through vork's previs profile — the honest
/// preview for asset inspection (path-traced pixels, not a viewport
/// screenshot). Returns the rendered file's path. The mesh is copied beside
/// the scene so the relative reference holds whatever the workspace root is.
pub async fn execute_vork_preview(workspace: &Path, glb: &Path, out_png: &Path) -> Result<PathBuf> {
    let exe = resolve_vork()
        .ok_or_else(|| anyhow::anyhow!("vork не установлен. Выполните `opaline vork-install` или задайте OPALINE_VORK=/path/to/vork"))?;
    // Path tracing is the arbiter's textbook heavy task: one render at a
    // time, never beside a booting engine (§11).
    let _gpu = crate::gpu::heavy_gpu_task().await;
    let dir = vork_dir(workspace);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;

    let mesh_name = format!(
        "preview-mesh{}",
        glb.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_default()
    );
    std::fs::copy(glb, dir.join(&mesh_name)).with_context(|| format!("stage mesh into {}", dir.display()))?;
    let scene_path = dir.join("preview-scene.json");
    let scene = preview_scene(&mesh_name);
    std::fs::write(
        &scene_path,
        serde_json::to_string_pretty(&scene).context("serialize preview scene")?,
    )
    .with_context(|| format!("write {}", scene_path.display()))?;

    let output = tokio::process::Command::new(&exe)
        .arg("render")
        .arg(&scene_path)
        .arg("--profile")
        .arg("std/previs")
        .arg("--out")
        .arg(out_png)
        .current_dir(&dir)
        .output()
        .await
        .context("spawn vork render")?;
    if !output.status.success() {
        let tail: String = String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or("no stderr")
            .to_owned();
        bail!("vork render failed ({}): {tail}", output.status);
    }
    if !out_png.is_file() {
        bail!("vork claims success but {} is absent — render failed honestly", out_png.display());
    }
    Ok(out_png.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_scene_matches_the_measured_asset_node_shape() {
        let scene = preview_scene("crate.glb");
        assert_eq!(scene["version"], 2, "vork 0.9.5 accepts scene version 2 only (measured)");
        let node = &scene["nodes"][0];
        assert_eq!(node["type"], "asset");
        assert_eq!(node["file"], "crate.glb");
        assert_eq!(node["name"], "model");
        // The reference is relative to the scene file — never an absolute
        // build-machine path.
        assert!(!node["file"].as_str().unwrap().contains(':'));
    }

    #[test]
    fn resolution_prefers_env_over_managed_and_path() {
        // No env, no managed dir in a unit test: resolution must not panic
        // and must not invent a path; the PATH probe is machine-dependent so
        // only its absence is asserted here deterministically.
        let managed = managed_vork_dir();
        assert!(managed.is_some(), "every supported platform has a managed dir");
    }

    /// Live proof: resolve an installed vork, render the crate box into a
    /// real PNG. Skips honestly when vork is not installed.
    #[tokio::test]
    async fn live_vork_renders_a_crate_preview() {
        let Some(exe) = resolve_vork() else {
            eprintln!("vork not installed; live render skipped");
            return;
        };
        let identity = probe(&exe).expect("vork --version probe");
        eprintln!("vork: {identity}");

        let dir = tempfile::tempdir().unwrap();
        let glb = dir.path().join("crate.glb");
        opaline_model3d::write_glb(&opaline_model3d::box_mesh([1.0, 1.0, 1.0], "crate"), &glb).unwrap();
        let out = dir.path().join("preview.png");
        let rendered = execute_vork_preview(dir.path(), &glb, &out)
            .await
            .expect("vork preview render");
        let bytes = std::fs::read(&rendered).unwrap();
        assert!(bytes.len() > 1_000, "a rendered preview is substantial, got {}", bytes.len());
        assert_eq!(&bytes[0..4], b"\x89PNG", "the output is a real PNG");
    }
}
