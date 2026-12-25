//! Scene sync: the GameObject ↔ Pulsar scene translation layer.
//!
//! Measured wire facts this module encodes (2026-12-25):
//! - spawn takes components with `properties`; the level FILE persists them
//!   as `data` — wire and disk diverge, both translations live here;
//! - StaticMeshComponent carries mesh_asset plus auto-populated material_slots
//!   once the mesh embeds material data — the chain's materials arrive in the
//!   engine with no extra work;
//! - level_editor_save_scene is explicit: spawns live in editor memory until
//!   saved, and the level file is the canonical state — the editor dying
//!   (measured: it does, silently) loses only unsaved minutes, never structure.

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::client::PulsarClient;
use crate::object::GameObject;

/// Spawn a GameObject into the live scene. Returns the engine object id —
/// the handle every later sync operation keys on. The mesh asset path must
/// already be engine-native (the .mesh the import produced), which is the
/// asset graph's output contract.
pub async fn spawn_object(client: &PulsarClient, object: &GameObject, mesh_asset: Option<&str>, position: [f64; 3]) -> Result<String> {
    let mut components = Vec::new();
    if let Some(mesh) = mesh_asset {
        components.push(json!({
            "class_name": "StaticMeshComponent",
            "enabled": true,
            // Measured: the wire key is `properties` — `data` is rejected
            // even though the level file persists under that very name.
            "properties": { "mesh_asset": mesh },
        }));
    }
    let result = client
        .spawn_mesh_object(object.name(), position, components)
        .await
        .with_context(|| format!("spawn {}", object.name()))?;
    result
        .get("created_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("spawn returned no created_id: {result}"))
}

/// Translate a GameObject's material override into the wire component, when
/// the object carries one — the inspector's surface edits ride this path.
pub fn material_override_component(base_color: [f64; 4], metallic: f64, roughness: f64) -> Value {
    json!({
        "class_name": "MaterialOverrideComponent",
        "enabled": true,
        "properties": {
            "base_color": base_color,
            "metallic": metallic,
            "roughness": roughness,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_override_uses_the_wire_shape() {
        let c = material_override_component([0.6, 0.3, 0.15, 1.0], 0.0, 0.8);
        assert_eq!(c["class_name"], "MaterialOverrideComponent");
        // the wire key — not the file's `data`
        assert!(c.get("properties").is_some());
        assert!(c.get("data").is_none());
        assert_eq!(c["properties"]["roughness"], 0.8);
    }
}
