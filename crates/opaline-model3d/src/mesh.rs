//! Mesh generation and binary glTF 2.0 (GLB) writing — the asset chain's
//! entry point. TextureCraft paints meshes but creates none (measured
//! phase 0): without generation the chain starves. A part is one primitive
//! with its own transform and material slot; a model is a list of parts,
//! serialized as one GLB with one node per part — Pulsar's import
//! auto-populates material slots from the embedded data (measured), and
//! the slot names are the stable handles the GameObject's materials map
//! binds to.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;

/// One mesh in memory: separate attribute arrays (glTF's own layout),
/// f32 throughout, u32 indices.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub name: String,
}

impl Mesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
}

/// One placed part of a model: geometry plus where it sits and which
/// material slot it fills.
#[derive(Debug, Clone)]
pub struct Part {
    pub mesh: Mesh,
    /// Metres, parent frame (the model's origin).
    pub translation: [f32; 3],
    /// Radians about X, Y, Z, applied in that order.
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
    /// The material slot this part fills — stable by name across rebuilds,
    /// which is what keeps Pulsar's material bindings alive.
    pub material_slot: String,
}

/// Axis-aligned box centered on the origin, per-face normals — 24 vertices
/// so each face carries its own normal and UV space. `size` is full extent.
pub fn box_mesh(size: [f32; 3], name: &str) -> Mesh {
    let (hx, hy, hz) = (size[0] / 2.0, size[1] / 2.0, size[2] / 2.0);
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        ([1.0, 0.0, 0.0], [[hx, -hy, -hz], [hx, -hy, hz], [hx, hy, hz], [hx, hy, -hz]]),
        ([-1.0, 0.0, 0.0], [[-hx, -hy, hz], [-hx, -hy, -hz], [-hx, hy, -hz], [-hx, hy, hz]]),
        ([0.0, 1.0, 0.0], [[-hx, hy, -hz], [hx, hy, -hz], [hx, hy, hz], [-hx, hy, hz]]),
        ([0.0, -1.0, 0.0], [[-hx, -hy, hz], [hx, -hy, hz], [hx, -hy, -hz], [-hx, -hy, -hz]]),
        ([0.0, 0.0, 1.0], [[-hx, -hy, hz], [-hx, hy, hz], [hx, hy, hz], [hx, -hy, hz]]),
        ([0.0, 0.0, -1.0], [[hx, -hy, -hz], [hx, hy, -hz], [-hx, hy, -hz], [-hx, -hy, -hz]]),
    ];
    let face_uvs: [[f32; 2]; 4] = [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
    for (normal, corners) in faces {
        let base = positions.len() as u32;
        for (i, corner) in corners.iter().enumerate() {
            positions.push(*corner);
            normals.push(normal);
            uvs.push(face_uvs[i]);
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Mesh { positions, normals, uvs, indices, name: name.into() }
}

/// UV cylinder along Y, centered: `sectors` side quads plus two triangle
/// fans. Side normals are radial, caps are ±Y.
pub fn cylinder_mesh(radius: f32, height: f32, sectors: usize, name: &str) -> Mesh {
    let sectors = sectors.clamp(3, 256);
    let hy = height / 2.0;
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    // Side ring: two vertex rows, duplicated seam vertex for clean UVs.
    for i in 0..=sectors {
        let angle = (i as f32) * std::f32::consts::TAU / sectors as f32;
        let (s, c) = angle.sin_cos();
        let normal = [s, 0.0, c];
        let uv = [i as f32 / sectors as f32, 0.0];
        positions.push([s * radius, -hy, c * radius]);
        normals.push(normal);
        uvs.push(uv);
        positions.push([s * radius, hy, c * radius]);
        normals.push(normal);
        uvs.push([uv[0], 1.0]);
    }
    for i in 0..sectors {
        let a = (i * 2) as u32;
        indices.extend_from_slice(&[a, a + 1, a + 2, a + 1, a + 3, a + 2]);
    }
    // Caps: triangle fans from center vertices.
    for (y, normal, uv_v) in [(-hy, [0.0, -1.0, 0.0], 0.0), (hy, [0.0, 1.0, 0.0], 1.0)] {
        let center = positions.len() as u32;
        positions.push([0.0, y, 0.0]);
        normals.push(normal);
        uvs.push([0.5, 0.5]);
        let ring_base = positions.len() as u32;
        for i in 0..=sectors {
            let angle = (i as f32) * std::f32::consts::TAU / sectors as f32;
            let (s, c) = angle.sin_cos();
            positions.push([s * radius, y, c * radius]);
            normals.push(normal);
            uvs.push([0.5 + 0.5 * s, 0.5 + 0.5 * c * if uv_v > 0.5 { 1.0 } else { -1.0 }]);
        }
        for i in 0..sectors {
            let a = ring_base + i as u32;
            let b = a + 1;
            if uv_v > 0.5 {
                indices.extend_from_slice(&[center, a, b]);
            } else {
                indices.extend_from_slice(&[center, b, a]);
            }
        }
    }
    Mesh { positions, normals, uvs, indices, name: name.into() }
}

/// UV sphere of latitude rows × longitude sectors, centered.
pub fn sphere_mesh(radius: f32, sectors: usize, rings: usize, name: &str) -> Mesh {
    let sectors = sectors.clamp(3, 256);
    let rings = rings.clamp(2, 128);
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    for row in 0..=rings {
        let phi = std::f32::consts::PI * row as f32 / rings as f32;
        let (sp, cp) = phi.sin_cos();
        for col in 0..=sectors {
            let theta = std::f32::consts::TAU * col as f32 / sectors as f32;
            let (st, ct) = theta.sin_cos();
            let normal = [sp * st, cp, sp * ct];
            positions.push([radius * sp * st, radius * cp, radius * sp * ct]);
            normals.push(normal);
            uvs.push([col as f32 / sectors as f32, row as f32 / rings as f32]);
        }
    }
    let stride = (sectors + 1) as u32;
    for row in 0..rings as u32 {
        for col in 0..sectors as u32 {
            let a = row * stride + col;
            indices.extend_from_slice(&[a, a + stride, a + 1, a + 1, a + stride, a + stride + 1]);
        }
    }
    Mesh { positions, normals, uvs, indices, name: name.into() }
}

/// Serialize parts as binary glTF 2.0 (GLB): one buffer, one mesh+node per
/// part, materials named by slot. Materials carry a base color only —
/// real surfaces come from the TextureCraft paint step, which replaces
/// them; the names are what survive.
pub fn write_glb_parts(parts: &[Part], path: &Path) -> Result<()> {
    if parts.is_empty() {
        anyhow::bail!("a model needs at least one part");
    }
    // Bin layout: every attribute array and index list, 4-byte aligned.
    let mut bin: Vec<u8> = Vec::new();
    let push_aligned = |bin: &mut Vec<u8>, bytes: &[u8]| {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        bin.extend_from_slice(bytes);
    };

    let mut buffer_views = Vec::new();
    let mut accessors = Vec::new();
    let accessor_index = |bin: &mut Vec<u8>, views: &mut Vec<Value>, accessors: &mut Vec<Value>, bytes: &[u8], target: u16, count: usize, kind: &str, component: u32| -> u32 {
        let offset = bin.len();
        push_aligned(bin, bytes);
        views.push(json!({
            "buffer": 0,
            "byteOffset": offset,
            "byteLength": bytes.len(),
            "target": target,
        }));
        let index = accessors.len() as u32;
        accessors.push(json!({
            "bufferView": views.len() as u32 - 1,
            "componentType": component,
            "count": count,
            "type": kind,
        }));
        index
    };

    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    let mut materials: Vec<Value> = Vec::new();
    let mut slot_to_material: std::collections::HashMap<String, u32> = std::collections::HashMap::new();

    for (i, part) in parts.iter().enumerate() {
        // glTF requires min/max on POSITION accessors — strict loaders
        // (vork) reject their absence.
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in &part.mesh.positions {
            for axis in 0..3 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
        // An empty position list leaves min/max at ±infinity — and
        // serde_json renders non-finite floats as null, producing a GLB
        // strict loaders reject for a reason nobody can read. Degenerate
        // input gets degenerate-but-valid zero bounds instead.
        if part.mesh.positions.is_empty() {
            min = [0.0; 3];
            max = [0.0; 3];
        }
        let pos_index = accessor_index(
            &mut bin, &mut buffer_views, &mut accessors,
            &flat(&part.mesh.positions.iter().map(|p| *p).collect::<Vec<_>>()[..]),
            34962, part.mesh.positions.len(), "VEC3", 5126,
        );
        accessors[pos_index as usize]["min"] = json!(min);
        accessors[pos_index as usize]["max"] = json!(max);
        let nrm_index = accessor_index(
            &mut bin, &mut buffer_views, &mut accessors,
            &flat(&part.mesh.normals.iter().map(|p| *p).collect::<Vec<_>>()[..]),
            34962, part.mesh.normals.len(), "VEC3", 5126,
        );
        let uv_index = accessor_index(
            &mut bin, &mut buffer_views, &mut accessors,
            &flat2(&part.mesh.uvs.iter().map(|p| *p).collect::<Vec<_>>()[..]),
            34962, part.mesh.uvs.len(), "VEC2", 5126,
        );
        let idx_bytes: Vec<u8> = part.mesh.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
        let idx_index = accessor_index(
            &mut bin, &mut buffer_views, &mut accessors,
            &idx_bytes, 34963, part.mesh.indices.len(), "SCALAR", 5125,
        );

        let material_index = *slot_to_material.entry(part.material_slot.clone()).or_insert_with(|| {
            let index = materials.len() as u32;
            materials.push(json!({
                "name": part.material_slot,
                "pbrMetallicRoughness": { "baseColorFactor": [0.8, 0.8, 0.8, 1.0] },
            }));
            index
        });

        meshes.push(json!({
            "name": part.mesh.name,
            "primitives": [{
                "attributes": { "POSITION": pos_index, "NORMAL": nrm_index, "TEXCOORD_0": uv_index },
                "indices": idx_index,
                "material": material_index,
            }],
        }));
        nodes.push(json!({
            "name": format!("part_{i}_{}", part.mesh.name),
            "mesh": i,
            "translation": part.translation,
            "rotation": quat_from_euler(part.rotation),
            "scale": part.scale,
        }));
    }

    let mut buffer_view_indices = Vec::new();
    for i in 0..buffer_views.len() {
        buffer_view_indices.push(json!(i));
    }
    let gltf = json!({
        "asset": { "version": "2.0", "generator": "opaline-model3d" },
        "scene": 0,
        "scenes": [{ "nodes": (0..nodes.len() as u32).collect::<Vec<_>>() }],
        "nodes": nodes,
        "meshes": meshes,
        "materials": materials,
        "accessors": accessors,
        "bufferViews": buffer_views,
        "buffers": [{ "byteLength": bin.len() }],
    });

    let mut json_bytes = serde_json::to_vec(&gltf).context("serialize glTF JSON")?;
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }
    // GLB container: magic first, then version and the total length, then
    // the JSON chunk and the BIN chunk (each: length, type, payload).
    let total = (12 + 8 + json_bytes.len() + 8 + bin.len()) as u32;
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(path, out).with_context(|| format!("write {}", path.display()))
}

/// Serialize one mesh as a single-part GLB — the box-shaped entry point
/// the chain used before recipes existed.
pub fn write_glb(mesh: &Mesh, path: &Path) -> Result<()> {
    write_glb_parts(
        &[Part {
            mesh: mesh.clone(),
            translation: [0.0; 3],
            rotation: [0.0; 3],
            scale: [1.0; 3],
            material_slot: "body".into(),
        }],
        path,
    )
}

/// Backwards-compatible alias the game3d crate imports under its old name.
pub fn box_mesh_default(size: [f32; 3], name: &str) -> Mesh {
    box_mesh(size, name)
}

fn flat(values: &[[f32; 3]]) -> Vec<u8> {
    values.iter().flat_map(|v| v.iter().flat_map(|f| f.to_le_bytes())).collect()
}

fn flat2(values: &[[f32; 2]]) -> Vec<u8> {
    values.iter().flat_map(|v| v.iter().flat_map(|f| f.to_le_bytes())).collect()
}

/// XYZ radians → quaternion [x, y, z, w], applied X then Y then Z.
fn quat_from_euler(rot: [f32; 3]) -> [f32; 4] {
    let (sx, cx) = (rot[0] * 0.5).sin_cos();
    let (sy, cy) = (rot[1] * 0.5).sin_cos();
    let (sz, cz) = (rot[2] * 0.5).sin_cos();
    [
        sx * cy * cz - cx * sy * sz,
        cx * sy * cz + sx * cy * sz,
        cx * cy * sz - sx * sy * cz,
        cx * cy * cz + sx * sy * sz,
    ]
}

/// Rotate a vector by a quaternion — v′ = q ⊗ v ⊗ q̄ in the efficient
/// two-cross-product form. Kept beside quat_from_euler so the TRS
/// convention lives in exactly one place.
fn quat_rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [qx, qy, qz, qw] = q;
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let qv = [qx, qy, qz];
    let t = {
        let c = cross(qv, v);
        [c[0] * 2.0, c[1] * 2.0, c[2] * 2.0]
    };
    let u = cross(qv, t);
    [
        v[0] + qw * t[0] + u[0],
        v[1] + qw * t[1] + u[1],
        v[2] + qw * t[2] + u[2],
    ]
}

/// The smallest ORIGIN-CENTERED box covering every part of the model in
/// world space — the full TRS (scale, then rotation, then translation,
/// exactly as the glTF writer composes the node transform). This is the
/// fracture input shape: fracture_box cuts around the origin, so the
/// cover is `2·max|world coordinate|` per axis — conservative for
/// off-center models, exact for centered ones. The pre-fix math
/// (`|vertex × scale| × 2`) ignored translation and rotation entirely,
/// so a leg translated out to x=−2.5 fractured into pieces that never
/// reached it.
pub fn world_extent(parts: &[Part]) -> [f64; 3] {
    let mut half = [0.0f64; 3];
    for part in parts {
        let q = quat_from_euler(part.rotation);
        for v in &part.mesh.positions {
            let scaled = [
                v[0] * part.scale[0],
                v[1] * part.scale[1],
                v[2] * part.scale[2],
            ];
            let rotated = quat_rotate(q, scaled);
            for a in 0..3 {
                let world = rotated[a] + part.translation[a];
                half[a] = half[a].max((world as f64).abs());
            }
        }
    }
    [half[0] * 2.0, half[1] * 2.0, half[2] * 2.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_have_the_expected_vertex_counts() {
        assert_eq!(box_mesh([1.0; 3], "b").positions.len(), 24, "6 faces × 4 corners");
        let cyl = cylinder_mesh(0.5, 2.0, 16, "c");
        // 17 seam rows × 2 + 2 centers + 2 rings of 17.
        assert_eq!(cyl.positions.len(), 34 + 2 + 34);
        assert!(cyl.triangle_count() > 0);
        let sph = sphere_mesh(1.0, 16, 8, "s");
        assert_eq!(sph.positions.len(), 9 * 17);
        // Sphere poles share positions but every vertex carries its own UV.
        assert_eq!(sph.normals.len(), sph.positions.len());
    }

    /// The GLB the writer produces must be a real glTF: magic, JSON chunk
    /// parses, and the counts match what went in.
    #[test]
    fn multi_part_glb_roundtrips_structure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models/table.glb");
        let parts = vec![
            Part {
                mesh: box_mesh([1.0, 0.2, 1.0], "top"),
                translation: [0.0, 1.0, 0.0],
                rotation: [0.0; 3],
                scale: [1.0; 3],
                material_slot: "body".into(),
            },
            Part {
                mesh: cylinder_mesh(0.08, 1.0, 12, "leg_a"),
                translation: [0.4, 0.5, 0.4],
                rotation: [0.0; 3],
                scale: [1.0; 3],
                material_slot: "trim".into(),
            },
            Part {
                mesh: cylinder_mesh(0.08, 1.0, 12, "leg_b"),
                translation: [-0.4, 0.5, -0.4],
                rotation: [0.0; 3],
                scale: [1.0; 3],
                material_slot: "trim".into(),
            },
        ];
        write_glb_parts(&parts, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 2, "glTF version 2");
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        assert_eq!(&bytes[16..20], b"JSON");
        let json: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        assert_eq!(json["meshes"].as_array().unwrap().len(), 3, "one mesh per part");
        assert_eq!(json["nodes"].as_array().unwrap().len(), 3);
        assert_eq!(json["materials"].as_array().unwrap().len(), 2, "two distinct slots");
        assert_eq!(json["materials"][0]["name"], "body");
        // The second leg reuses the trim material — slots are by name.
        assert_eq!(json["meshes"][2]["primitives"][0]["material"], json!(1));
        // The declared buffer length matches the BIN chunk exactly (the
        // chunk header sits right after the JSON payload).
        let bin_header = 20 + json_len;
        assert_eq!(&bytes[bin_header + 4..bin_header + 8], b"BIN\0");
        let bin_len = u32::from_le_bytes(bytes[bin_header..bin_header + 4].try_into().unwrap());
        assert_eq!(json["buffers"][0]["byteLength"].as_u64().unwrap(), bin_len as u64);
        assert_eq!(bytes.len(), bin_header + 8 + bin_len as usize, "total container size");
    }

    /// A single-part GLB (the legacy entry point) parses to exactly one
    /// mesh with the box's 24 positions.
    #[test]
    fn single_mesh_glb_stays_valid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("box.glb");
        write_glb(&box_mesh([1.0; 3], "crate"), &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"glTF");
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        assert_eq!(json["meshes"].as_array().unwrap().len(), 1);
        let position_accessor = json["meshes"][0]["primitives"][0]["attributes"]["POSITION"].as_u64().unwrap() as usize;
        assert_eq!(json["accessors"][position_accessor]["count"], 24);
    }

    /// O8-37 regression lock: an empty position list must not emit ±inf
    /// bounds — serde_json renders non-finite floats as null and strict
    /// glTF loaders reject the file for an unreadable reason. Degenerate
    /// input gets degenerate-but-valid zero bounds.
    #[test]
    fn empty_mesh_emits_zero_bounds_not_null() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.glb");
        let empty = Mesh {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
            name: "empty".into(),
        };
        let parts = vec![Part {
            mesh: empty,
            translation: [0.0; 3],
            rotation: [0.0; 3],
            scale: [1.0; 3],
            material_slot: "body".into(),
        }];
        write_glb_parts(&parts, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // JSON chunk: magic(12) + chunk header(8) — parse the document
        // and read the POSITION accessor bounds.
        let json_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let json: serde_json::Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        // Find the POSITION accessor by usage, not by index — accessor
        // order is an implementation detail.
        let pos_accessor = json["meshes"][0]["primitives"][0]["attributes"]["POSITION"].as_u64().unwrap() as usize;
        let min = &json["accessors"][pos_accessor]["min"];
        assert!(min.is_array(), "min must be a real array, never null: {min}");
        assert!(min.as_array().unwrap().iter().all(|v| v.as_f64() == Some(0.0)), "zero bounds expected, got {min}");
    }


    /// O8-33 — world_extent wraps the model through the FULL TRS of every
    /// part. The pre-fix math (`|vertex × scale| × 2`) ignored translation
    /// and rotation entirely: a leg translated to x=−2.5 produced a
    /// fracture box that never covered it.
    #[test]
    fn world_extent_covers_translated_and_rotated_parts() {
        // A unit box at the origin: baseline — centered, unrotated,
        // unscaled. The extent is the box size itself.
        let centered = Part {
            mesh: box_mesh([1.0, 1.0, 1.0], "c"),
            translation: [0.0; 3],
            rotation: [0.0; 3],
            scale: [1.0; 3],
            material_slot: "m".into(),
        };
        let base = world_extent(&[centered.clone()]);
        for a in 0..3 {
            assert!((base[a] - 1.0).abs() < 1e-4, "centered unit box extent is 1: {base:?}");
        }

        // THE pin: the same box translated to x=−2.5. Its world span is
        // x ∈ [−3.0, −2.0] — an origin-centered cover needs extent x ≥ 6.
        // Pre-fix math answers 1.0 (the box's local size) and the
        // fragments never reach the leg.
        let leg = Part {
            translation: [-2.5, 0.0, 0.0],
            ..centered.clone()
        };
        let ext = world_extent(&[leg]);
        assert!(
            ext[0] >= 6.0 - 1e-4,
            "translated part x=−2.5 needs extent x ≥ 6 (world span [−3,−2] mirrored), got {ext:?}"
        );

        // Rotation: a 2×1×1 box rotated 90° about z swaps its x/y spans.
        // The extent must reflect the ROTATED shape, not the local one.
        let rotated = Part {
            mesh: box_mesh([2.0, 1.0, 1.0], "r"),
            translation: [0.0; 3],
            rotation: [0.0, 0.0, std::f32::consts::FRAC_PI_2],
            scale: [1.0; 3],
            material_slot: "m".into(),
        };
        let ext = world_extent(&[rotated]);
        assert!(
            ext[1] >= 2.0 - 1e-3 && ext[0] <= 1.0 + 1e-3,
            "90° rotation about z moves the long axis into y: {ext:?}"
        );

        // Scale composes, not replaces: scaled × translated together.
        let scaled_leg = Part {
            mesh: box_mesh([1.0, 1.0, 1.0], "s"),
            translation: [2.0, 0.0, 0.0],
            rotation: [0.0; 3],
            scale: [2.0, 1.0, 1.0],
            material_slot: "m".into(),
        };
        let ext = world_extent(&[scaled_leg]);
        // world span x ∈ [1.0, 3.0] — cover needs extent x ≥ 6.
        assert!(ext[0] >= 6.0 - 1e-4, "scaled+translated cover: {ext:?}");
    }

}
