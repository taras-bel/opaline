//! Managed install of the game-studio engines.
//!
//! The download-and-lay-out logic behind `opaline game-tools-install`.
//! Discipline shared with ffmpeg/concat: pinned versions, one directory per
//! tool under the managed bin root, verification by structure after extract.
//! Pulsar is the exception the design document locks in: the release zip is
//! a scene-work installation only — game-code compilation requires the
//! build-linked source install, which this module does not attempt (it is a
//! toolchain operation of its own: clone, submodules, hours of compilation).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::craft::{managed_craft_dir, resolve_craft, CraftTool};
use crate::resolve::{managed_pulsar_dir, resolve_pulsar};

/// One downloadable artifact: pinned version, release asset url, the exe the
/// install must contain when done.
pub struct InstallSpec {
    pub name: &'static str,
    pub url: &'static str,
    pub exe: &'static str,
}

pub fn pulsar_spec() -> InstallSpec {
    InstallSpec {
        name: "pulsar",
        url: "https://github.com/Far-Beyond-Pulsar/Pulsar-Native/releases/download/v0.3.3/pulsar_engine-windows-x86_64.zip",
        exe: if cfg!(windows) { "pulsar_engine.exe" } else { "pulsar_engine" },
    }
}

pub fn craft_spec(tool: CraftTool) -> InstallSpec {
    // The asset names are the measured release-attic shapes — verified
    // against the actual v0.x.x download urls in phase 0.
    let (name, exe) = match tool {
        CraftTool::Texture => ("texturecraft", "texturecraft-cli.exe"),
        CraftTool::Material => ("materialcraft", "materialcraft-cli.exe"),
        CraftTool::Sound => ("soundcraft", "soundcraft-cli.exe"),
        CraftTool::Effect => ("effectcraft", "effectcraft-cli.exe"),
    };
    // Urls are format-stable per the storytold release discipline.
    let url = match tool {
        CraftTool::Texture => "https://github.com/storytold/texturecraft/releases/download/v0.7.4/texturecraft-0.7.4-windows-x64-portable.zip",
        CraftTool::Material => "https://github.com/storytold/materialcraft/releases/download/v0.5.0/materialcraft-0.5.0-windows-x64-portable.zip",
        CraftTool::Sound => "https://github.com/storytold/soundcraft/releases/download/v0.21.0/soundcraft-0.21.0-windows-x64-portable.zip",
        CraftTool::Effect => "https://github.com/storytold/effectcraft/releases/download/v0.27.0/effectcraft-0.27.0-windows-x64-portable.zip",
    };
    InstallSpec { name, url, exe }
}

pub struct InstallReport {
    pub name: String,
    pub installed: bool,
    pub detail: String,
}

/// Install everything missing, report per tool. Existing valid installs are
/// kept — reinstalling a working engine is never the installer's job.
pub async fn install_all(progress: impl Fn(&str) + Sync) -> Vec<InstallReport> {
    let mut reports = Vec::new();
    // Pulsar first: it is the largest and the most failure-prone.
    if resolve_pulsar().is_some() {
        reports.push(InstallReport { name: "pulsar".into(), installed: false, detail: "уже установлен".into() });
    } else {
        reports.push(install_one(pulsar_spec(), managed_pulsar_dir(), &progress).await);
    }
    for tool in CraftTool::ALL {
        if resolve_craft(tool).is_some() {
            reports.push(InstallReport { name: tool.id().into(), installed: false, detail: "уже установлен".into() });
        } else {
            reports.push(install_one(craft_spec(tool), managed_craft_dir(tool), &progress).await);
        }
    }
    reports
}

async fn install_one(spec: InstallSpec, dir: Option<PathBuf>, progress: &impl Fn(&str)) -> InstallReport {
    match install_one_inner(&spec, dir, progress).await {
        Ok(()) => InstallReport { name: spec.name.into(), installed: true, detail: "установлен".into() },
        Err(err) => InstallReport { name: spec.name.into(), installed: false, detail: format!("{err:#}") },
    }
}

