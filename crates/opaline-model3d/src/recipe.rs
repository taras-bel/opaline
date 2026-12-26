//! The model recipe: geometry as a declarative document, not vertices.
//!
//! `opaline-model/v1` — what the agent writes and the inspector edits.
//! Deliberately small for v1: primitives with transforms and arrays, plus
//! `{param}` placeholders for variations (one recipe, ten crates). Values
//! may be numbers or the string forms `{name}`, `{name}*k`, `{name}/k`,
//! `{name}+k`, `{name}-k` — a single operation, no expression language:
//! a half-working DSL is worse than none. Booleans/fracture arrive via the
//! vork path or later increments; the doc's §6 scope grows by recipe ops,
//! not by syntax.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

use crate::mesh::{box_mesh, cylinder_mesh, sphere_mesh, Mesh, Part};

pub const MODEL_FORMAT: &str = "opaline-model/v1";

/// The total-parts ceiling: an array mistyping `{count}` must not file the
/// disk with a ten-thousand-leg table.
pub const MAX_PARTS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecipe {
    pub format: String,
    /// Named numbers the parts reference as `{name}`. Deterministic
    /// ordering (BTreeMap) keeps generated models stable across saves.
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    #[serde(default)]
    pub parts: Vec<RecipePart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipePart {
    pub name: String,
    /// `box` | `cylinder` | `sphere`
    pub primitive: String,
    /// Box full extent.
    #[serde(default)]
    pub size: Option<Value>,
    /// Cylinder/sphere radius.
    #[serde(default)]
    pub radius: Option<Value>,
    /// Cylinder height (box uses `size`).
    #[serde(default)]
    pub height: Option<Value>,
    #[serde(default)]
    pub sectors: Option<u32>,
    #[serde(default)]
    pub rings: Option<u32>,
    /// Metres, model frame.
    #[serde(default)]
    pub translation: Option<Value>,
    /// Radians XYZ.
    #[serde(default)]
    pub rotation: Option<Value>,
    #[serde(default)]
    pub scale: Option<Value>,
    /// The material slot this part fills; default "body".
    #[serde(default)]
    pub slot: Option<String>,
    /// Repeat this part `count` times, stepping by `offset` per copy.
    #[serde(default)]
    pub array: Option<RecipeArray>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipeArray {
    pub count: Value,
    /// Metres added per copy.
    #[serde(default)]
    pub offset: [f64; 3],
}

impl ModelRecipe {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let recipe: Self = serde_json::from_str(&text)
            .with_context(|| format!("parse model recipe {}", path.display()))?;
        if recipe.format != MODEL_FORMAT {
            bail!("{}: format '{}' is not {MODEL_FORMAT}", path.display(), recipe.format);
        }
        Ok(recipe)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
    }

    /// Expand the recipe into placed parts. `params` here are the recipe's
    /// own; a caller may layer overrides (the inspector's variation
    /// sliders) on top by merging before calling.
    pub fn generate(&self) -> Result<Vec<Part>> {
        let mut parts = Vec::new();
        for part in &self.parts {
            let mesh = self.part_mesh(part)?;
            let slot = part.slot.clone().unwrap_or_else(|| "body".into());
            let translation = part.translation.as_ref().map(|v| self.vec3(v)).transpose()?.unwrap_or([0.0; 3]);
            let rotation = part.rotation.as_ref().map(|v| self.vec3(v)).transpose()?.unwrap_or([0.0; 3]).map(|r| r as f32);
            let scale = part.scale.as_ref().map(|v| self.vec3(v)).transpose()?.unwrap_or([1.0; 3]).map(|s| s as f32);
            match &part.array {
                Some(array) => {
                    let count = self.number(&array.count)? as usize;
                    if count == 0 || count > MAX_PARTS || parts.len() + count > MAX_PARTS {
                        bail!("part '{}' array count {count} is out of the 1..{MAX_PARTS} budget", part.name);
                    }
                    for copy in 0..count {
                        let step = [copy as f64 * array.offset[0], copy as f64 * array.offset[1], copy as f64 * array.offset[2]];
                        parts.push(Part {
                            mesh: rename_mesh(&mesh, &part.name, copy),
                            translation: [
                                (translation[0] + step[0]) as f32,
                                (translation[1] + step[1]) as f32,
                                (translation[2] + step[2]) as f32,
                            ],
                            rotation,
                            scale,
                            material_slot: slot.clone(),
                        });
                    }
                }
                None => {
                    if parts.len() >= MAX_PARTS {
                        bail!("the recipe exceeds the {MAX_PARTS}-part budget");
                    }
                    parts.push(Part {
                        mesh,
                        translation: [translation[0] as f32, translation[1] as f32, translation[2] as f32],
                        rotation,
                        scale,
                        material_slot: slot,
                    });
                }
            }
        }
        if parts.is_empty() {
            bail!("the recipe declares no parts");
        }
        Ok(parts)
    }

    fn part_mesh(&self, part: &RecipePart) -> Result<Mesh> {
        let name = part.name.as_str();
        match part.primitive.as_str() {
            "box" => {
                let size = match &part.size {
                    Some(v) => self.vec3(v)?,
                    None => [1.0; 3],
                };
                if size.iter().any(|s| *s <= 0.0) {
                    bail!("part '{}' box size must be positive", part.name);
                }
                Ok(box_mesh([size[0] as f32, size[1] as f32, size[2] as f32], name))
            }
            "cylinder" => {
                let radius = self.required(part.name.as_str(), &part.radius, "radius")? as f32;
                let height = self.required(part.name.as_str(), &part.height, "height")? as f32;
                if radius <= 0.0 || height <= 0.0 {
                    bail!("part '{}' cylinder needs positive radius/height", part.name);
                }
                Ok(cylinder_mesh(radius, height, part.sectors.unwrap_or(24) as usize, name))
            }
            "sphere" => {
                let radius = self.required(part.name.as_str(), &part.radius, "radius")? as f32;
                if radius <= 0.0 {
                    bail!("part '{}' sphere needs a positive radius", part.name);
                }
                Ok(sphere_mesh(radius, part.sectors.unwrap_or(24) as usize, part.rings.unwrap_or(12) as usize, name))
            }
            other => bail!("part '{}': unknown primitive '{other}' (box | cylinder | sphere)", part.name),
        }
    }

    fn required(&self, part: &str, value: &Option<Value>, field: &str) -> Result<f64> {
        value
            .as_ref()
            .map(|v| self.number(v))
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("part '{part}' is missing required `{field}`"))
    }

    /// A number or a `{param}`-shaped string: braces wrap the NAME, an
    /// optional single operation follows outside (`{height}*6`,
    /// `{top}/2`, `{pad}+0.5`).
    fn number(&self, value: &Value) -> Result<f64> {
        if let Some(n) = value.as_f64() {
            return Ok(n);
        }
        let Some(text) = value.as_str() else {
            bail!("expected a number or a \"{{param}}\" string, got {value}");
        };
        let Some(rest) = text.strip_prefix('{') else {
            bail!("'{text}' is neither a number nor a \"{{param}}\" string");
        };
        let Some(close) = rest.find('}') else {
            bail!("'{text}': the '{{param}}' braces are never closed");
        };
        let name = &rest[..close];
        let tail = &rest[close + 1..];
        let base = *self
            .params
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("'{text}' references undefined param '{name}'"))?;
        let Some(op) = tail.chars().next() else {
            return Ok(base);
        };
        let Some(k) = tail[1..].trim().parse::<f64>().ok() else {
            bail!("'{text}': '{tail}' is not a supported operation (only *k /k +k -k)");
        };
        Ok(match op {
            '*' if k.is_finite() => base * k,
            '/' if k != 0.0 => base / k,
            '+' => base + k,
            '-' => base - k,
            _ => bail!("'{text}': '{tail}' is not a supported operation (only *k /k +k -k, no zero division)"),
        })
    }

    fn vec3(&self, value: &Value) -> Result<[f64; 3]> {
        let items = value
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("expected a 3-number array, got {value}"))?;
        if items.len() != 3 {
            bail!("expected a 3-number array, got {} items", items.len());
        }
        Ok([self.number(&items[0])?, self.number(&items[1])?, self.number(&items[2])?])
    }
}

