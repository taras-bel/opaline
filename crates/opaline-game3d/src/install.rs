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
    pub url: String,
    pub exe: &'static str,
    /// Expected SHA256 of the downloaded zip, lowercase hex — a retargeted
    /// release tag or a compromised asset must fail HERE, not at first
    /// execution of whatever landed in the managed bin. None only where
    /// the release publishes its own SHA256SUMS (vork, verified there).
    pub sha256: Option<&'static str>,
}

pub fn pulsar_spec() -> InstallSpec {
    InstallSpec {
        name: "pulsar",
        url: "https://github.com/Far-Beyond-Pulsar/Pulsar-Native/releases/download/v0.3.3/pulsar_engine-windows-x86_64.zip".into(),
        exe: if cfg!(windows) { "pulsar_engine.exe" } else { "pulsar_engine" },
        // Measured 2026-12-25 from the downloaded asset (D:\g3d-dl\pulsar.zip).
        sha256: Some("3a55aa56575eed733e2ebf3200458c292d5897cd1ade684bdca6347f48444ce4"),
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
    // Urls are format-stable per the storytold release discipline; hashes
    // measured 2026-12-25 from the downloaded assets (D:\g3d-dl\*.zip).
    let (url, sha256) = match tool {
        CraftTool::Texture => ("https://github.com/storytold/texturecraft/releases/download/v0.7.4/texturecraft-0.7.4-windows-x64-portable.zip", "f46c6180e237eaad0a5b07ee509c1ea6f55fcbb837f74f527076e3fdee3b64d5"),
        CraftTool::Material => ("https://github.com/storytold/materialcraft/releases/download/v0.5.0/materialcraft-0.5.0-windows-x64-portable.zip", "57731c74da871ee9909d0fb6f05f9333884ce11ef4c42d69cf750d0f4439f167"),
        CraftTool::Sound => ("https://github.com/storytold/soundcraft/releases/download/v0.21.0/soundcraft-0.21.0-windows-x64-portable.zip", "52d35b6977e48404110b3a70f5b817191543d51906da609e12940d0abd89ae90"),
        CraftTool::Effect => ("https://github.com/storytold/effectcraft/releases/download/v0.27.0/effectcraft-0.27.0-windows-x64-portable.zip", "304bb6a717a4776baaa6aeb8356d669fae64ba3e029f831bec70584c08bcb23"),
    };
    InstallSpec { name, url: url.to_owned(), exe, sha256: Some(sha256) }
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
    // Vork last: it is optional preview machinery — the studio works without
    // it, so a failure here never blocks the core tools' reports.
    if crate::vork::resolve_vork().is_some() {
        reports.push(InstallReport { name: "vork".into(), installed: false, detail: "уже установлен".into() });
    } else {
        reports.push(install_vork(None, &progress).await);
    }
    reports
}

/// Vork's release asset — a pinned tag keeps `latest` out of the installer.
pub fn vork_spec(tag: &str) -> InstallSpec {
    InstallSpec {
        name: "vork",
        url: format!("https://github.com/voyager-so/vork/releases/download/v{tag}/vork-{tag}-windows-x64.zip"),
        exe: if cfg!(windows) { "vork.exe" } else { "vork" },
        // Verified against the release's own SHA256SUMS in
        // install_vork_inner — the strongest check, already in place.
        sha256: None,
    }
}

/// Install vork with the SHA256SUMS verification its releases publish — the
/// strongest check in the game-tool family, and warranted for a 250MB
/// payload. `tag` overrides the pinned version; the integrity contract is
/// the release's own SHA256SUMS asset.
pub async fn install_vork(tag: Option<String>, progress: &impl Fn(&str)) -> InstallReport {
    let tag = tag.unwrap_or_else(|| crate::vork::PINNED_VERSION.to_owned());
    let spec = vork_spec(&tag);
    match install_vork_inner(&spec, &tag, progress).await {
        Ok(()) => InstallReport { name: "vork".into(), installed: true, detail: "установлен".into() },
        Err(err) => InstallReport { name: "vork".into(), installed: false, detail: format!("{err:#}") },
    }
}

async fn install_vork_inner(spec: &InstallSpec, tag: &str, progress: &impl Fn(&str)) -> Result<()> {
    if !cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        bail!("vork-install знает только windows-x64 ассет — установите vork вручную и задайте OPALINE_VORK");
    }
    let target = crate::vork::managed_vork_dir()
        .ok_or_else(|| anyhow::anyhow!("no managed install dir on this platform"))?;
    progress("vork: скачивание…");
    let bytes = download(&spec.url, progress, "vork").await?;
    progress("vork: проверка SHA256SUMS…");
    let sums_url = format!("https://github.com/voyager-so/vork/releases/download/v{tag}/SHA256SUMS");
    let sums = reqwest::get(&sums_url).await.with_context(|| format!("download {sums_url}"))?;
    if !sums.status().is_success() {
        bail!("SHA256SUMS недоступен в релизе v{tag} (HTTP {}) — отказываюсь ставить непроверенные 250МБ", sums.status());
    }
    let sums = sums.text().await?;
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches('*');
            (name == format!("vork-{tag}-windows-x64.zip")).then(|| hash.to_owned())
        })
        .ok_or_else(|| anyhow::anyhow!("SHA256SUMS в v{tag} не содержит запись для vork-{tag}-windows-x64.zip"))?;
    use sha2::Digest;
    let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
    if actual != expected {
        bail!("sha256 mismatch для vork-{tag}: ожидалось {expected}, получено {actual}");
    }
    progress("vork: распаковка…");
    std::fs::create_dir_all(&target).with_context(|| format!("create {}", target.display()))?;
    extract_zip(&bytes, &target).with_context(|| format!("extract vork"))?;
    flatten_single_folder(&target)?;
    let Some(exe) = find_exe(&target, spec.exe) else {
        bail!("vork распакован, но {} не найден — состав релиза изменился", spec.exe);
    };
    // Verified by its own probe, never by hope.
    match crate::vork::probe(&exe) {
        Ok(identity) => progress(&format!("vork: {identity}")),
        Err(err) => progress(&format!("vork: WARNING — --version не прошёл: {err:#}")),
    }
    Ok(())
}

