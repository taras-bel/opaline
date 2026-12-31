//! The ffmpeg/ffprobe binary interface — same discipline as obscura/cqs:
//! external binary, resolution chain, no linking. The binary is the
//! render backend; everything here is process plumbing, nothing here
//! knows what a timeline is.

use anyhow::{Context, bail};
use serde::Deserialize;
use std::path::PathBuf;
use std::process::Stdio;

/// Resolution: OPALINE_FFMPEG env → managed bin → PATH. The managed
/// location is where `opaline` installs the essentials build.
pub fn resolve_ffmpeg() -> Option<PathBuf> {
    resolve("OPALINE_FFMPEG", "ffmpeg.exe")
}

pub fn resolve_ffprobe() -> Option<PathBuf> {
    resolve("OPALINE_FFPROBE", "ffprobe.exe")
}

fn resolve(env_var: &str, exe: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env_var) {
        let path = PathBuf::from(p);
        if path.exists() {
            return Some(path);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let candidate = PathBuf::from(appdata).join("opaline").join("bin").join(exe);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    // The unix managed location mirrors the install contract — without it
    // only PATH ever resolved on linux/macos, and an opaline-installed
    // ffmpeg was invisible to its own resolution logic.
    #[cfg(not(windows))]
    if let Ok(home) = std::env::var("HOME") {
        let bare = exe.trim_end_matches(".exe");
        let candidate = PathBuf::from(home).join(".local").join("share").join("opaline").join("bin").join(bare);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    // PATH fallback — spawn test rather than trust.
    let bare = exe.trim_end_matches(".exe");
    if which_exists(bare) {
        return Some(PathBuf::from(bare));
    }
    None
}

fn which_exists(name: &str) -> bool {
    std::process::Command::new(name)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// What ffprobe reports about one media file — the compiler needs
/// duration and stream shape to plan, and validation needs existence.
#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub duration_seconds: f64,
    pub has_video: bool,
    pub has_audio: bool,
    pub width: u32,
    pub height: u32,
    /// Source frame rate as a ratio string straight from the container
    /// ("30000/1001") — parsed by the consumer, not here.
    pub fps: Option<String>,
}

#[derive(Deserialize)]
struct ProbeOutput {
    format: ProbeFormat,
    streams: Vec<ProbeStream>,
}
#[derive(Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}
#[derive(Deserialize)]
struct ProbeStream {
    codec_type: String,
    width: Option<u32>,
    height: Option<u32>,
    r_frame_rate: Option<String>,
}

pub fn probe(path: &std::path::Path) -> anyhow::Result<ProbeResult> {
    let ffprobe = resolve_ffprobe().context("ffprobe not installed — opaline ffmpeg-install or OPALINE_FFPROBE")?;
    let out = std::process::Command::new(ffprobe)
        .args([
            "-v", "quiet",
            "-print_format", "json",
            "-show_format",
            "-show_streams",
            "--",
        ])
        .arg(path)
        .output()
        .context("ffprobe spawn failed")?;
    if !out.status.success() {
        bail!("ffprobe failed on {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>());
    }
    let parsed: ProbeOutput = serde_json::from_slice(&out.stdout).context("ffprobe output is not the JSON shape we parse")?;
    let video = parsed.streams.iter().find(|s| s.codec_type == "video");
    let audio = parsed.streams.iter().find(|s| s.codec_type == "audio");
    Ok(ProbeResult {
        duration_seconds: parsed
            .format
            .duration
            .and_then(|d| d.parse().ok())
            .unwrap_or(0.0),
        has_video: video.is_some(),
        has_audio: audio.is_some(),
        width: video.and_then(|v| v.width).unwrap_or(0),
        height: video.and_then(|v| v.height).unwrap_or(0),
        fps: video.and_then(|v| v.r_frame_rate.clone()),
    })
}

/// Run ffmpeg to completion. `-y` overwrite is the caller's decision,
/// passed in args. Returns stderr (the diagnostics stream — ffmpeg
/// writes everything there) on failure.
pub async fn run(args: Vec<String>) -> anyhow::Result<String> {
    let ffmpeg = resolve_ffmpeg().context("ffmpeg not installed — opaline ffmpeg-install or OPALINE_FFMPEG")?;
    let out = tokio::process::Command::new(ffmpeg)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("ffmpeg spawn failed")?
        .wait_with_output()
        .await?;
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        // The useful error is always the TAIL of ffmpeg's stderr — the
        // head is banner and stream descriptions.
        let tail: String = stderr.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        bail!("ffmpeg failed:\n{tail}");
    }
    Ok(stderr)
}
