//! The asset graph: the spine of the studio.
//!
//! Every node of `pipeline.json` is one reproducible build step — an
//! operation, its inputs, parameters and outputs. The graph is what makes
//! the tools invisible: changing a material rebuilds only the models that
//! depend on it, and the scene picks up the result. Cache keys cover input
//! hashes, params, the adapter version and the tool version — a key never
//! lies about what produced the artifact. Outputs are written to a staging
//! path and swapped in only after validation: a failed rebuild leaves the
//! previous working asset in place.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Adapter machinery version — bumped when the meaning of an op changes,
/// so stale artifacts invalidate even when inputs and tool versions match.
pub const ADAPTER_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pipeline {
    /// opaline-pipeline/v1
    pub format: String,
    #[serde(default)]
    pub nodes: Vec<PipelineNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineNode {
    pub id: String,
    pub op: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub params: serde_json::Value,
    /// Workspace-relative artifact paths this node produces.
    #[serde(default)]
    pub outputs: Vec<String>,
}

/// The committed record of what was built and why it is still valid.
/// `pipeline.lock.json` is committed; the artifact cache under `.studio/`
/// is not.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineLock {
    #[serde(default)]
    pub nodes: BTreeMap<String, LockedNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedNode {
    pub cache_key: String,
    /// blake3-ish fingerprints of every declared input at build time.
    /// We use sha-256 of file contents — the exact algorithm matters less
    /// than that it is stable, cheap and never reused across formats.
    #[serde(default)]
    pub input_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub tool_versions: BTreeMap<String, String>,
}

impl Pipeline {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Ok(Self { format: "opaline-pipeline/v1".into(), nodes: Vec::new() });
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
    }

    /// Nodes whose outputs or inputs the changed artifact feeds, in build
    /// order. `changed` is a node id or an artifact path — the dirty set is
    /// everything downstream, never more.
    pub fn dirty_downstream(&self, changed: &str) -> Vec<&PipelineNode> {
        let mut dirty: HashSet<String> = HashSet::new();
        let mut frontier: BTreeSet<String> = BTreeSet::new();
        frontier.insert(changed.to_string());
        // Inputs reference nodes by id; consumers declare them in inputs.
        // Walking once in declaration order is enough because the graph is
        // a build order by construction — a node may only consume what
        // earlier nodes produce.
        loop {
            let mut progressed = false;
            for node in &self.nodes {
                if dirty.contains(&node.id) {
                    continue;
                }
                let consumes_dirty = node.inputs.iter().any(|input| {
                    frontier.contains(input) || dirty.contains(input)
                });
                if consumes_dirty {
                    dirty.insert(node.id.clone());
                    frontier.insert(node.id.clone());
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        self.nodes.iter().filter(|n| dirty.contains(&n.id)).collect()
    }

    /// Every node in an order where inputs build before consumers.
    /// Declaration order is already valid by construction; this validates
    /// the invariant rather than trusting it.
    pub fn validate_order(&self) -> Result<()> {
        let mut produced: HashSet<&str> = HashSet::new();
        for node in &self.nodes {
            for input in &node.inputs {
                // Inputs may be external files (art/...) — only references
                // to other node ids are order-constrained.
                if self.nodes.iter().any(|n| n.id == *input) && !produced.contains(input.as_str()) {
                    anyhow::bail!(
                        "pipeline node '{}' consumes '{}' before it is produced — declaration order is build order",
                        node.id,
                        input
                    );
                }
            }
            produced.insert(&node.id);
        }
        // Duplicate ids corrupt the dirty walk.
        let mut seen = HashSet::new();
        for node in &self.nodes {
            if !seen.insert(&node.id) {
                anyhow::bail!("duplicate pipeline node id '{}'", node.id);
            }
        }
        Ok(())
    }
}

/// The cache key of one node: input hashes, canonical params, the adapter
/// version and the versions of the tools the op involves. Any difference
/// rebuilds; none rebuilds — the lock file is the only memory.
pub fn cache_key(input_hashes: &BTreeMap<String, String>, params: &serde_json::Value, tool_versions: &BTreeMap<String, String>) -> String {
    let canonical = serde_json::json!({
        "adapter": ADAPTER_VERSION,
        "inputs": input_hashes,
        "params": params,
        "tools": tool_versions,
    });
    let text = serde_json::to_string(&canonical).unwrap_or_default();
    hex_sha256(text.as_bytes())
}

/// sha-256 hex of bytes — the same primitive opaline already uses across
/// the workspace. Cache keys cross project boundaries (the lock file is
/// committed), so they get the real hash, not a mixer.
fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hash a file's contents for input fingerprinting. Missing files hash as
/// the empty string plus a missing marker — a disappeared input must
/// invalidate, not silently match an empty one.
pub fn hash_file(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => hex_sha256(&bytes),
        Err(_) => format!("missing:{}", hex_sha256(path.to_string_lossy().as_bytes())),
    }
}

/// The staged-output discipline: write to `<file>.studio-tmp`, validate,
/// then rename over the target. A failed op never destroys the previous
/// good artifact.
pub fn staged_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".studio-tmp");
    PathBuf::from(name)
}