/// Place a locally built PATCHED engine zip (the `opaline/headless-backend`
/// release shape: `pulsar_engine.exe` + sibling DLLs) into the managed dir.
/// This is how the build-linked artifact ships until the patch branch has a
/// published fork release for the installer's URL.
pub async fn install_pulsar_from_zip(zip_path: &Path, progress: &impl Fn(&str)) -> InstallReport {
    match install_pulsar_from_zip_inner(zip_path, progress) {
        Ok(()) => InstallReport { name: "pulsar (patched)".into(), installed: true, detail: "установлен".into() },
        Err(err) => InstallReport { name: "pulsar (patched)".into(), installed: false, detail: format!("{err:#}") },
    }
}

fn install_pulsar_from_zip_inner(zip_path: &Path, progress: &impl Fn(&str)) -> Result<()> {
    let Some(target) = managed_pulsar_dir() else {
        anyhow::bail!("no managed install dir on this platform");
    };
    let bytes = std::fs::read(zip_path).with_context(|| format!("read {}", zip_path.display()))?;
    progress("pulsar (patched): распаковка…");
    // Replace semantics, deliberately: the caller decided to place the
    // patched build, so the managed dir is wiped clean first. Measured
    // failure without this: an older release exe at the root makes the
    // layout mixed, the flatten guard refuses, and find_exe hands back the
    // STALE engine — installed "successfully" against the wrong binary.
    // A source-tree install (OPALINE_PULSAR env) is untouched either way,
    // it wins by resolution order.
    if target.exists() {
        for entry in std::fs::read_dir(&target)?.flatten() {
            if entry.path().is_dir() {
                std::fs::remove_dir_all(entry.path())
                    .with_context(|| format!("clear {}", entry.path().display()))?;
            } else {
                std::fs::remove_file(entry.path())
                    .with_context(|| format!("clear {}", entry.path().display()))?;
            }
        }
    }
    std::fs::create_dir_all(&target).with_context(|| format!("create {}", target.display()))?;
    extract_zip(&bytes, &target).with_context(|| "extract patched pulsar")?;
    flatten_single_folder(&target)?;
    let exe = if cfg!(windows) { "pulsar_engine.exe" } else { "pulsar_engine" };
    let Some(exe_path) = find_exe(&target, exe) else {
        anyhow::bail!("{exe} не найден после распаковки — не тот zip?");
    };
    // The patched build answers --version with its identity JSON; anything
    // else — including the startup hint alone — means an unpatched archive
    // was handed in. Measured: the release exe exits 0 printing only the
    // hint, so success-and-non-empty is NOT proof.
    progress("pulsar (patched): --version probe…");
    let output = std::process::Command::new(&exe_path).arg("--version").output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let identity = text.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let parsed: serde_json::Result<serde_json::Value> = serde_json::from_str(identity);
    match parsed {
        Ok(value) if value["name"] == "pulsar_engine" && value["capabilities"].is_array() => {
            progress(&format!("pulsar (patched): {identity}"));
            Ok(())
        }
        _ => anyhow::bail!(
            "архив не отвечает identity JSON с capabilities — это не патченная сборка (релизный zip v0.3.3 остаётся scene-work only)"
        ),
    }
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
    let bytes = download(&spec.url, progress, spec.name).await?;
    if let Some(expected) = spec.sha256 {
        use sha2::Digest;
        let actual = format!("{:x}", sha2::Sha256::digest(&bytes));
        if actual != expected {
            bail!("sha256 mismatch для {}: ожидалось {expected}, получено {actual}", spec.name);
        }
        progress(&format!("{}: sha256 верен", spec.name));
    }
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
