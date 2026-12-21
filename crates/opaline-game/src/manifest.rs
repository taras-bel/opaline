//! The game manifest — `game.json` in every template and project. Ours,
//! not a port: the schema carries exactly what the harness and the remix
//! machinery consume, nothing decorative.

use serde::{Deserialize, Serialize};
use std::path::Path;

pub const MANIFEST_FILE: &str = "game.json";
pub const FORMAT: &str = "opaline-game/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    Landscape,
    Portrait,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemixParam {
    pub key: String,
    #[serde(default)]
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    #[serde(default)]
    pub step: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemixSkin {
    pub id: String,
    #[serde(default)]
    pub label: String,
    /// Directory of parallel assets, relative to the game root —
    /// `skins/<id>/`. The game's adapter swaps asset lookups into it.
    #[serde(default)]
    pub assets: String,
}

/// The no-code remix surface: what can change without an agent touching
/// a line of code. Params ride the query string (`?speed=1.5`), skins
/// swap asset directories, and the game's own adapter applies both —
/// the harness verifies the contract by exercising exactly this surface.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemixSpec {
    #[serde(default)]
    pub skins: Vec<RemixSkin>,
    #[serde(default)]
    pub params: Vec<RemixParam>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameManifest {
    pub format: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default = "default_orientation")]
    pub orientation: Orientation,
    #[serde(default = "default_entry")]
    pub entry: String,
    /// Path to the cover image, relative — the gallery's face.
    #[serde(default)]
    pub cover: Option<String>,
    /// True when the game carries a `logic.js` deterministic rules
    /// module the simulator can run headless.
    #[serde(default)]
    pub has_logic_module: bool,
    #[serde(default)]
    pub remix: RemixSpec,
    /// Lineage: template id this game was remixed from. Provenance is
    /// not decoration — it is how derivative work stays honest.
    #[serde(default)]
    pub remix_of: Option<String>,
}

fn default_orientation() -> Orientation {
    Orientation::Landscape
}
fn default_entry() -> String {
    "index.html".into()
}

impl GameManifest {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(dir.join(MANIFEST_FILE))
            .map_err(|_| anyhow::anyhow!("{}: no {MANIFEST_FILE} — not a game package", dir.display()))?;
        let manifest: GameManifest = serde_json::from_str(&text)?;
        if manifest.format != FORMAT {
            anyhow::bail!("game '{}': format '{}' — this build speaks {FORMAT}", manifest.id, manifest.format);
        }
        Self::validate(dir, &manifest)?;
        Ok(manifest)
    }

    /// Mechanical validation — the gallery gate. A game that fails does
    /// not load; the report lists everything wrong.
    pub fn validate(dir: &Path, manifest: &GameManifest) -> anyhow::Result<()> {
        let mut problems = Vec::new();
        if !dir.join(&manifest.entry).exists() {
            problems.push(format!("entry '{}' does not exist", manifest.entry));
        }
        if let Some(cover) = &manifest.cover {
            if !dir.join(cover).exists() {
                problems.push(format!("cover '{cover}' declared but missing"));
            }
        }
        if manifest.has_logic_module && !dir.join("logic.js").exists() {
            problems.push("has_logic_module is true but logic.js is missing".to_string());
        }
        for skin in &manifest.remix.skins {
            // Asset-less skins are legal: a skin can be a pure parameter/
            // palette swap the adapter applies without any files. The
            // check bites only when files are actually declared.
            if !skin.assets.is_empty() && !dir.join(&skin.assets).is_dir() {
                problems.push(format!("skin '{}' declares assets at '{}' — missing", skin.id, skin.assets));
            }
        }
        for param in &manifest.remix.params {
            if param.min >= param.max {
                problems.push(format!("param '{}': min {} >= max {}", param.key, param.min, param.max));
            }
            if param.default < param.min || param.default > param.max {
                problems.push(format!("param '{}': default {} outside [{}, {}]", param.key, param.default, param.min, param.max));
            }
        }
        if !problems.is_empty() {
            anyhow::bail!("game '{}' fails the contract:\n  - {}", manifest.id, problems.join("\n  - "));
        }
        Ok(())
    }
}

/// The hook contract source — the exact JS every studio game includes.
/// Templates embed it; the harness queries it. Keeping it here, in Rust,
/// means the contract has one home and both sides agree by construction.
pub const HOOK_SNIPPET: &str = r#"<script>
(function(){
  if (window.__ogame) return;
  window.__ogame = {
    _actions: [],
    getState: function(){
      return {
        ready: document.readyState,
        phase: window.__ogamePhase || 'loading',
        title: document.title
      };
    },
    sendAction: function(a){
      window.__ogame._actions.push(a);
      var ev = new CustomEvent('ogame-action', { detail: a });
      window.dispatchEvent(ev);
    },
    runSelfTests: function(){
      var out = {};
      out['hook-present'] = true;
      out['no-horizontal-overflow'] = document.documentElement.scrollWidth <= window.innerWidth + 1;
      out['canvas-or-content'] = !!(document.querySelector('canvas') || document.body.children.length > 1);
      return out;
    }
  };
})();
</script>"#;
