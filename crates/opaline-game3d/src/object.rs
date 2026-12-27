//! The GameObject: the unit of work in the unified editor.
//!
//! One `.object.json` binds every aspect of a thing in the world — model,
//! materials, surface, physics, destruction, audio, behavior — without
//! copying any of their contents. The asset graph reads this file and
//! builds the GLB, the materials, the colliders, the fragments and the
//! Pulsar class. The level stores a class reference plus per-instance
//! overrides, never a copy: the prefab discipline.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const OBJECT_FORMAT: &str = "opaline-object/v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameObject {
    pub format: String,
    pub id: String,
    /// Path to the model recipe (`*.model.json`) — procedural generation
    /// parameters, not a mesh. The mesh is a build output, not a source.
    #[serde(default)]
    pub model: Option<String>,
    /// Material slot → material recipe id. Slots are the mesh's own
    /// material slots; missing slots fall back to the model default.
    #[serde(default)]
    pub materials: BTreeMap<String, String>,
    #[serde(default)]
    pub surface: Option<Surface>,
    #[serde(default)]
    pub physics: Option<Physics>,
    #[serde(default)]
    pub destruction: Option<Destruction>,
    #[serde(default)]
    pub audio: BTreeMap<String, String>,
    /// Rust behavior class paths (`crate::pickup::Pickup`) — source lives
    /// in the project's src/, never in this file.
    #[serde(default)]
    pub behavior: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Surface {
    /// The TextureCraft project painting this object's surfaces.
    pub project: String,
    /// Wear/aging driven parametrically — the inspector slider writes here,
    /// the graph rebakes on release.
    #[serde(default)]
    pub wear: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Physics {
    #[serde(default = "default_mass")]
    pub mass: f64,
    /// `auto` derives colliders from the mesh at build time; anything else
    /// names a hand-authored shape. `auto` is the default because the
    /// measured Pulsar mesh-collider support is thin — primitive fitting is
    /// our own machinery.
    #[serde(default = "default_collider")]
    pub collider: String,
    #[serde(default)]
    pub interactive: bool,
}

fn default_mass() -> f64 {
    1.0
}

fn default_collider() -> String {
    "auto".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Destruction {
    /// Fragmentation preset (wood, glass, stone…) — chooses the fracture
    /// parameters and the default audio bindings.
    pub preset: String,
    #[serde(default = "default_pieces")]
    pub pieces: u32,
    /// Impulse threshold in newton-seconds before the object fractures.
    #[serde(default = "default_strength")]
    pub strength: f64,
    /// The engine-native fragment mesh the chain imports (`assets/
    /// <name>_fragments.mesh`); filled by the chain, read by the
    /// Destructible actor. Serialized forward/backward compatibly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragments_mesh: Option<String>,
}

fn default_pieces() -> u32 {
    16
}

fn default_strength() -> f64 {
    300.0
}

impl GameObject {
    /// Display name — the id is the name in v1: objects are files, and the
    /// filename is already the human handle.
    pub fn name(&self) -> &str {
        &self.id
    }

    pub fn new(id: &str) -> Self {
        Self {
            format: OBJECT_FORMAT.into(),
            id: id.into(),
            model: None,
            materials: BTreeMap::new(),
            surface: None,
            physics: None,
            destruction: None,
            audio: BTreeMap::new(),
            behavior: Vec::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let object: Self = serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        if object.format != OBJECT_FORMAT {
            anyhow::bail!("{}: format '{}' is not {OBJECT_FORMAT}", path.display(), object.format);
        }
        Ok(object)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
    }

    /// The aspect list this object actually carries — the inspector renders
    /// exactly these sections, never a fixed superset.
    pub fn aspects(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.model.is_some() {
            out.push("model");
        }
        if !self.materials.is_empty() {
            out.push("materials");
        }
        if self.surface.is_some() {
            out.push("surface");
        }
        if self.physics.is_some() {
            out.push("physics");
        }
        if self.destruction.is_some() {
            out.push("destruction");
        }
        if !self.audio.is_empty() {
            out.push("audio");
        }
        if !self.behavior.is_empty() {
            out.push("behavior");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_example_roundtrips() {
        // The exact shape the design document specifies — the format is a
        // contract with the doc, drift here is drift everywhere.
        let raw = serde_json::json!({
            "format": "opaline-object/v1",
            "id": "crate_01",
            "model": "art/models/crate.model.json",
            "materials": { "body": "rusty_metal", "trim": "dark_wood" },
            "surface": { "project": "art/textures/crate.tcraft", "wear": 0.4 },
            "physics": { "mass": 18, "collider": "auto" },
            "destruction": { "preset": "wood", "pieces": 24, "strength": 600 },
            "audio": { "hit": "wood_hit", "break": "wood_break" },
            "behavior": ["crate::pickup::Pickup"]
        });
        let object: GameObject = serde_json::from_value(raw).unwrap();
        assert_eq!(object.id, "crate_01");
        assert_eq!(object.materials["body"], "rusty_metal");
        assert_eq!(object.destruction.as_ref().unwrap().pieces, 24);
        assert_eq!(object.surface.as_ref().unwrap().wear, 0.4);
        let aspects = object.aspects();
        assert_eq!(aspects.len(), 7, "every bound aspect shows in the inspector");
    }

    #[test]
    fn sparse_object_has_defaults_not_errors() {
        let object: GameObject = serde_json::from_value(serde_json::json!({
            "format": "opaline-object/v1",
            "id": "rock"
        }))
        .unwrap();
        assert!(object.aspects().is_empty(), "an unadorned object renders no aspect sections");
        let roundtrip = serde_json::to_string(&object).unwrap();
        let again: GameObject = serde_json::from_str(&roundtrip).unwrap();
        assert_eq!(again.id, "rock");
    }

    #[test]
    fn save_load_preserves_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("objects").join("crate.object.json");
        let mut object = GameObject::new("crate");
        object.physics = Some(Physics { mass: 18.0, collider: "auto".into(), interactive: true });
        object.save(&path).unwrap();
        let loaded = GameObject::load(&path).unwrap();
        assert_eq!(loaded.physics.unwrap().mass, 18.0);
        assert!(path.is_file(), "save materialized the nested path");
    }

    #[test]
    fn foreign_format_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.object.json");
        std::fs::write(&path, r#"{"format":"something-else","id":"x"}"#).unwrap();
        assert!(GameObject::load(&path).is_err());
    }
}
