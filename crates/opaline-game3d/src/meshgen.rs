//! Procedural mesh generation + GLB writing — the asset-chain entry point.
//!
//! TextureCraft paints meshes but creates none (measured phase 0): without
//! this module the whole chain starves. Scope here is primitives with correct
//! normals and UVs written as binary glTF 2.0 — the format every consumer in
//! the chain (TextureCraft import, Pulsar import) reads. A generator crate of
//! its own is the documented end state; this module is the seed.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;

/// One mesh in memory: interleaving-free separate attribute arrays, the way
/// glTF wants them. f32 throughout, u32 indices.
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub name: String,
}

/// Axis-aligned box centered on the origin, per-face normals — 24 vertices
/// so each face carries its own normal and UV space. `size` is full extent.
pub fn box_mesh(size: [f32; 3], name: &str) -> Mesh {
    let (hx, hy, hz) = (size[0] / 2.0, size[1] / 2.0, size[2] / 2.0);
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    // Each face: normal, four corners in ccw order seen from outside.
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

/// Serialize as binary glTF 2.0 (GLB): one buffer, one mesh, one primitive,
/// no materials — materials belong to the chain, not the geometry.
pub fn write_glb(mesh: &Mesh, path: &Path) -> Result<()> {
    // Bin layout: positions | normals | uvs | indices, each 4-byte aligned.
    let mut bin: Vec<u8> = Vec::new();
    let mut push_f32s = |data: &[f32], bin: &mut Vec<u8>| {
        for v in data {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    };
    let pos_bytes = mesh.positions.len() * 12;
    let nrm_bytes = mesh.normals.len() * 12;
    let uv_bytes = mesh.uvs.len() * 8;

    let flat_pos: Vec<f32> = mesh.positions.iter().flatten().copied().collect();
    let flat_nrm: Vec<f32> = mesh.normals.iter().flatten().copied().collect();
    let flat_uv: Vec<f32> = mesh.uvs.iter().flatten().copied().collect();
    push_f32s(&flat_pos, &mut bin);
    push_f32s(&flat_nrm, &mut bin);
    push_f32s(&flat_uv, &mut bin);
    let idx_offset = bin.len();
    for i in &mesh.indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    // glb chunks want 4-byte alignment.
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    // min/max for the position accessor — required by the spec.
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for p in &mesh.positions {
        for axis in 0..3 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }

    let buffer_views = json!([
        { "buffer": 0, "byteOffset": 0, "byteLength": pos_bytes, "target": 34962 },
        { "buffer": 0, "byteOffset": pos_bytes, "byteLength": nrm_bytes, "target": 34962 },
        { "buffer": 0, "byteOffset": pos_bytes + nrm_bytes, "byteLength": uv_bytes, "target": 34962 },
        { "buffer": 0, "byteOffset": idx_offset, "byteLength": mesh.indices.len() * 4, "target": 34963 },
    ]);
    let accessors = json!([
        { "bufferView": 0, "componentType": 5126, "count": mesh.positions.len(), "type": "VEC3", "min": min, "max": max },
        { "bufferView": 1, "componentType": 5126, "count": mesh.normals.len(), "type": "VEC3" },
        { "bufferView": 2, "componentType": 5126, "count": mesh.uvs.len(), "type": "VEC2" },
        { "bufferView": 3, "componentType": 5125, "count": mesh.indices.len(), "type": "SCALAR" },
    ]);
    let gltf: Value = json!({
        "asset": { "version": "2.0", "generator": "opaline-game3d meshgen" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "name": mesh.name }],
        "meshes": [{
            "name": mesh.name,
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                "indices": 3,
                "mode": 4,
            }],
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": buffer_views,
        "accessors": accessors,
    });

    let mut json_bytes = serde_json::to_vec(&gltf).context("serialize gltf json")?;
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }

    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(&0x4654_6C67u32.to_le_bytes()); // "glTF" magic
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // "JSON"
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // "BIN\0"
    glb.extend_from_slice(&bin);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(path, &glb).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_mesh_geometry_is_sound() {
        let mesh = box_mesh([2.0, 2.0, 2.0], "cube");
        assert_eq!(mesh.positions.len(), 24, "six faces of four corners");
        assert_eq!(mesh.indices.len(), 36, "twelve triangles");
        // normals are unit and axis-aligned
        for n in &mesh.normals {
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-6);
        }
        // every index in range
        assert!(mesh.indices.iter().all(|&i| (i as usize) < mesh.positions.len()));
    }

    #[test]
    fn glb_roundtrip_structure_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cube.glb");
        let mesh = box_mesh([1.0, 1.0, 1.0], "cube");
        write_glb(&mesh, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // magic + version
        assert_eq!(&bytes[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 2);
        let total = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        assert_eq!(total, bytes.len(), "declared length matches file size");
        // json chunk parses and carries the mesh
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        assert_eq!(json["meshes"][0]["name"], "cube");
        assert_eq!(json["accessors"][0]["count"], 24);
        // position min/max span the unit box
        assert_eq!(json["accessors"][0]["min"][0], -0.5);
        assert_eq!(json["accessors"][0]["max"][0], 0.5);
    }
}
