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

/// One named parameter. The bare-number form is the original v1 wire
/// shape; the ranged form carries the slider domain Open Maker's schema
/// proved out: a parameter without min/max/step is a number no inspector
/// can honestly offer a slider for — the domain would be invented per
/// panel. Untagged serde keeps legacy files byte-stable: a Number writes
/// back as a bare number, a Ranged as the object.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Param {
    Number(f64),
    Ranged {
        value: f64,
        min: f64,
        max: f64,
        #[serde(default)]
        step: Option<f64>,
    },
}

impl Param {
    pub fn value(self) -> f64 {
        match self {
            Param::Number(v) => v,
            Param::Ranged { value, .. } => value,
        }
    }

    /// The slider domain when the parameter declares one. `None` means
    /// the inspector falls back to a derived span — never a pretend truth.
    pub fn range(self) -> Option<(f64, f64, Option<f64>)> {
        match self {
            Param::Number(_) => None,
            Param::Ranged { min, max, step, .. } => Some((min, max, step)),
        }
    }

    /// `value` re-set, preserving the domain — the slider's write path:
    /// dragging a ranged parameter must not strip its range off the file.
    pub fn with_value(self, value: f64) -> Param {
        match self {
            Param::Number(_) => Param::Number(value),
            Param::Ranged { min, max, step, .. } => Param::Ranged { value, min, max, step },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecipe {
    pub format: String,
    /// Named numbers the parts reference as `{name}`. Deterministic
    /// ordering (BTreeMap) keeps generated models stable across saves.
    #[serde(default)]
    pub params: BTreeMap<String, Param>,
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
                // Validate what actually enters the mesh: the f32 values.
                // 1e300 is finite in f64 yet overflows the cast to
                // f32::INFINITY — vertices would be poisoned behind a
                // passing guard.
                let size32 = [size[0] as f32, size[1] as f32, size[2] as f32];
                if size32.iter().any(|s| !(s.is_finite() && *s > 0.0)) {
                    bail!("part '{}' box size must be positive and finite in mesh precision", part.name);
                }
                Ok(box_mesh(size32, name))
            }
            "cylinder" => {
                let radius = self.required(part.name.as_str(), &part.radius, "radius")? as f32;
                let height = self.required(part.name.as_str(), &part.height, "height")? as f32;
                if !(radius.is_finite() && radius > 0.0) || !(height.is_finite() && height > 0.0) {
                    bail!("part '{}' cylinder needs positive radius/height", part.name);
                }
                Ok(cylinder_mesh(radius, height, part.sectors.unwrap_or(24) as usize, name))
            }
            "sphere" => {
                let radius = self.required(part.name.as_str(), &part.radius, "radius")? as f32;
                if !(radius.is_finite() && radius > 0.0) {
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
        let result = self.number_unchecked(value)?;
        // The single-point gate every path funnels through: direct wire
        // values (serde_json rejects overflow literals at parse time, but
        // programmatic construction does not), param substitution, and
        // especially ARITHMETIC — finite inputs like 1e300*1e100 overflow
        // to inf, inf-inf collapses to NaN, and a mesh built from either
        // carries poisoned vertices into the GLB min/max downstream.
        if !result.is_finite() {
            bail!("non-finite number rejected: a finite recipe cannot contain infinity or NaN");
        }
        Ok(result)
    }

    fn number_unchecked(&self, value: &Value) -> Result<f64> {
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
        let base = self
            .params
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("'{text}' references undefined param '{name}'"))?
            .value();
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
    #[test]
    fn ranged_params_roundtrip_and_legacy_numbers_stay_bare() {
        // The wire evolution: a legacy bare number reads AND WRITES as a
        // bare number (byte-stable v1), a ranged param keeps its domain.
        let text = r#"{
            "format": "opaline-model/v1",
            "params": {
                "height": 0.9,
                "width": { "value": 0.4, "min": 0.2, "max": 1.2, "step": 0.05 }
            },
            "parts": []
        }"#;
        let recipe: ModelRecipe = serde_json::from_str(text).unwrap();
        assert_eq!(recipe.params["height"].value(), 0.9);
        assert_eq!(recipe.params["height"].range(), None, "a bare number declares no domain");
        assert_eq!(recipe.params["width"].value(), 0.4);
        assert_eq!(recipe.params["width"].range(), Some((0.2, 1.2, Some(0.05))));

        let written = serde_json::to_string(&recipe).unwrap();
        let raw: Value = serde_json::from_str(&written).unwrap();
        assert_eq!(raw["params"]["height"], serde_json::json!(0.9), "legacy stays bare on write");
        assert_eq!(raw["params"]["width"]["min"], serde_json::json!(0.2), "ranged keeps the domain");

        // The slider's write path: re-setting the value preserves the range.
        let moved = recipe.params["width"].with_value(0.7);
        assert_eq!(moved.range(), Some((0.2, 1.2, Some(0.05))));
        assert_eq!(moved.value(), 0.7);
        // ...and a bare number stays bare after a drag (no invented domain).
        assert!(matches!(recipe.params["height"].with_value(1.1), Param::Number(_)));
    }

    #[test]
    fn ranged_params_drive_generation_the_same_as_bare_numbers() {
        let recipe: ModelRecipe = serde_json::from_str(r#"{
            "format": "opaline-model/v1",
            "params": { "leg": { "value": 0.5, "min": 0.2, "max": 1.0 } },
            "parts": [{
                "name": "leg", "primitive": "box",
                "size": ["{leg}", "{leg}*2", "{leg}"],
                "translation": [0, "{leg}+1", 0]
            }]
        }"#).unwrap();
        let parts = recipe.generate().unwrap();
        assert_eq!(parts.len(), 1);
        assert!((parts[0].translation[1] - 1.5).abs() < 1e-5, "the ranged value substitutes like a bare one");
    }

    /// O8-31 — non-finite numbers are rejected BEFORE a mesh is built.
    /// serde_json saturates `1e400` to f64::INFINITY; a comparison-style
    /// guard (`x <= 0.0`) is FALSE for NaN, so neither the input path
    /// nor the validation path was safe before this fix.
    #[test]
    fn non_finite_numbers_are_rejected_before_any_mesh_is_built() {
        // Direct inf literal in a size field.
        // Research correction to the audit's premise: modern serde_json
        // REJECTS `1e400` at parse time ("number out of range") — direct
        // inf literals cannot arrive over the wire at all, and that parse
        // error IS the honest early rejection. The real exposure is
        // arithmetic overflow INSIDE number(): finite inputs, infinite
        // results. Verify the parse-level fact once so a future serde
        // regression is loud:
        assert!(
            serde_json::from_str::<serde_json::Value>("[1e400]").is_err(),
            "serde_json itself is the first non-finite gate on the wire"
        );

        // Arithmetic overflow through a param: finite inputs, infinite result.
        let overflow: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "params": { "big": 1e300 },
            "parts": [{ "name": "x", "primitive": "cylinder", "radius": "{big}*1e100", "height": 1 }]
        })).unwrap();
        assert!(overflow.generate().is_err(), "finite inputs whose arithmetic overflows are still rejected");

