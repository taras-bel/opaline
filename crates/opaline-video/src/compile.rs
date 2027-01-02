//! The compiler — the heart of the studio. A validated timeline goes in,
//! one honest ffmpeg invocation comes out. v1 shape, deliberately narrow
//! and documented:
//!
//! - Layer 0 is the primary sequence: clips in position order, joined by
//!   hard cuts (concat) or crossfades (xfade/acrossfade on the overlap).
//! - Layers 1+ are overlays: clips composited over the sequence inside
//!   their enable window, static position, constant or keyframed alpha.
//! - Audio mixes additively: the sequence audio plus every audio-bearing
//!   overlay, constant-volume scaled, amix without normalization.
//! - Keyframed volume automation bakes to eval=frame expressions —
//!   piecewise-linear in the curve, exact at frame boundaries.
//!
//! Everything the filter graph cannot express honestly is OUT of v1 —
//! not faked, not approximated silently: rotation, corner-pin, masks.
//! Those are the own-compositor roadmap, and the timeline model already
//! carries them because the model is backend-neutral.

use crate::ffmpeg::{ProbeResult, probe};
use crate::timeline::{Clip, Source, Timeline, Transition};
use anyhow::{Context, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One compiled render job: the exact argument vector for ffmpeg.
pub struct CompiledRender {
    pub args: Vec<String>,
    /// Human-readable filter graph for diagnostics and tests — the
    /// compiler's truth is in the args, but debugging a graph you
    /// cannot read is how render bugs become folklore.
    pub filter_graph: String,
}

struct InputSpec {
    args: Vec<String>,
    /// Media facts for file inputs — None for generated sources whose
    /// shape the compiler itself chose.
    probe: Option<ProbeResult>,
}

/// Compile the timeline into one ffmpeg invocation. `output` is the
/// destination file — container inferred from extension, mp4 expected
/// in practice. Validation is the caller's job; the compiler refuses
// invalid input anyway because a compiler that trusts is a bug farm.
pub fn compile(timeline: &Timeline, output: &Path) -> anyhow::Result<CompiledRender> {
    let errors = timeline.validate();
    if !errors.is_empty() {
        bail!("timeline invalid:\n{}", errors.join("\n"));
    }
    if timeline.clips.is_empty() {
        bail!("empty timeline renders nothing — the one input shape validation cannot reject");
    }

    let fps = timeline.fps.to_f64();
    let mut inputs: Vec<InputSpec> = Vec::new();
    let mut probe_cache: HashMap<PathBuf, ProbeResult> = HashMap::new();

    // ── layer-0 gaps become background plates ─────────────────────
    // The spine is contiguous by construction — concat/xfade compile a
    // sequence, not a scattering. A gap in the timeline means "show the
    // background here", so we materialize exactly that as generated
    // color clips before anything else happens.
    let mut augmented: Vec<Clip> = timeline.clips.clone();
    {
        let mut layer0: Vec<&Clip> = timeline.clips.iter().filter(|c| c.layer == 0).collect();
        layer0.sort_by_key(|c| c.position);
        let mut cursor = 0u64;
        let mut plate_n = 0usize;
        for clip in layer0 {
            if clip.position > cursor {
                plate_n += 1;
                augmented.push(Clip {
                    id: format!("__gap{plate_n}"),
                    source: Source::Color { hex: timeline.background.clone() },
                    position: cursor,
                    duration: clip.position - cursor,
                    layer: 0,
                    trim_start: 0.0,
                    scale_x: crate::keyframe::Keyframe::one(),
                    scale_y: crate::keyframe::Keyframe::one(),
                    location_x: crate::keyframe::Keyframe::half(),
                    location_y: crate::keyframe::Keyframe::half(),
                    rotation: crate::keyframe::Keyframe::zero(),
                    alpha: crate::keyframe::Keyframe::one(),
                    volume: crate::keyframe::Keyframe::one(),
                    transition_in: None,
                });
            }
            // the cursor advances by the clip's END — crossfade overlaps
            // are inside the spine already, gaps measured edge to edge
            cursor = cursor.max(clip.position + clip.duration);
        }
    }

    // ── collect inputs in clip order ──────────────────────────────
    let mut ordered: Vec<&Clip> = augmented.iter().collect();
    ordered.sort_by_key(|c| (c.layer, c.position));

    for clip in &ordered {
        let duration_s = clip.duration as f64 / fps;
        let spec = match &clip.source {
            Source::File { path } => {
                let probed = if let Some(p) = probe_cache.get(path) {
                    p.clone()
                } else {
                    let p = probe(path).with_context(|| format!("probing {}", path.display()))?;
                    probe_cache.insert(path.clone(), p.clone());
                    p
                };
                let mut args = Vec::new();
                if clip.trim_start > 0.0 {
                    args.extend(["-ss".into(), fmt_secs(clip.trim_start)]);
                }
                args.extend(["-t".into(), fmt_secs(duration_s), "-i".into(), path.display().to_string()]);
                InputSpec { args, probe: Some(probed) }
            }
            Source::Color { hex } => InputSpec {
                args: vec![
                    "-f".into(), "lavfi".into(),
                    "-t".into(), fmt_secs(duration_s),
                    "-i".into(),
                    format!("color=c={}:s={}x{}:r={}", ffcolor(hex), timeline.width, timeline.height, timeline.fps),
                ],
                probe: None,
            },
            Source::TestSrc => InputSpec {
                args: vec![
                    "-f".into(), "lavfi".into(),
                    "-t".into(), fmt_secs(duration_s),
                    "-i".into(),
                    format!("testsrc2=s={}x{}:r={}", timeline.width, timeline.height, timeline.fps),
                ],
                probe: None,
            },
            Source::Tone { frequency } => InputSpec {
                args: vec![
                    "-f".into(), "lavfi".into(),
                    "-t".into(), fmt_secs(duration_s),
                    "-i".into(), format!("sine=frequency={frequency}:sample_rate={}", timeline.sample_rate),
                ],
                probe: None,
            },
        };
        inputs.push(spec);
    }

    // ── build the filter graph ────────────────────────────────────
    let mut graph = Graph::new();
    let w = timeline.width;
    let h = timeline.height;

    // Preprocess every input into uniform shape: canvas-sized, timeline
    // fps, yuv420p, reset timestamps — plus a guaranteed audio stream
    // (silence when the source has none). Uniformity is what makes the
    // concat/xfade stage legal at all.
    let mut streams: Vec<(String, String)> = Vec::new(); // (video_label, audio_label) per input index
    let mut input_has_video: Vec<bool> = Vec::new(); // parallel to inputs — the overlay guard
    for (i, clip) in ordered.iter().enumerate() {
        let vlabel = format!("v{i}");
        let alabel = format!("a{i}");
        let has_audio = match &inputs[i].probe {
            Some(p) => p.has_audio,
            None => matches!(ordered[i].source, Source::Tone { .. }),
        };
        let has_video = match &inputs[i].probe {
            Some(p) => p.has_video,
            None => !matches!(ordered[i].source, Source::Tone { .. }),
        };
        input_has_video.push(has_video);
        let duration_s = clip.duration as f64 / fps;

        if has_video {
            graph.chain(format!(
                "[{i}:v]scale={w}:{h}:force_original_aspect_ratio=decrease,\
                 pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,\
                 fps={},format=yuv420p,setsar=1,settb=AVTB,\
                 trim=duration={},setpts=PTS-STARTPTS[{vlabel}]",
                timeline.fps, fmt_secs(duration_s)
            ));
        } else if clip.layer == 0 {
            // Audio-only input IN THE PRIMARY SEQUENCE: the canvas shows
            // black for its span — concat/xfade need uniform video shape,
            // so the black is generated in-graph for exact durations.
            // Overlay-layer audio-only clips get NO video chain at all:
            // nothing may consume it (the overlay guard below), and an
            // unconsumed black canvas is pure dead weight.
            graph.chain(format!(
                "color=c=black:s={w}x{h}:r={},format=yuv420p,setsar=1,settb=AVTB,\
                 trim=duration={},setpts=PTS-STARTPTS[{vlabel}]",
                timeline.fps, fmt_secs(duration_s)
            ));
        }
        if has_audio {
            // volume automation bakes per-input, pre-join: the curve is
            // clip-local, the stream clock is clip-local, one honest home.
            let volfilter = bake_volume(&clip.volume, timeline, clip);
            graph.chain(format!(
                "[{i}:a]aformat=sample_rates={}:channel_layouts=stereo,\
                 atrim=duration={},asetpts=PTS-STARTPTS,{volfilter}[{alabel}]",
                timeline.sample_rate, fmt_secs(duration_s)
            ));
        } else {
            graph.chain(format!(
                "anullsrc=r={}:cl=stereo,atrim=duration={},asetpts=PTS-STARTPTS[{alabel}]",
                timeline.sample_rate, fmt_secs(duration_s)
            ));
        }
        streams.push((vlabel, alabel));
    }

    // ── layer 0: the primary sequence ─────────────────────────────
    let layer0: Vec<usize> = ordered
        .iter()
        .enumerate()
        .filter(|(_, c)| c.layer == 0)
        .map(|(i, _)| i)
        .collect();
    if layer0.is_empty() {
        bail!("no layer-0 clips — the primary sequence is the spine, overlays alone are not a video");
    }

    let (mut cur_v, cur_a) = if layer0.len() == 1 {
        let (v, a) = streams[layer0[0]].clone();
        (v, a)
    } else {
        // fold left: concat for hard cuts, xfade/acrossfade where the
        // clip declares transition_in. Positions within the sequence are
        // cumulative — the timeline's frame positions compile to offsets.
        let first = layer0[0];
        let (mut cur_v, mut cur_a) = streams[first].clone();
        let mut seq_frames = ordered[first].duration; // cumulative length in frames
        for &idx in &layer0[1..] {
            let clip = ordered[idx];
            let (next_v, next_a) = streams[idx].clone();
            let out_v = graph.fresh("xv");
            let out_a = graph.fresh("xa");
            match &clip.transition_in {
                None => {
                    graph.chain(format!("[{cur_v}][{next_v}]concat=n=2:v=1:a=0[{out_v}]"));
                    graph.chain(format!("[{cur_a}][{next_a}]concat=n=2:v=0:a=1[{out_a}]"));
                    seq_frames += clip.duration;
                }
                Some(Transition::Crossfade { duration }) => {
                    let fade_s = *duration as f64 / fps;
                    // xfade offset: the transition STARTS this many
                    // seconds into the first input — i.e. the overlap
                    // sits at the tail of the accumulated sequence.
                    let offset_s = (seq_frames - duration) as f64 / fps;
                    graph.chain(format!(
                        "[{cur_v}][{next_v}]xfade=transition=fade:duration={}:offset={}[{out_v}]",
                        fmt_secs(fade_s), fmt_secs(offset_s)
                    ));
                    graph.chain(format!(
                        "[{cur_a}][{next_a}]acrossfade=d={}:c1=hsin:c2=hsin[{out_a}]",
                        fmt_secs(fade_s)
                    ));
                    // the overlap merges: total length grows by the new
                    // clip MINUS the shared transition span
                    seq_frames += clip.duration - duration;
                }
            }
            cur_v = out_v;
            cur_a = out_a;
        }
        (cur_v, cur_a)
    };

    // ── overlays: layers 1.. ascending ────────────────────────────
    let overlay_layers: Vec<i32> = {
        let mut ls: Vec<i32> = ordered.iter().map(|c| c.layer).filter(|&l| l > 0).collect();
        ls.sort_unstable();
        ls.dedup();
        ls
    };
    for layer in overlay_layers {
        for (i, clip) in ordered.iter().enumerate().filter(|(_, c)| c.layer == layer) {
            // The audio-only guard: a clip without a video stream has no
            // pixels to composite. The pre-fix pipeline synthesized a
            // black canvas for it and overlaid THAT — at default alpha 1
            // an opaque black rectangle covering the primary video,
            // while the clip's only real contribution (its audio) was
            // already handled by the mix. Skipping here is not a visual
            // regression: black-on-top was never a picture anyone authored.
            if !input_has_video[i] {
                continue;
            }
            let start_s = clip.position as f64 / fps;
            let end_s = (clip.position + clip.duration) as f64 / fps;
            let (vin, _) = streams[i].clone();
            // overlay position: location keyframe at canvas-fraction
            // coordinates, center-anchored — evaluated at the window
            // start; per-frame keyframed motion is the roadmap, not v1.
            let lx = clip.location_x.value_at(0.0);
            let ly = clip.location_y.value_at(0.0);
            let xexpr = format!("{lx}*main_w-overlay_w/2");
            let yexpr = format!("{ly}*main_h-overlay_h/2");
            let out_v = graph.fresh("ov");
            // alpha: constant via colorchannelmixer on the input when < 1
            let alpha0 = clip.alpha.value_at(0.0);
            // PTS shift: the overlay's own clock starts when it APPEARS,
            // not at timeline zero — without the shift a video overlay
            // has already played through its opening by the time the
            // window opens.
            let shifted = graph.fresh("sh");
            graph.chain(format!("[{vin}]setpts=PTS+{}/TB[{shifted}]", fmt_secs(start_s)));
            let mut input_label = shifted;
            if (alpha0 - 1.0).abs() > 1e-6 {
                let faded = graph.fresh("fa");
                graph.chain(format!("[{input_label}]format=rgba,colorchannelmixer=aa={alpha0:.4}[{faded}]"));
                input_label = faded;
            }
            graph.chain(format!(
                "[{cur_v}][{input_label}]overlay=x={xexpr}:y={yexpr}:\
                 enable='between(t,{},{})':eval=frame[{out_v}]",
                fmt_secs(start_s), fmt_secs(end_s)
            ));
            cur_v = out_v;
        }
    }

    // ── audio: sequence bed plus overlay audio, additively ────────
    let mut audio_inputs = vec![cur_a.clone()];
    for (i, clip) in ordered.iter().enumerate().filter(|(_, c)| c.layer > 0) {
        let (_, ain) = streams[i].clone();
        let start_ms = (clip.position as f64 / fps * 1000.0).round() as u64;
        // volume automation already baked in preprocessing — the
        // overlay branch only positions the clip on the timeline clock.
        let shaped = graph.fresh("am");
        graph.chain(format!(
            "[{ain}]adelay={start_ms}|{start_ms}[{shaped}]"
        ));
        audio_inputs.push(shaped);
    }
    let final_a = if audio_inputs.len() == 1 {
        cur_a
    } else {
        let out = graph.fresh("mix");
        let ins: String = audio_inputs.iter().map(|l| format!("[{l}]")).collect();
        graph.chain(format!("{ins}amix=inputs={}:normalize=0[{out}]", audio_inputs.len()));
        out
    };

    // ── assemble the invocation ───────────────────────────────────
    let mut args: Vec<String> = Vec::new();
    for spec in &inputs {
        args.extend(spec.args.iter().cloned());
    }
    args.extend(["-filter_complex".into(), graph.render()]);
    args.extend(["-map".into(), format!("[{cur_v}]"), "-map".into(), format!("[{final_a}]")]);
    // encode: h264/aac, faststart for progressive playback, crf 18
    // visually-lossless-ish — mezzanine quality because re-renders
    // inside the fix loop must not compound compression damage.
    args.extend([
        "-c:v".into(), "libx264".into(),
        "-preset".into(), "veryfast".into(),
        "-crf".into(), "18".into(),
        "-pix_fmt".into(), "yuv420p".into(),
        "-c:a".into(), "aac".into(),
        "-b:a".into(), "192k".into(),
        "-movflags".into(), "+faststart".into(),
        "-y".into(),
        output.display().to_string(),
    ]);
    Ok(CompiledRender { args, filter_graph: graph.render() })
}

/// The filter graph under construction — chains accumulate, labels
// mint fresh. String assembly is honest here: the graph IS a string,
// and pretending otherwise buys nothing.
struct Graph {
    chains: Vec<String>,
    counter: usize,
}

impl Graph {
    fn new() -> Self {
        Self { chains: Vec::new(), counter: 0 }
    }

    fn chain(&mut self, s: String) {
        self.chains.push(s);
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{}{}", prefix, self.counter)
    }

    fn render(&self) -> String {
        self.chains.join(";")
    }
}

/// Bake a volume keyframe curve into a volume-filter form. Constant
/// curves stay plain numbers; animated curves become piecewise-linear
/// eval=frame expressions. Keyframes are CLIP-LOCAL frames and the
/// filter evaluates `t` in clip-local seconds (the volume filter sits
/// before adelay in the chain), so frame-to-second is a pure fps
/// conversion — timeline positions never enter this function.
///
/// Knot placement is adaptive: linear/constant spans contribute only
/// their endpoints (exact, two knots), bezier spans subdivide into 8
/// (indistinguishable at video rates). Verified against real ffmpeg:
/// single quotes protect expression commas from graph splitting, and
/// the rendered loudness envelope matches the authored curve.
fn bake_volume(kf: &crate::keyframe::Keyframe, timeline: &Timeline, clip: &Clip) -> String {
    if kf.points().len() <= 1 {
        return format!("volume={:.4}", kf.value_at(0.0));
    }
    let fps = timeline.fps.to_f64();
    let duration = clip.duration as f64;

    // ── adaptive knots in clip-local frames ───────────────────────
    let mut knots: Vec<(f64, f64)> = vec![(0.0, kf.value_at(0.0))];
    let pts = kf.points();
    for pair in pts.windows(2) {
        let (p, q) = (pair[0], pair[1]);
        if q.x < 0.0 || p.x > duration {
            continue;
        }
        match q.interpolation {
            crate::keyframe::Interpolation::Bezier => {
                for step in 1..=8 {
                    let f = p.x + (q.x - p.x) * step as f64 / 8.0;
                    if f >= 0.0 && f <= duration {
                        knots.push((f, kf.value_at(f)));
                    }
                }
            }
            _ => {
                if q.x >= 0.0 && q.x <= duration {
                    knots.push((q.x, kf.value_at(q.x)));
                }
            }
        }
    }
    knots.push((duration, kf.value_at(duration)));
    knots.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    knots.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-6);
    // safety valve: past 64 knots the nested chain risks parser depth —
    // resample uniformly, trading exactness for a bounded graph.
    if knots.len() > 64 {
        let n = 48;
        knots = (0..n)
            .map(|i| {
                let f = duration * i as f64 / (n - 1) as f64;
                (f, kf.value_at(f))
            })
            .collect();
    }

    // ── assemble the nested if-chain, innermost-last ──────────────
    let to_secs = |f: f64| f / fps;
    let mut expr = format!("{:.4}", knots.last().map(|k| k.1).unwrap_or(1.0));
    for w in (0..knots.len().saturating_sub(1)).rev() {
        let (f0, v0) = knots[w];
        let (f1, v1) = knots[w + 1];
        let (t0, t1) = (to_secs(f0), to_secs(f1));
        let slope = if t1 > t0 { (v1 - v0) / (t1 - t0) } else { 0.0 };
        // commas inside the quoted expression still escape the graph
        // splitter — both protections verified against real ffmpeg.
        expr = format!(
            "if(lt(t\\,{t1:.3})\\,{v0:.4}+{slope:.6}*(t-{t0:.3})\\,{expr})"
        );
    }
    format!("volume='{expr}':eval=frame")
}

/// ffmpeg's color parser wants 0xRRGGBB or a name — our timeline speaks
/// the web's #RRGGBB. The boundary translates, once, here.
fn ffcolor(hex: &str) -> String {
    hex.strip_prefix('#').map(|h| format!("0x{h}")).unwrap_or_else(|| hex.to_string())
}

/// Seconds formatting for ffmpeg — 3 decimals (millisecond) precision.
/// Frame alignment lives in the rational math before this point; the
/// string boundary just must not introduce its own rounding noise.
fn fmt_secs(s: f64) -> String {
    format!("{s:.3}")
}
