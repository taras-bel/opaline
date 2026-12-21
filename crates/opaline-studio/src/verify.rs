//! The verification harness: the generalization of what opengame needed
//! puppeteer for, built on the obscura MCP surface opaline already has.
//! Every probe is a module with a report; the harness composes them into
//! a VerifyReport whose evidence is real screenshots on disk.
//!
//! The layering discipline: deterministic assertions first (did assets
//! load, did state change, is the console clean), the vision judge only
//! for what code cannot express ("does this look playable"). Pixels are
//! for checking the program doesn't lie — not for asking what the program
//! already knows and could have told the hooks.

use serde::{Deserialize, Serialize};

/// One probe's verdict. `evidence` holds relative paths inside the
/// project's `.studio/verify/` dir — screenshots, console dumps. The
/// report is meaningless without them: an assertion you cannot inspect
/// is a rumor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeVerdict {
    pub probe: String,
    pub passed: bool,
    pub detail: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub project: String,
    pub url: String,
    pub when: String,
    pub verdicts: Vec<ProbeVerdict>,
}

impl VerifyReport {
    pub fn passed(&self) -> bool {
        self.verdicts.iter().all(|v| v.passed)
    }

    pub fn render_markdown(&self) -> String {
        let mut out = format!("# Verify report — {}\n\nurl: {}\n\n", self.project, self.url);
        for v in &self.verdicts {
            let mark = if v.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!("- **{}** `{}` — {}\n", mark, v.probe, v.detail));
            for e in &v.evidence {
                out.push_str(&format!("  - evidence: `{e}`\n"));
            }
        }
        out.push_str(&format!("\nverdict: {}\n", if self.passed() { "PASS" } else { "FAIL" }));
        out
    }
}

/// Pixel-analysis primitives in deterministic code — the vision judge is
/// for questions, not for counting. PNG decoding without dependencies:
/// we ask obscura for screenshots, and analyze pixels through the same
/// channel the GUI uses (the `image` crate is already in the workspace's
/// lockfile through the desktop; declared per-crate here when needed).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelStats {
    pub unique_colors_estimate: usize,
    pub mean_luma: f32,
    pub blank: bool,
    pub monochrome: bool,
}

/// Analyze raw RGBA pixels. `blank` = effectively zero information
/// (single color or near-single). The estimate buckets colors coarsely —
/// exact counting is memory nobody needs at screenshot scale.
pub fn analyze_pixels(rgba: &[u8], width: usize, height: usize) -> PixelStats {
    if rgba.is_empty() || width * height == 0 {
        return PixelStats { unique_colors_estimate: 0, mean_luma: 0.0, blank: true, monochrome: true };
    }
    let mut buckets = [false; 4096];
    let mut luma_sum = 0f64;
    let px_count = width * height;
    let stride = (px_count / 4096).max(1); // sample at most ~4k pixels
    let mut sampled = 0usize;
    for i in (0..px_count).step_by(stride) {
        let base = i * 4;
        if base + 2 >= rgba.len() {
            break;
        }
        let (r, g, b) = (rgba[base] as u32, rgba[base + 1] as u32, rgba[base + 2] as u32);
        let key = ((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4);
        buckets[key as usize] = true;
        luma_sum += 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
        sampled += 1;
    }
    let unique = buckets.iter().filter(|b| **b).count();
    let mean = if sampled > 0 { (luma_sum / sampled as f64 / 255.0) as f32 } else { 0.0 };
    PixelStats {
        unique_colors_estimate: unique,
        mean_luma: mean,
        blank: unique <= 1,
        monochrome: unique <= 2,
    }
}