        // inf-inf = NaN through subtraction must not slip through '+'/'-' either.
        let nan_path: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "params": { "big": 1e300 },
            "parts": [{ "name": "x", "primitive": "sphere", "radius": "{big}*1e100-1e400" }]
        })).unwrap();
        assert!(nan_path.generate().is_err(), "the NaN produced mid-arithmetic is caught");

        // Division by a zero divisor stays rejected; division producing
        // inf (tiny divisor, huge base) is now ALSO rejected.
        let inf_division: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "params": { "big": 1e300 },
            "parts": [{ "name": "x", "primitive": "sphere", "radius": "{big}/1e-100" }]
        })).unwrap();
        assert!(inf_division.generate().is_err(), "overflow through division is caught");
    }

    #[test]
    fn finite_in_f64_but_overflowing_f32_is_also_rejected() {
        // 1e300 passes the f64 finite gate honestly — it IS finite — but
        // the mesh is f32 precision, and `1e300 as f32` is infinity. The
        // guard belongs on the values the mesh actually receives.
        let huge: ModelRecipe = serde_json::from_value(serde_json::json!({
            "format": MODEL_FORMAT,
            "parts": [{ "name": "x", "primitive": "box", "size": [1e300, 1, 1] }]
        })).unwrap();
        assert!(huge.generate().is_err(), "f64-finite but f32-overflowing dimensions never enter a mesh");
    }

    #[test]
    fn finite_valid_params_do_not_regress() {
        // The guard form `!(x > 0.0)` must accept exactly what the old
        // form accepted: every positive finite number.
        let recipe: ModelRecipe = serde_json::from_value(table_recipe()).unwrap();
        let parts = recipe.generate().unwrap();
        assert_eq!(parts.len(), 5, "the doc example still generates fully");
        // And every vertex coordinate of every part is finite — the GLB
        // min/max downstream can never become null from these meshes.
        for part in &parts {
            for v in part.mesh.positions.iter().flatten() {
                assert!(v.is_finite(), "every emitted vertex is finite");
            }
        }
    }

    /// params and parts byte-stable.
    #[test]
    fn recipe_roundtrips_through_json() {
        let recipe: ModelRecipe = serde_json::from_value(table_recipe()).unwrap();
        let text = serde_json::to_string(&recipe).unwrap();
        let back: ModelRecipe = serde_json::from_str(&text).unwrap();
        assert_eq!(back.format, MODEL_FORMAT);
        assert_eq!(back.params["leg_count"].value(), 4.0);
        assert_eq!(back.parts.len(), 2);
    }
}
