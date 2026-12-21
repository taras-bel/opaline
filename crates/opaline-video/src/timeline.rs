//! The timeline — the project model the agent authors and the compiler
//! consumes. Everything in frames, everything validated, everything
//! serializable. The model is backend-neutral by construction: nothing
//! here knows ffmpeg exists.

use crate::keyframe::Keyframe;
use crate::time::Rational;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What a clip reads. Generated sources exist so tests and simple
/// compositions need no media files at all — and so the verification
/// harness speaks in fully deterministic fixtures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    /// A media file on disk — video, audio, or still image.
    File { path: PathBuf },
    /// A solid color — hex rgb. The bottom canvas is one of these,
    /// and test fixtures are built from them.
    Color { hex: String },
    /// ffmpeg's testsrc2 — moving pattern, timecoded. The motion
    /// fixture: freeze-detection has to see movement on this.
    TestSrc,
    /// A generated tone — audio fixtures without files.
    Tone { frequency: f64 },
}

/// A transition between two clips that overlap on the same layer.
/// v1 is deliberately narrow: crossfade is the 90% case, everything
/// else is breadth. Duration in frames, centered on the overlap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Transition {
    Crossfade { duration: u64 },
}

/// One clip on the timeline. Times are FRAMES in timeline fps for
/// position/duration — exact. Trims are SECONDS into the source,
/// because source media has its own timebase and the backend seeks
/// by time; the conversion boundary is singular and honest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: String,
    pub source: Source,
    /// Left edge on the timeline, in timeline frames.
    pub position: u64,
    /// How long the clip occupies on the timeline, in frames.
    pub duration: u64,
    /// Layer index — higher composits on top. Layer 0 is the primary
    /// sequence in the v1 compile shape.
    pub layer: i32,
    /// Trim into the source media, seconds. 0 = from the start.
    pub trim_start: f64,
    /// Scale/position/opacity — all keyframes, all fractions of canvas
    /// or linear multipliers, matching the keyframe engine's protocol.
    /// location is the center-offset in canvas fractions (0.5 = center).
    /// KEYFRAME SPACE: X is in CLIP-LOCAL frames — frame 0 is the first
    /// frame the clip plays, wherever it sits on the timeline. Authoring
    /// in clip-local space means moving a clip never distorts its motion.
    #[serde(default = "Keyframe::one")]
    pub scale_x: Keyframe,
    #[serde(default = "Keyframe::one")]
    pub scale_y: Keyframe,
    #[serde(default = "Keyframe::half")]
    pub location_x: Keyframe,
    #[serde(default = "Keyframe::half")]
    pub location_y: Keyframe,
    #[serde(default = "Keyframe::zero")]
    pub rotation: Keyframe,
    #[serde(default = "Keyframe::one")]
    pub alpha: Keyframe,
    /// Volume automation — 1.0 unity, 0 silence. Audio mixes additively.
    #[serde(default = "Keyframe::one")]
    pub volume: Keyframe,
    /// Transition INTO this clip from its layer-predecessor, when the
    /// two overlap. None = hard cut.
    #[serde(default)]
    pub transition_in: Option<Transition>,
}

/// The timeline itself — a document, not a runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub sample_rate: u32,
    /// Bottom canvas color, hex.
    pub background: String,
    pub clips: Vec<Clip>,
}

impl Timeline {
    pub fn new(width: u32, height: u32, fps: Rational) -> Self {
        Self {
            width,
            height,
            fps,
            sample_rate: 44100,
            background: "#000000".into(),
            clips: Vec::new(),
        }
    }

    /// Total length in frames — the rightmost edge of any clip.
    pub fn duration_frames(&self) -> u64 {
        self.clips.iter().map(|c| c.position + c.duration).max().unwrap_or(0)
    }

    /// Validation — the compiler assumes everything this proves.
    /// Errors are enumerated, not first-found: the agent fixing the
    /// timeline should see the whole list in one pass.
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if self.width == 0 || self.height == 0 {
            errors.push("canvas dimensions must be non-zero".into());
        }
        if self.width % 2 != 0 || self.height % 2 != 0 {
            // yuv420 subsampling — the universal output format — demands it.
            errors.push("canvas dimensions must be even (yuv420 subsampling)".into());
        }
        let mut ids = std::collections::HashSet::new();
        for clip in &self.clips {
            if clip.duration == 0 {
                errors.push(format!("clip '{}': zero duration occupies no time", clip.id));
            }
            if !ids.insert(&clip.id) {
                errors.push(format!("clip '{}': duplicate id", clip.id));
            }
            if let Source::File { path } = &clip.source {
                if !path.exists() {
                    errors.push(format!("clip '{}': source file missing: {}", clip.id, path.display()));
                }
            }
            if let Some(Transition::Crossfade { duration }) = &clip.transition_in {
                // Exact geometry: the overlap with the predecessor IS the
                // transition — no more, no less. Less means an ambiguous
                // stacked region, more means transition over a hard edge.
                if let Some(pred) = self.predecessor_on_layer(clip) {
                    let pred_end = pred.position + pred.duration;
                    let overlap = pred_end.saturating_sub(clip.position);
                    if overlap == 0 {
                        errors.push(format!("clip '{}': crossfade declared but no overlap with predecessor", clip.id));
                    } else if *duration != overlap {
                        errors.push(format!(
                            "clip '{}': crossfade of {} frames but overlap is {} — the overlap IS the transition, they must be equal",
                            clip.id, duration, overlap
                        ));
                    }
                } else {
                    errors.push(format!("clip '{}': transition_in with no predecessor on layer {}", clip.id, clip.layer));
                }
            } else if let Some(pred) = self.predecessor_on_layer(clip) {
                // No transition: overlapping the predecessor on layer 0 is
                // ambiguous — which one is on top? Hard cuts must abut or
                // leave a background-filled gap, never stack.
                let pred_end = pred.position + pred.duration;
                if clip.position < pred_end {
                    errors.push(format!(
                        "clip '{}': overlaps predecessor on layer 0 with no transition — abut exactly or declare transition_in",
                        clip.id
                    ));
                }
            }
        }
        errors
    }

    /// The clip ending latest before `clip` on the same layer — the
    /// crossfade partner. Layer-mates are position-ordered.
    pub fn predecessor_on_layer(&self, clip: &Clip) -> Option<&Clip> {
        self.clips
            .iter()
            .filter(|c| c.layer == clip.layer && c.id != clip.id && c.position < clip.position)
            .max_by_key(|c| c.position)
    }

    /// Clips intersecting a frame, in compositing order (layer ascending,
    /// then position ascending) — the bottom-to-top paint stack.
    pub fn intersecting(&self, frame: u64) -> Vec<&Clip> {
        let mut hits: Vec<&Clip> = self
            .clips
            .iter()
            .filter(|c| frame >= c.position && frame < c.position + c.duration)
            .collect();
        hits.sort_by_key(|c| (c.layer, c.position));
        hits
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("timeline serialization is total")
    }

    pub fn from_json(text: &str) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(text)?)
    }
}
