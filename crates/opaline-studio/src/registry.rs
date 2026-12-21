//! Gallery registries: `<root>/<id>/` folders with a manifest file, one
//! format for every kind of gallery the studios carry — design systems,
//! design templates, game templates, runtime kits. User-level galleries
//! shadow bundled ones per id: the user's own content is always more
//! important than what shipped in the box.

use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One registry entry: the parsed manifest plus the folder it governs.
/// The manifest type is the domain's — the registry itself is untyped
/// because the scanning discipline is identical everywhere.
#[derive(Debug, Clone)]
pub struct Entry<T> {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: T,
    /// True when this entry came from the user-level root — shadowing
    /// information matters for the UI ("your override of the bundled X").
    pub user_level: bool,
}

/// Scan a gallery root: every `<root>/<id>/` containing `manifest_file`
/// that parses as `T` becomes an entry. Malformed entries are skipped,
/// never fatal — one broken folder must not empty the gallery, but the
/// skip is returned for the UI to surface, because silent skips are how
/// content vanishes.
pub fn scan_gallery<T: DeserializeOwned>(
    root: &Path,
    manifest_file: &str,
) -> (Vec<Entry<T>>, Vec<String>) {
    let mut entries = Vec::new();
    let mut skips = Vec::new();
    let Ok(read) = std::fs::read_dir(root) else {
        return (entries, skips);
    };
    for dir in read.flatten() {
        if !dir.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let id = dir.file_name().to_string_lossy().to_string();
        let manifest_path = dir.path().join(manifest_file);
        match std::fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|text| serde_json::from_str::<T>(&text).ok())
        {
            Some(manifest) => entries.push(Entry {
                id,
                dir: dir.path(),
                manifest,
                user_level: false,
            }),
            None => {
                if manifest_path.exists() {
                    skips.push(format!("{id}: {manifest_file} exists but does not parse — skipped"));
                }
                // No manifest at all is not a skip — folders that are not
                // entries have no business being reported as failures.
            }
        }
    }
    entries.sort_by_key(|e| e.id.clone());
    (entries, skips)
}

/// Merge bundled and user-level entries: user wins per id, and the win
/// is recorded so the UI can say "overriding bundled".
pub fn merge_levels<T>(bundled: Vec<Entry<T>>, user: Vec<Entry<T>>) -> Vec<Entry<T>> {
    let mut by_id: HashMap<String, Entry<T>> = HashMap::new();
    for e in bundled {
        by_id.insert(e.id.clone(), e);
    }
    for mut e in user {
        e.user_level = true;
        by_id.insert(e.id.clone(), e);
    }
    let mut out: Vec<Entry<T>> = by_id.into_values().collect();
    out.sort_by_key(|e| e.id.clone());
    out
}

/// The user-level studios root — parallel to the vault and the bin dir,
/// the user's own content lives with the user.
pub fn user_studios_root() -> Option<PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|a| PathBuf::from(a).join("opaline").join("studios"))
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".opaline").join("studios"))
        })
}

/// The bundled studios content (design systems, templates): `OPALINE_STUDIOS`
/// overrides; otherwise the nearest `studios/` holding `design-systems`
/// walking up from the executable — the repo layout in development, the
/// install layout (`studios/` beside the binary) when packaged.
pub fn bundled_studios_root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("OPALINE_STUDIOS").map(PathBuf::from) {
        return Some(dir);
    }
    // The compile-time crate path is exact for any repo checkout: this crate
    // lives at crates/opaline-studio, two levels below the root holding
    // studios/. Exe-relative walking is NOT a reliable substitute — cargo's
    // test-binary placement varies by platform and version (deps/ here,
    // build/<pkg>/<hash>/out/ on linux CI), and every level of variance is a
    // silent content loss. This bug class was caught by the first public CI
    // run: design systems invisible on exactly the platforms the walk missed.
    let baked = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = baked.parent().and_then(|p| p.parent()) {
        let candidate = root.join("studios");
        if candidate.join("design-systems").is_dir() {
            return Some(candidate);
        }
    }
    // Installed layout: studios/ beside the binary or above it — the walk
    // stays as the packaging fallback, generous in depth because cargo's
    // nesting is not a contract.
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    for _ in 0..10 {
        let candidate = dir.join("studios");
        if candidate.join("design-systems").is_dir() {
            return Some(candidate);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}
