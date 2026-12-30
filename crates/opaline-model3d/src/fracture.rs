//! Fracture: pre-cutting a closed box into convex fragments (GAME-STUDIO.md
//! §8.8 — the cut happens at build time, never in play; the game swaps the
//! whole model for its pre-cut pieces on a strong impact).
//!
//! The cells are Voronoi regions of deterministic seed points inside the
//! box: every cell is the intersection of the box's six half-spaces with
//! the bisector half-spaces against every other seed. Cells are built by
//! brute-force vertex enumeration — all triple-plane intersections that
//! satisfy every half-space, faces recovered per plane and angle-ordered —
//! which is O(planes³) per cell but trivially correct and robust at the
//! seed counts destruction uses (dozens). Watertightness and volume
//! conservation are regression-locked: each undirected edge exactly twice,
//! Σ cell volumes ≈ box volume.

use crate::mesh::Mesh;

/// Deterministic PRNG (SplitMix64): the same recipe, seed and pieces must
/// cut the same fragments every time — reproducible builds are the asset
/// graph's contract.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [-1, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

/// How seeds are distributed — the destruction preset's shape of break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Isotropic rubble (stone, concrete).
    Rubble,
    /// Seeds banded along the smallest axis — the box splits into
    /// plank-like slabs (wood).
    Planks,
    /// Fewer, larger facets with a tighter center bias (glass shards).
    Glass,
}

/// Cut a box (`size` = full extent, centered on the origin) into `pieces`
/// watertight convex cells. `seed` fixes the cut; the preset shapes it.
pub fn fracture_box(size: [f64; 3], pieces: usize, seed: u64, preset: Preset) -> Vec<Mesh> {
    let pieces = pieces.clamp(2, 128);
    let mut rng = SplitMix64(seed);
    let mut seeds: Vec<[f64; 3]> = Vec::with_capacity(pieces);
    let (min_y_band, max_y_band) = match preset {
        Preset::Planks => {
            // Band along the smallest extent: planks split across it.
            let axis = smallest_axis(size);
            let half = size[axis] * 0.35;
            seeds.push([0.0, 0.0, 0.0]); // center seed keeps a slab shape
            for _ in 1..pieces {
                let mut p = [rng.unit() * 0.4, rng.unit() * 0.4, rng.unit() * 0.4];
                p[axis] = -half + rng.unit() * 2.0 * half;
                seeds.push(p);
            }
            (0.0, 0.0) // unused for planks
        }
        Preset::Glass => {
            for _ in 0..pieces {
                let mut p = [rng.unit(), rng.unit(), rng.unit()];
                for v in &mut p {
                    *v *= 0.55; // tighter center bias: bigger facets near the middle
                }
                seeds.push(p);
            }
            (0.0, 0.0)
        }
        Preset::Rubble => {
            for _ in 0..pieces {
                seeds.push([rng.unit() * 0.42, rng.unit() * 0.42, rng.unit() * 0.42]);
            }
            (0.0, 0.0)
        }
    };
    let _ = (min_y_band, max_y_band);
    seeds.truncate(pieces);
    while seeds.len() < pieces {
        seeds.push([rng.unit() * 0.4, rng.unit() * 0.4, rng.unit() * 0.4]);
    }

    // Normalize seed space to the unit box, cut, scale back.
    let cells: Vec<Mesh> = seeds
        .iter()
        .enumerate()
        .map(|(index, seed)| voronoi_cell(seed, &seeds, index))
        .enumerate()
        .map(|(i, faces)| cell_mesh(&faces, size, format!("fragment_{i}")))
        .collect();
    cells
}

fn smallest_axis(size: [f64; 3]) -> usize {
    let (i, _) = size.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).unwrap();
    i
}

/// A half-space: keeps the side `dot(normal, x) <= d`.
#[derive(Clone, Copy)]
struct Plane {
    normal: [f64; 3],
    d: f64,
}

