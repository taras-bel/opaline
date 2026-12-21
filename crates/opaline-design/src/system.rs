//! The design system package: the unit of brand a design project rides
//! on. Layout on disk:
//!
//! ```text
//! design-systems/<slug>/
//!   manifest.json      id, name, category, preview pages
//!   DESIGN.md          the system's prose — written FOR the agent
//!   tokens.css         the :root contract — pasted into artifacts verbatim
//!   components.html    self-contained fixture using only var(--…) refs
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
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
    pub components_html: String,
}

impl DesignSystem {
    /// Load and validate. Errors list EVERY violation — fixing one at a
    /// time is the waterfall of frustration, so validation is a report,
    /// not a first-failure abort.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let manifest_text = std::fs::read_to_string(dir.join(MANIFEST_FILE))
            .map_err(|_| anyhow::anyhow!("{}: no {MANIFEST_FILE}", dir.display()))?;
        let manifest: SystemManifest = serde_json::from_str(&manifest_text)?;
        let design_md = std::fs::read_to_string(dir.join("DESIGN.md"))
            .map_err(|_| anyhow::anyhow!("{}: no DESIGN.md — the prose is the agent's instruction, not optional", dir.display()))?;
        let tokens_css = std::fs::read_to_string(dir.join("tokens.css"))
            .map_err(|_| anyhow::anyhow!("{}: no tokens.css", dir.display()))?;
        let components_html = std::fs::read_to_string(dir.join("components.html"))
            .map_err(|_| anyhow::anyhow!("{}: no components.html — a system without components is a palette, not a system", dir.display()))?;

        let mut problems: Vec<String> = validate_tokens(&tokens_css).iter().map(|v| v.to_string()).collect();
        for undeclared in validate_component_references(&components_html, &tokens_css, &manifest.id) {
            problems.push(format!("components.html references {undeclared} which tokens.css never declares"));
        }
        if !problems.is_empty() {
            anyhow::bail!(
                "design system '{}' fails the contract:\n  - {}",
                manifest.id,
                problems.join("\n  - ")
            );
        }
        Ok(Self { dir: dir.to_path_buf(), manifest, design_md, tokens_css, components_html })
    }

    /// The paste-block: the exact text an artifact's first <style> must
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
