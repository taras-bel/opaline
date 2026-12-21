//! Video verification probes — deterministic, model-free, honest.
//! Frames extracted through ffmpeg itself, pixels analyzed with the
//! studio's machinery. The semantic judge (vision) layers on top when
//! the GPU is free — these probes are the floor that never sleeps.

use crate::ffmpeg::{resolve_ffmpeg, resolve_ffprobe};
use anyhow::{Context, bail};
use std::path::Path;

/// Extract one frame at `seconds` as PNG bytes — the universal currency
/// of frame probes. Accurate seek: -ss after -i decodes forward, which
// is slower but frame-exact, and correctness is the whole point here.
pub fn extract_frame(video: &Path, seconds: f64) -> anyhow::Result<Vec<u8>> {
    let ffmpeg = resolve_ffmpeg().context("ffmpeg not installed")?;
    let out = std::process::Command::new(ffmpeg)
        .args([
            "-v", "error",
            "-i",
        ])
        .arg(video)
        .args(["-ss", &format!("{seconds:.3}")])
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
        .context("ffmpeg frame extraction spawn failed")?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("frame extraction at {seconds:.2}s failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>());
    }
    Ok(out.stdout)
}

/// Container facts without pixels — duration, streams, dimensions.
pub fn facts(video: &Path) -> anyhow::Result<crate::ffmpeg::ProbeResult> {
    crate::ffmpeg::probe(video)
}

/// Loudness facts through ffmpeg's volumedetect — the audio analog of
// pixel analysis: mean/max volume in dB. Silence-detection and
// clipping-detection are arithmetic on these numbers, no ML needed.
pub struct Loudness {
    pub mean_db: f64,
    pub max_db: f64,
}

pub fn loudness(video: &Path) -> anyhow::Result<Loudness> {
    loudness_window(video, None, None)
}

/// Loudness of one time window — the volume-automation probe reads the
/// envelope as a series of windows, not one averaged number.
pub fn loudness_window(video: &Path, start: Option<f64>, duration: Option<f64>) -> anyhow::Result<Loudness> {
    let ffmpeg = resolve_ffmpeg().context("ffmpeg not installed")?;
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args(["-v", "info"]);
    if let Some(s) = start {
        cmd.args(["-ss", &format!("{s:.3}")]);
    }
    if let Some(d) = duration {
        cmd.args(["-t", &format!("{d:.3}")]);
    }
    let out = cmd
        .args(["-i"])
        .arg(video)
        .args(["-af", "volumedetect", "-f", "null", "-"])
        .output()
        .context("volumedetect spawn failed")?;
    let log = String::from_utf8_lossy(&out.stderr);
    let parse = |key: &str| -> anyhow::Result<f64> {
        log.lines()
            .find_map(|l| l.split(key).nth(1).and_then(|rest| rest.split_whitespace().next()?.parse().ok()))
            .with_context(|| format!("volumedetect output missing {key}"))
    };
    Ok(Loudness { mean_db: parse("mean_volume:")?, max_db: parse("max_volume:")? })
}

/// The verdict on one extracted frame — composes the studio's pixel
// analysis into video-shaped answers.
pub struct FrameProbe {
    pub unique_color_buckets: usize,
    pub mean_luma: f64,
}

impl FrameProbe {
    pub fn is_black(&self) -> bool {
        self.mean_luma < 0.02
    }
    pub fn is_blank(&self) -> bool {
        self.unique_color_buckets <= 1
    }
}

pub fn analyze_frame(png: &[u8]) -> anyhow::Result<FrameProbe> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .context("extracted frame is not a decodable PNG")?
        .to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let stats = opaline_studio::verify::analyze_pixels(img.as_raw(), w, h);
    Ok(FrameProbe {
        unique_color_buckets: stats.unique_colors_estimate,
        mean_luma: stats.mean_luma as f64,
    })
}

/// Freeze detection: two frames apart in time that are byte-similar
// mean the picture stopped moving. Not always wrong — a static title
// IS frozen by design — so this is a measurement, and the verdict
// belongs to the harness caller who knows what the timeline intends.
pub fn frames_differ_significantly(png_a: &[u8], png_b: &[u8]) -> anyhow::Result<bool> {
    let a = analyze_frame(png_a)?;
    let b = analyze_frame(png_b)?;
    // luma+bucket histogram distance — coarse but honest: real motion
    // moves these measurably, noise floor doesn't.
    let luma_shift = (a.mean_luma - b.mean_luma).abs();
    let bucket_shift = (a.unique_color_buckets as f64 - b.unique_color_buckets as f64).abs();
    Ok(luma_shift > 0.01 || bucket_shift > 2.0)
}

/// ffprobe-based silence check fact — does the file have an audio
// stream at all? Distinguishes "silent render" from "no audio track",
// which are completely different bugs wearing the same symptom.
pub fn has_audio_stream(video: &Path) -> anyhow::Result<bool> {
    let _ = resolve_ffprobe().context("ffprobe not installed")?;
    Ok(crate::ffmpeg::probe(video)?.has_audio)
}