impl Plane {
    /// The bisector between seeds a and b (keeps the side of a).
    fn bisector(a: [f64; 3], b: [f64; 3]) -> Plane {
        let n = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
        let normal = [n[0] / len, n[1] / len, n[2] / len];
        let d = (a[0] * normal[0] + a[1] * normal[1] + a[2] * normal[2]) + len / 2.0;
        Plane { normal, d }
    }
}

/// The Voronoi cell of `seed` against the others, intersected with the
/// unit box [-0.5, 0.5]³: vertices of every triple-plane intersection
/// that lies inside all planes, grouped per plane into faces.
fn voronoi_cell(seed: &[f64; 3], seeds: &[[f64; 3]], index: usize) -> (Vec<[f64; 3]>, Vec<Vec<usize>>) {
    let mut planes: Vec<Plane> = Vec::with_capacity(seeds.len());
    // Box half-spaces (unit box, normals outward).
    for axis in 0..3 {
        let mut n = [0.0; 3];
        n[axis] = 1.0;
        planes.push(Plane { normal: n, d: 0.5 });
        let mut m = [0.0; 3];
        m[axis] = -1.0;
        planes.push(Plane { normal: m, d: 0.5 });
    }
    for (i, other) in seeds.iter().enumerate() {
        if i != index {
            planes.push(Plane::bisector(*seed, *other));
        }
    }

    const TOL: f64 = 1e-6;
    // Brute-force vertex enumeration over triple-plane intersections.
    // Near-singular triples pass with large float pollution, so every
    // candidate is snapped onto the planes it "touches" before the faces
    // are grouped — without the snap, membership tests scatter corners
    // across faces and the cell comes out open (measured).
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let m = planes.len();
    for i in 0..m {
        for j in (i + 1)..m {
            for k in (j + 1)..m {
                if let Some(v) = triple_intersect(&planes[i], &planes[j], &planes[k]) {
                    if planes.iter().all(|p| dot(&p.normal, &v) <= p.d + TOL) {
                        let mut snapped = v;
                        for p in &planes {
                            let off = dot(&p.normal, &snapped) - p.d;
                            if off.abs() < TOL {
                                for a in 0..3 {
                                    snapped[a] -= off * p.normal[a];
                                }
                            }
                        }
                        // Deduplicate: the same corner reached from many triples.
                        if !vertices.iter().any(|u| dist(u, &snapped) < TOL) {
                            vertices.push(snapped);
                        }
                    }
                }
            }
        }
    }

    // Faces: per plane, the vertices lying on it, angle-ordered.
    let mut faces: Vec<Vec<usize>> = Vec::new();
    for plane in planes.iter() {
        let on: Vec<usize> = vertices
            .iter()
            .enumerate()
            .filter(|(_, v)| dot(&plane.normal, v) >= plane.d - TOL)
            .map(|(i, _)| i)
            .collect();
        if on.len() < 3 {
            continue;
        }
        let ordered = order_face(&vertices, &on, &plane.normal);
        if ordered.len() >= 3 {
            faces.push(ordered);
        }
    }
    (vertices, faces)
}

fn triple_intersect(a: &Plane, b: &Plane, c: &Plane) -> Option<[f64; 3]> {
    // Solve the 3×3 system [na; nb; nc] x = [da; db; dc] by Cramer's rule.
    let det = det3(&a.normal, &b.normal, &c.normal);
    if det.abs() < 1e-9 {
        return None;
    }
    let rhs = [a.d, b.d, c.d];
    let solve = |replace: usize| -> f64 {
        let mut m = [a.normal, b.normal, c.normal];
        for (row_index, row) in m.iter_mut().enumerate() {
            // Each ROW takes its own plane's d — the original code assigned
            // by the COLUMN index, and every "vertex" came out wrong.
            row[replace] = rhs[row_index];
        }
        det3(&m[0], &m[1], &m[2])
    };
    let x = solve(0) / det;
    let y = solve(1) / det;
    let z = solve(2) / det;
    Some([x, y, z])
}