async fn install_one_inner(spec: &InstallSpec, dir: Option<PathBuf>, progress: &impl Fn(&str)) -> Result<()> {
    let target = dir.ok_or_else(|| anyhow::anyhow!("no managed install dir on this platform"))?;
    progress(&format!("{}: скачивание…", spec.name));
    let bytes = download(spec.url, progress, spec.name).await?;
    progress(&format!("{}: распаковка…", spec.name));
    std::fs::create_dir_all(&target).with_context(|| format!("create {}", target.display()))?;
    extract_zip(&bytes, &target).with_context(|| format!("extract {}", spec.name))?;
    // The portable zips nest a versioned folder; flatten one level so the
    // exe sits at the managed root — the resolution chain accepts both,
    // but flat is the canonical shape.
    flatten_single_folder(&target)?;
    let exe = find_exe(&target, spec.exe);
    if exe.is_none() {
        bail!("{} распакован, но {} не найден — состав релиза изменился", spec.name, spec.exe);
    }
    Ok(())
}

fn find_exe(dir: &Path, name: &str) -> Option<PathBuf> {
    if dir.join(name).is_file() {
        return Some(dir.join(name));
    }
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let nested = entry.path().join(name);
        nested.is_file().then_some(nested)
    })
}

/// If the directory holds exactly one folder and nothing else, move that
/// folder's contents up — the portable-zip nesting shape.
fn flatten_single_folder(dir: &Path) -> Result<()> {
    let entries: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    let dirs: Vec<_> = entries.iter().filter(|e| e.path().is_dir()).collect();
    let files: Vec<_> = entries.iter().filter(|e| e.path().is_file()).collect();
    if dirs.len() == 1 && files.is_empty() {
        let nested = dirs[0].path();
        for entry in std::fs::read_dir(&nested)?.flatten() {
            let dest = dir.join(entry.file_name());
            std::fs::rename(entry.path(), &dest)
                .with_context(|| format!("flatten {} into {}", entry.path().display(), dir.display()))?;
        }
        std::fs::remove_dir(&nested).ok();
    }
    Ok(())
}

async fn download(url: &str, progress: &impl Fn(&str), name: &str) -> Result<Vec<u8>> {
    use futures::StreamExt;
    let response = reqwest::get(url).await.with_context(|| format!("download {url}"))?;
    if !response.status().is_success() {
        bail!("{}: HTTP {}", name, response.status());
    }
    let total = response.content_length().unwrap_or(0);
    let mut bytes = Vec::with_capacity(total as usize);
    let mut stream = response.bytes_stream();
    let mut last_report = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("download stream")?;
        bytes.extend_from_slice(&chunk);
        if total > 0 {
            let pct = bytes.len() as u64 * 100 / total;
            if pct / 10 != last_report / 10 {
                progress(&format!("{name}: {pct}%"));
                last_report = pct;
            }
        }
    }
    Ok(bytes)
}

fn extract_zip(bytes: &[u8], target: &Path) -> Result<()> {
    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor).context("open zip")?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let Some(name) = file.enclosed_name() else { continue };
        let out = target.join(name);
        if file.is_dir() {
            std::fs::create_dir_all(&out).ok();
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            let mut writer = std::fs::File::create(&out).with_context(|| format!("create {}", out.display()))?;
            std::io::copy(&mut file, &mut writer)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_unnests_the_portable_layout() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("texturecraft-0.7.4-windows-x64-portable");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("texturecraft-cli.exe"), b"x").unwrap();
        flatten_single_folder(dir.path()).unwrap();
        assert!(dir.path().join("texturecraft-cli.exe").is_file());
        assert!(!nested.exists());
    }

    #[test]
    fn flatten_leaves_mixed_layouts_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("loose.txt"), b"x").unwrap();
        std::fs::create_dir_all(dir.path().join("nested")).unwrap();
        flatten_single_folder(dir.path()).unwrap();
        assert!(dir.path().join("nested").is_dir(), "a layout with loose files is not rearranged");
    }

    #[test]
    fn zip_extraction_materializes_nested_files() {
        // A zip built in memory, extracted, verified — the install path's
        // core mechanic without the network.
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip_writer = zip::ZipWriter::new(&mut buf);
            use zip::write::SimpleFileOptions;
            zip_writer.start_file("tool/tool.exe", SimpleFileOptions::default()).unwrap();
            use std::io::Write;
            zip_writer.write_all(b"exe").unwrap();
            zip_writer.finish().unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        extract_zip(buf.get_ref(), dir.path()).unwrap();
        assert_eq!(std::fs::read(dir.path().join("tool/tool.exe")).unwrap(), b"exe");
    }
}
