//! The studio project: a directory on disk whose `studio.json` declares
//! what it is. Files in the project are the canonical deliverable — the
//! studio edits and verifies them, it never becomes their owner. A
//! project readable only inside the studio is a lock-in, not a project.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MANIFEST_FILE: &str = "studio.json";
pub const FORMAT: &str = "opaline-studio/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectKind {
    /// A design prototype — HTML artifact iterating toward a brief.
    DesignPrototype,
    /// A design system under construction (brand-extract output lands here).
    DesignSystem,
    /// A game — playable HTML/JS with the hook contract.
    Game,
    /// A video — `timeline.json` compiled to ffmpeg by opaline-video.
    Video,
    /// A native 3D game — Pulsar-Native inside the workspace's hidden tree,
    /// the asset chain (MaterialCraft/TextureCraft/SoundCraft/EffectCraft)
    /// driving object production. Distinct from `Game`, which stays the
    /// HTML/JS hook-contract kind.
    Game3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectStatus {
    Draft,
    /// Verification passed — the meaning of "passed" is the domain's
    /// contract, never the user saying so.
    Ready,
    Published,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectManifest {
    pub format: String,
    pub kind: ProjectKind,
    pub name: String,
    /// Template id this project was instantiated from, when it was — the
    /// lineage matters for remix provenance.
    #[serde(default)]
    pub template: Option<String>,
    /// Active design system id — design projects carry one, games may.
    #[serde(default)]
    pub design_system: Option<String>,
    /// The opaline agent session driving this project — a project and its
    /// conversation are one continuous thing, resuming is the default.
    #[serde(default)]
    pub agent_session: Option<String>,
    #[serde(default = "default_status")]
    pub status: ProjectStatus,
    /// Domain-specific payload the studio core does not interpret — the
    /// game remix state, the design brief. Opaque here, typed in the
    /// domain crates.
    #[serde(default)]
    pub domain: serde_json::Value,
}

fn default_status() -> ProjectStatus {
    ProjectStatus::Draft
}

impl ProjectManifest {
    pub fn new(kind: ProjectKind, name: impl Into<String>) -> Self {
        Self {
            format: FORMAT.into(),
            kind,
            name: name.into(),
            template: None,
            design_system: None,
            agent_session: None,
            status: ProjectStatus::Draft,
            domain: serde_json::json!({}),
        }
    }
}

/// A project is the manifest plus the directory it governs.
#[derive(Debug, Clone)]
pub struct StudioProject {
    pub root: PathBuf,
    pub manifest: ProjectManifest,
}

impl StudioProject {
    /// Create a new project directory. Fails if the directory is
    /// non-empty — instantiating over someone's files is how templates
    /// become data loss.
    pub fn create(root: &Path, manifest: ProjectManifest) -> anyhow::Result<Self> {
        if root.exists() && std::fs::read_dir(root)?.next().is_some() {
            anyhow::bail!("project root {} is not empty — refusing to instantiate over existing files", root.display());
        }
        std::fs::create_dir_all(root)?;
        let project = Self { root: root.to_path_buf(), manifest };
        project.save()?;
        Ok(project)
    }

    pub fn open(root: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(root.join(MANIFEST_FILE))
            .map_err(|_| anyhow::anyhow!("{} has no {MANIFEST_FILE} — not a studio project", root.display()))?;
        let manifest: ProjectManifest = serde_json::from_str(&text)?;
        if manifest.format != FORMAT {
            anyhow::bail!("unsupported studio format '{}' — this build speaks {FORMAT}", manifest.format);
        }
        Ok(Self { root: root.to_path_buf(), manifest })
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let text = serde_json::to_string_pretty(&self.manifest)?;
        std::fs::write(self.root.join(MANIFEST_FILE), text)?;
        Ok(())
    }

    /// A path inside the project, refusing escape. Template instantiation
    /// and agent writes both go through here — traversal into the user's
    /// home directory is not a feature.
    pub fn path(&self, rel: &str) -> anyhow::Result<PathBuf> {
        let rel_path = Path::new(rel);
        if absolute_on_any_platform(rel) || rel_path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            anyhow::bail!("path '{rel}' escapes the project — only forward relative paths are legal");
        }
        Ok(self.root.join(rel_path))
    }

    /// Copy seed files from a template directory into the project,
    /// skipping the manifest files that describe the template itself.
    /// Returns the relative paths written — instantiation is auditable.
    pub fn seed_from(&self, template_dir: &Path, skip: &[&str]) -> anyhow::Result<Vec<String>> {
        let mut written = Vec::new();
        copy_tree(template_dir, template_dir, &self.root, skip, &mut written)?;
        Ok(written)
    }
}

/// Absolute in ANY path dialect, not the host's: `/foo`, `C:\foo`, `C:/foo`,
/// `\\unc`. `Path::is_absolute` judges by the host platform, so `C:/abs` is
/// "relative" on linux — but an agent that writes it means an absolute path,
/// and silently joining it into the project as a directory literally named
/// `C:` is garbage, not containment. Refusal is honest on every OS. (First
/// CI burn-down finding: the traversal test pins windows syntax deliberately.)
fn absolute_on_any_platform(p: &str) -> bool {
    if p.starts_with('/') || p.starts_with("\\\\") {
        return true;
    }
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn copy_tree(base: &Path, dir: &Path, dest: &Path, skip: &[&str], written: &mut Vec<String>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if skip.iter().any(|s| *s == name) {
            continue;
        }
        let target = dest.join(&name);
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_tree(base, &entry.path(), &target, skip, written)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
            let rel = target.strip_prefix(dest).unwrap_or(&target).display().to_string();
            written.push(rel);
        }
    }
    Ok(())
}

/// Scan a directory for projects — the gallery of the user's work.
pub fn scan_projects(root: &Path) -> Vec<StudioProject> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if let Ok(p) = StudioProject::open(&entry.path()) {
                out.push(p);
            }
        }
    }
    out.sort_by_key(|p| p.manifest.name.clone());
    out
}