fn rename_mesh(mesh: &Mesh, part_name: &str, copy: usize) -> Mesh {
    let mut mesh = mesh.clone();
    mesh.name = if copy == 0 { part_name.to_owned() } else { format!("{part_name}_{copy}") };
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_recipe() -> Value {
        serde_json::json!({
            "format": MODEL_FORMAT,
            "params": { "top_height": 0.15, "leg_count": 4 },
            "parts": [
                { "name": "top", "primitive": "box", "size": [1.2, "{top_height}", 0.8],
                  "translation": [0, "{top_height}/2", 0], "slot": "body" },
                { "name": "leg", "primitive": "cylinder", "radius": 0.06, "height": "{top_height}*6",
                  "translation": [0.5, 0.45, 0.35],
                  "array": { "count": "{leg_count}", "offset": [-1.0, 0, -0.7] },
                  "slot": "trim" }
            ]
        })
    }

    #[test]
    fn doc_example_recipe_generates_every_part_with_params() {
        let recipe: ModelRecipe = serde_json::from_value(table_recipe()).unwrap();
        let parts = recipe.generate().unwrap();
        assert_eq!(parts.len(), 5, "top + four legs");
        assert_eq!(parts[0].material_slot, "body");
        assert_eq!(parts[4].material_slot, "trim");
        // "{top_height}*6" = 0.9 m legs; leg copies step by the offset.
        assert!((parts[0].translation[1] - 0.075).abs() < 1e-5);
        assert!((parts[4].translation[0] - (0.5 - 3.0)).abs() < 1e-5, "copy 3 sits 3×offset away");
        assert_eq!(parts[4].mesh.name, "leg_3");
    }

    #[test]
    fn underspecified_and_hostile_recipes_fail_honestly() {
        let unknown_primitive: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "parts": [{ "name": "x", "primitive": "torus" }]
        })).unwrap();
        assert!(unknown_primitive.generate().is_err());

        let undefined_param: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "parts": [{ "name": "x", "primitive": "box", "size": ["{missing}", 1, 1] }]
        })).unwrap();
        let err = format!("{:#}", undefined_param.generate().unwrap_err());
        assert!(err.contains("undefined param 'missing'"), "{err}");

        let array_flood: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "params": { "n": 100000 },
            "parts": [{ "name": "x", "primitive": "box",
                        "array": { "count": "{n}", "offset": [1, 0, 0] } }]
        })).unwrap();
        assert!(array_flood.generate().is_err(), "the parts budget stops a flood");
    }

    /// The recipe's shape is the agent-facing contract: roundtrip keeps
    /// params and parts byte-stable.
    #[test]
    fn recipe_roundtrips_through_json() {
        let recipe: ModelRecipe = serde_json::from_value(table_recipe()).unwrap();
        let text = serde_json::to_string(&recipe).unwrap();
        let back: ModelRecipe = serde_json::from_str(&text).unwrap();
        assert_eq!(back.format, MODEL_FORMAT);
        assert_eq!(back.params["leg_count"], 4.0);
        assert_eq!(back.parts.len(), 2);
    }
}
