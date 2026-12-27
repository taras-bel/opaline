//! The design system package: the unit of brand a design project rides
//! on. The package shape follows the OpenDesign contract (nexu-io/open-
//! design, Apache-2.0 — the idea adopted, the implementation ours):
//! prose written FOR the agent, a token stylesheet as the single source
//! of truth, provenance declared, optional rich files behind the
//! manifest.
//!
//! Layout on disk:
//!
//! ```text
//! design-systems/<slug>/
//!   manifest.json      format, id, name, category, source, files
//!   DESIGN.md          the system's prose — written FOR the agent
//!   tokens.css         the :root contract — pasted into apps verbatim
//!   components.html    optional fixture using only var(--…) refs
//!   USAGE.md           optional — how to apply the components in a real app
//!   tailwind-v4.css    optional — token mapping for tailwind v4 projects
//!   preview/           gallery preview pages
//! ```
//!
//! The gallery gate: a system that fails validation does not load. Bad
//! tokens are not a degraded system, they are no system — because every
//! artifact built on them inherits the breakage silently.

use crate::tokens::{validate_component_references, validate_tokens};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MANIFEST_FILE: &str = "manifest.json";
pub const FORMAT: &str = "opaline-design-system/v1";

/// Where a system came from. Provenance is machinery-injected, not
/// recalled — the catalog shows it, and a brand-referencing package that
/// pretends to be official is caught at the manifest, not in the gallery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemSource {
    /// "bundled" (ships with opaline) | "user" (dropped into the user
    /// design-systems dir) | "imported".
    #[serde(rename = "type")]
    pub kind: String,
    /// The origin string — repo URL or "opaline bundled".
    #[serde(default)]
    pub origin: String,
}

/// The file map: what this package calls its contract files. Defaults
/// match the canonical layout, so hand-written manifests stay short and
/// imports can relocate files freely.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemFiles {
    #[serde(default = "default_design")]
    pub design: String,
    #[serde(default = "default_tokens")]
    pub tokens: String,
    #[serde(default)]
    pub components: Option<String>,
    #[serde(default)]
    pub usage: Option<String>,
    #[serde(default)]
    pub tailwind: Option<String>,
}

fn default_design() -> String {
    "DESIGN.md".into()
}

fn default_tokens() -> String {
    "tokens.css".into()
}

impl Default for SystemFiles {
    fn default() -> Self {
        SystemFiles {
            design: default_design(),
            tokens: default_tokens(),
            components: Some("components.html".into()),
            usage: None,
            tailwind: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemManifest {
    /// "opaline-design-system/v1". Absent in legacy packages — treated as
    /// v0 with the canonical file names, so a user's hand-made package
    /// keeps loading across the upgrade.
    #[serde(default)]
    pub format: String,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: Option<SystemSource>,
    #[serde(default)]
    pub files: SystemFiles,
    /// Preview pages relative to the package dir — the gallery renders
    /// these as the system's face.
    #[serde(default)]
    pub preview: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DesignSystem {
    pub dir: PathBuf,
    pub manifest: SystemManifest,
    pub design_md: String,
    pub tokens_css: String,
    /// The component fixture — optional since v1: OpenDesign packages
    /// carry rich files behind the manifest, and a token-only system is
    /// still a usable brand for an app scaffold. The GALLERY note below
    /// is the quality gate for what ships bundled.
    pub components_html: Option<String>,
    /// How to apply the system in a real codebase — composed into app
    /// prompts (the scaffold contract cites it by name).
    pub usage_md: Option<String>,
    /// Pre-derived tailwind v4 token mapping, when the package ships one.
    pub tailwind_css: Option<String>,
}

impl DesignSystem {
    /// Load and validate. Errors list EVERY violation — fixing one at a
    /// time is the waterfall of frustration, so validation is a report,
    /// not a first-failure abort.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let manifest_text = std::fs::read_to_string(dir.join(MANIFEST_FILE))
            .map_err(|_| anyhow::anyhow!("{}: no {MANIFEST_FILE}", dir.display()))?;
        let manifest: SystemManifest = serde_json::from_str(&manifest_text)?;
        if !manifest.format.is_empty() && manifest.format != FORMAT {
            anyhow::bail!(
                "{}: manifest format '{}' is not supported (expected {FORMAT})",
                dir.display(),
                manifest.format
            );
        }
        let files = manifest.files.clone();
        let design_md = std::fs::read_to_string(dir.join(&files.design)).map_err(|_| {
            anyhow::anyhow!(
                "{}: no {} — the prose is the agent's instruction, not optional",
                dir.display(),
                files.design
            )
        })?;
        let tokens_css = std::fs::read_to_string(dir.join(&files.tokens))
            .map_err(|_| anyhow::anyhow!("{}: no {}", dir.display(), files.tokens))?;

        let components_html = match &files.components {
            Some(name) => Some(
                std::fs::read_to_string(dir.join(name)).map_err(|_| {
                    anyhow::anyhow!(
                        "{}: manifest declares {name} but it is missing",
                        dir.display()
                    )
                })?,
            ),
            None => None,
        };
        let usage_md = match &files.usage {
            Some(name) => Some(std::fs::read_to_string(dir.join(name)).map_err(|_| {
                anyhow::anyhow!("{}: manifest declares {name} but it is missing", dir.display())
            })?),
            None => None,
        };
        let tailwind_css = match &files.tailwind {
            Some(name) => Some(std::fs::read_to_string(dir.join(name)).map_err(|_| {
                anyhow::anyhow!("{}: manifest declares {name} but it is missing", dir.display())
            })?),
            None => None,
        };

        let mut problems: Vec<String> = validate_tokens(&tokens_css).iter().map(|v| v.to_string()).collect();
        if let Some(components) = &components_html {
            for undeclared in validate_component_references(components, &tokens_css, &manifest.id) {
                problems.push(format!("components reference {undeclared} which tokens.css never declares"));
            }
        }
        if !problems.is_empty() {
            anyhow::bail!(
                "design system '{}' fails the contract:\n  - {}",
                manifest.id,
                problems.join("\n  - ")
            );
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            manifest,
            design_md,
            tokens_css,
            components_html,
            usage_md,
            tailwind_css,
        })
    }

    /// The paste-block: the exact text an app's token stylesheet must
    /// contain. Extracted, not the whole file — comments and formatting
    /// outside :root are authoring noise, not contract.
    pub fn root_block(&self) -> String {
        let css = &self.tokens_css;
        let Some(start) = css.find(":root") else {
            return css.clone();
        };
        let Some(open) = css[start..].find('{') else {
            return css.clone();
        };
        let body_start = start + open + 1;
        let end = css[body_start..].find('}').map(|e| body_start + e).unwrap_or(css.len());
        format!(":root {{\n{}\n}}", css[body_start..end].trim())
    }
}

/// The inventory a prompt composer cites: what components the fixture
/// demonstrates, extracted as the class names in use. Compact — the
/// composer needs the agent to know what EXISTS, not to re-read the
/// whole fixture unless selectors matter.
pub fn component_inventory(components_html: &str) -> Vec<String> {
    let mut classes: Vec<String> = Vec::new();
    let mut rest = components_html;
    while let Some(pos) = rest.find("class=\"") {
        rest = &rest[pos + 7..];
        let Some(end) = rest.find('"') else { break };
        for cls in rest[..end].split_whitespace() {
            if !classes.contains(&cls.to_string()) {
                classes.push(cls.to_string());
            }
        }
        rest = &rest[end..];
    }
    classes.sort();
    classes
}