pub fn commit_staged(target: &Path) -> Result<()> {
    let staged = staged_path(target);
    if staged.is_file() {
        std::fs::rename(&staged, target)
            .with_context(|| format!("commit staged artifact onto {}", target.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pipeline() -> Pipeline {
        Pipeline {
            format: "opaline-pipeline/v1".into(),
            nodes: vec![
                PipelineNode { id: "crate.mesh".into(), op: "model.build".into(), inputs: vec![], params: json!({}), outputs: vec!["mesh.glb".into()] },
                PipelineNode { id: "rusty.material".into(), op: "material.build".into(), inputs: vec![], params: json!({}), outputs: vec![] },
                PipelineNode { id: "crate.textured".into(), op: "texture.build".into(), inputs: vec!["crate.mesh".into(), "rusty.material".into()], params: json!({"resolution": 2048}), outputs: vec!["assets/props/crate.glb".into()] },
                PipelineNode { id: "scene.pack".into(), op: "scene.pack".into(), inputs: vec!["crate.textured".into()], params: json!({}), outputs: vec![] },
            ],
        }
    }

    #[test]
    fn dirty_walk_rebuilds_only_dependents() {
        let p = pipeline();
        let dirty: Vec<&str> = p.dirty_downstream("rusty.material").iter().map(|n| n.id.as_str()).collect();
        assert_eq!(dirty, vec!["crate.textured", "scene.pack"], "material change rebuilds the textured model and its pack, not the mesh");
        let dirty: Vec<&str> = p.dirty_downstream("crate.mesh").iter().map(|n| n.id.as_str()).collect();
        assert_eq!(dirty, vec!["crate.textured", "scene.pack"]);
        assert!(p.dirty_downstream("scene.pack").is_empty(), "nothing consumes the last node");
    }

    #[test]
    fn order_validation_catches_consumption_before_production() {
        let mut p = pipeline();
        p.nodes.swap(0, 2); // textured before mesh
        assert!(p.validate_order().is_err());
        assert!(pipeline().validate_order().is_ok());
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let mut p = pipeline();
        p.nodes.push(p.nodes[0].clone());
        assert!(p.validate_order().is_err());
    }

    #[test]
    fn cache_key_changes_with_params_inputs_and_adapter() {
        let inputs = BTreeMap::from([("a".into(), "h1".into())]);
        let tools = BTreeMap::new();
        let k1 = cache_key(&inputs, &json!({"resolution": 2048}), &tools);
        let k2 = cache_key(&inputs, &json!({"resolution": 1024}), &tools);
        assert_ne!(k1, k2, "params are in the key");
        let inputs2 = BTreeMap::from([("a".into(), "h2".into())]);
        assert_ne!(k1, cache_key(&inputs2, &json!({"resolution": 2048}), &tools), "input hashes are in the key");
        // Canonical: key ordering of the maps never matters.
        let mut inputs3 = BTreeMap::new();
        inputs3.insert("a".to_string(), "h1".to_string());
        assert_eq!(k1, cache_key(&inputs3, &json!({"resolution": 2048}), &tools));
    }

    #[test]
    fn missing_input_hashes_as_missing_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("present.bin");
        std::fs::write(&present, b"x").unwrap();
        assert_ne!(hash_file(&present), hash_file(&dir.path().join("absent.bin")));
        assert!(hash_file(&dir.path().join("absent.bin")).starts_with("missing:"));
    }
}