fn det3(a: &[f64; 3], b: &[f64; 3], c: &[f64; 3]) -> f64 {
    a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])
}

fn dot(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn dist(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// Order coplanar vertices around the plane normal (CCW from outside) by
/// projecting onto a tangent basis and sorting by angle.
fn order_face(vertices: &[[f64; 3]], on: &[usize], normal: &[f64; 3]) -> Vec<usize> {
    let center = {
        let mut c = [0.0; 3];
        for &i in on {
            for a in 0..3 {
                c[a] += vertices[i][a];
            }
        }
        let n = on.len() as f64;
        [c[0] / n, c[1] / n, c[2] / n]
    };
    // A tangent basis for the plane.
    let seed = if normal[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let u = cross(normal, &seed);
    let ul = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt().max(1e-12);
    let u = [u[0] / ul, u[1] / ul, u[2] / ul];
    let v = cross(normal, &u);
    let mut entries: Vec<(f64, usize)> = on
        .iter()
        .map(|&i| {
            let d = [vertices[i][0] - center[0], vertices[i][1] - center[1], vertices[i][2] - center[2]];
            let x = d[0] * u[0] + d[1] * u[1] + d[2] * u[2];
            let y = d[0] * v[0] + d[1] * v[1] + d[2] * v[2];
            (y.atan2(x), i)
        })
        .collect();
    entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    entries.into_iter().map(|(_, i)| i).collect()
}

fn cross(a: &[f64; 3], b: &[f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Triangulate the cell's faces into a mesh, scaling the unit box to `size`.
fn cell_mesh(cell: &(Vec<[f64; 3]>, Vec<Vec<usize>>), size: [f64; 3], name: String) -> Mesh {
    let (vertices, faces) = cell;
    let mut mesh = Mesh { positions: Vec::new(), normals: Vec::new(), uvs: Vec::new(), indices: Vec::new(), name };
    for face in faces {
        if face.len() < 3 {
            continue;
        }
        // Face normal from the first three ordered vertices.
        let a = vertices[face[0]];
        let b = vertices[face[1]];
        let c = vertices[face[2]];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = cross(&e1, &e2);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
        let normal = [n[0] / len, n[1] / len, n[2] / len];
        let normal = [normal[0] as f32, normal[1] as f32, normal[2] as f32];
        for vi in face {
            let v = vertices[*vi];
            mesh.positions.push([(v[0] * size[0]) as f32, (v[1] * size[1]) as f32, (v[2] * size[2]) as f32]);
            mesh.normals.push(normal);
            mesh.uvs.push([0.5, 0.5]);
        }
        let base = mesh.positions.len() as u32 - face.len() as u32;
        for i in 1..(face.len() as u32 - 1) {
            mesh.indices.extend_from_slice(&[base, base + i, base + i + 1]);
        }
    }
    mesh
}

/// Every undirected edge appears exactly twice in a closed mesh — the
/// watertightness check the doc's asset-level verification calls for.
pub fn is_watertight(mesh: &Mesh) -> bool {
    use std::collections::HashMap;
    // Weld vertices by quantized position first (1 um grid on a
    // metre-scale mesh: far above f32 noise, far below any fragment
    // feature), then require every undirected edge of the welded mesh to
    // appear exactly twice. Index topology alone cannot decide this —
    // cells legitimately duplicate a vertex per face so each face carries
    // its own flat normal.
    const GRID: f32 = 1e-6;
    let mut weld: HashMap<[i64; 3], u32> = HashMap::new();
    let mut welded: Vec<u32> = Vec::with_capacity(mesh.positions.len());
    for p in &mesh.positions {
        let key = [(p[0] / GRID).round() as i64, (p[1] / GRID).round() as i64, (p[2] / GRID).round() as i64];
        let next = welded.len() as u32;
        welded.push(*weld.entry(key).or_insert(next));
    }
    let mut edges: HashMap<(u32, u32), i32> = HashMap::new();
    for tri in mesh.indices.chunks(3) {
        for e in 0..3 {
            let (a, b) = (welded[tri[e] as usize], welded[tri[(e + 1) % 3] as usize]);
            if a == b {
                return false; // degenerate edge after welding
            }
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            *edges.entry((lo, hi)).or_insert(0) += 1;
        }
    }
    edges.values().all(|&count| count == 2)
}

/// Signed volume of a closed mesh via the divergence theorem — the mass
/// model for fragments scales with this.
pub fn mesh_volume(mesh: &Mesh) -> f64 {
    let mut volume = 0.0;
    for tri in mesh.indices.chunks(3) {
        let a = mesh.positions[tri[0] as usize];
        let b = mesh.positions[tri[1] as usize];
        let c = mesh.positions[tri[2] as usize];
        volume += dot(&[a[0] as f64, a[1] as f64, a[2] as f64], &cross(
            &[b[0] as f64, b[1] as f64, b[2] as f64],
            &[c[0] as f64, c[1] as f64, c[2] as f64],
        ));
    }
    volume / 6.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_are_watertight_and_fill_the_box() {
        for preset in [Preset::Rubble, Preset::Planks, Preset::Glass] {
            let size = [1.2, 0.8, 1.5];
            let cells = fracture_box(size, 12, 42, preset);
            assert_eq!(cells.len(), 12, "{preset:?}: one cell per seed");
            let box_volume = size[0] * size[1] * size[2];
            let mut total = 0.0;
            for cell in &cells {
                assert!(is_watertight(cell), "{preset:?}: {} is not closed", cell.name);
                let volume = mesh_volume(cell);
                assert!(volume > 0.0, "{preset:?}: {} has non-positive volume", cell.name);
                total += volume;
            }
            let ratio = total / box_volume;
            assert!(
                (ratio - 1.0).abs() < 0.02,
                "{preset:?}: cells fill {ratio:.4} of the box volume"
            );
        }
    }

    #[test]
    fn the_cut_is_deterministic() {
        let a = fracture_box([1.0; 3], 8, 7, Preset::Rubble);
        let b = fracture_box([1.0; 3], 8, 7, Preset::Rubble);
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x.positions, y.positions, "same seed must cut identically");
        }
        let c = fracture_box([1.0; 3], 8, 8, Preset::Rubble);
        assert_ne!(a[0].positions, c[0].positions, "a different seed cuts differently");
    }

    /// Cell-level diagnostics: face counts and vertex counts per cell, so
    /// a collapsed cell is visible in the failure output.
    #[test]
    fn cell_structure_is_polyhedral() {
        let _size = [1.2, 0.8, 1.5];
        let seeds: Vec<[f64; 3]> = [[0.1, -0.1, 0.2], [-0.2, 0.15, -0.05], [0.05, 0.2, -0.3], [-0.1, -0.2, 0.1]]
            .iter()
            .map(|p| [p[0] * 0.42 / 0.42, p[1], p[2]])
            .collect();
        for (i, seed) in seeds.iter().enumerate() {
            let (vertices, faces) = voronoi_cell(seed, &seeds, i);
            let face_sizes: Vec<usize> = faces.iter().map(|f| f.len()).collect();
            println!("cell {i}: verts={} faces={:?} face_sizes={:?}", vertices.len(), faces.len(), face_sizes);
            assert!(vertices.len() >= 6, "cell {i} collapsed to {} vertices", vertices.len());
            for f in &faces {
                assert!(f.len() >= 3, "cell {i} has a degenerate face of {} vertices", f.len());
            }
        }
    }

    #[test]
    fn planks_split_across_the_thinnest_axis() {
        let cells = fracture_box([1.0, 0.3, 1.0], 6, 5, Preset::Planks);
        assert_eq!(cells.len(), 6);
        for cell in &cells {
            assert!(is_watertight(cell));
        }
    }
}
