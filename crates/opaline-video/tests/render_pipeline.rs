//! The render pipeline verified end-to-end on pure synthesis — no media
//! files, no models, no GPU. Generated colors are the perfect fixtures:
//! a frame's pixel content IS the answer key, so every assertion is
//! exact rather than approximate.
//!
//! Skips when ffmpeg is absent — documented meaningless-green.

use opaline_video::compile::compile;
use opaline_video::keyframe::Keyframe;
use opaline_video::time::Rational;
use opaline_video::timeline::{Clip, Source, Timeline, Transition};
use opaline_video::verify;

fn ffmpeg_present() -> bool {
    opaline_video::ffmpeg::resolve_ffmpeg().is_some()
}

fn clip(id: &str, hex: &str, position: u64, duration: u64) -> Clip {
    Clip {
        id: id.into(),
        source: Source::Color { hex: hex.into() },
        position,
        duration,
        layer: 0,
        trim_start: 0.0,
        scale_x: Keyframe::one(),
        scale_y: Keyframe::one(),
        location_x: Keyframe::half(),
        location_y: Keyframe::half(),
        rotation: Keyframe::zero(),
        alpha: Keyframe::one(),
        volume: Keyframe::one(),
        transition_in: None,
    }
}

/// The mean color of a PNG frame — the answer-key reader.
fn mean_rgb(png: &[u8]) -> (u8, u8, u8) {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).unwrap().to_rgba8();
    let mut r = 0u64;
    let mut g = 0u64;
    let mut b = 0u64;
    let n = (img.width() * img.height()) as u64;
    for px in img.pixels() {
        r += px[0] as u64;
        g += px[1] as u64;
        b += px[2] as u64;
    }
    ((r / n) as u8, (g / n) as u8, (b / n) as u8)
}

async fn render(timeline: &Timeline, out: &std::path::Path) {
    let job = compile(timeline, out).expect("compiles");
    eprintln!("[graph]\n{}", job.filter_graph.replace(';', ";\n"));
    opaline_video::ffmpeg::run(job.args).await.expect("ffmpeg renders");
    assert!(out.exists(), "the output file must exist");
}

#[tokio::test(flavor = "multi_thread")]
async fn hard_cuts_show_the_right_color_at_the_right_time() {
    if !ffmpeg_present() {
        eprintln!("ffmpeg absent — render tests skip (documented meaningless-green)");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    // 8fps, 64x64: red 2s, blue 2s, green 2s — hard cuts, contiguous.
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("red", "#ff0000", 0, 16));
    tl.clips.push(clip("blue", "#0000ff", 16, 16));
    tl.clips.push(clip("green", "#00ff00", 32, 16));

    render(&tl, &out).await;

    let facts = verify::facts(&out).unwrap();
    assert!((facts.duration_seconds - 6.0).abs() < 0.3, "duration: {}", facts.duration_seconds);
    assert!(facts.has_video);

    let at = |s: f64| {
        let png = verify::extract_frame(&out, s).unwrap();
        mean_rgb(&png)
    };
    let (r, g, b) = at(1.0);
    assert!(r > 180 && g < 80 && b < 80, "t=1s must be red, got ({r},{g},{b})");
    let (r, g, b) = at(3.0);
    assert!(b > 180 && r < 80 && g < 80, "t=3s must be blue, got ({r},{g},{b})");
    let (r, g, b) = at(5.0);
    assert!(g > 150 && r < 80 && b < 80, "t=5s must be green, got ({r},{g},{b})");
}

#[tokio::test(flavor = "multi_thread")]
async fn crossfade_blends_the_overlap() {
    if !ffmpeg_present() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    // red 0..24 frames (3s), blue overlapping at frame 16 — 8-frame
    // crossfade means the blend runs frames 16..24 (seconds 2.0..3.0).
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("red", "#ff0000", 0, 24));
    let mut blue = clip("blue", "#0000ff", 16, 24);
    blue.transition_in = Some(Transition::Crossfade { duration: 8 });
    tl.clips.push(blue);

    render(&tl, &out).await;

    // mid-transition (frame 20 = 2.5s): red and blue both contribute —
    // the blend must be measurably purple, neither pure red nor blue.
    let png = verify::extract_frame(&out, 2.5).unwrap();
    let (r, g, b) = mean_rgb(&png);
    assert!(r > 60 && r < 200, "mid-fade red partial: ({r},{g},{b})");
    assert!(b > 60 && b < 200, "mid-fade blue partial: ({r},{g},{b})");
    assert!(g < 60, "no green anywhere in this fixture: ({r},{g},{b})");

    // before the transition: pure red. after: pure blue.
    let (r, _, b) = mean_rgb(&verify::extract_frame(&out, 1.0).unwrap());
    assert!(r > 180 && b < 60, "pre-fade red pure");
    let (r, _, b) = mean_rgb(&verify::extract_frame(&out, 4.5).unwrap());
    assert!(b > 180 && r < 60, "post-fade blue pure");
}

#[tokio::test(flavor = "multi_thread")]
async fn gaps_render_as_background() {
    if !ffmpeg_present() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    // red 1s, then a 1s GAP, then blue — background is black by default.
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("red", "#ff0000", 0, 8));
    tl.clips.push(clip("blue", "#0000ff", 16, 8));

    render(&tl, &out).await;

    let probe = verify::analyze_frame(&verify::extract_frame(&out, 1.5).unwrap()).unwrap();
    assert!(probe.is_black(), "the gap must render background-black: luma {}", probe.mean_luma);
    let facts = verify::facts(&out).unwrap();
    assert!((facts.duration_seconds - 3.0).abs() < 0.3, "total span includes the gap: {}", facts.duration_seconds);
}

#[tokio::test(flavor = "multi_thread")]
async fn overlay_sits_on_top_inside_its_window() {
    if !ffmpeg_present() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    // big red base; small green overlay centered for the middle second.
    // canvas 64x64, overlay color source is canvas-sized in v1 compile —
    // so the overlay test uses alpha: the whole frame shifts? NO — the
    // honest v1 check: overlay present changes pixels within window,
    // absent outside. With canvas-sized plates the change is total —
    // which is fine for verification: green during the window.
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("base", "#ff0000", 0, 24));
    let mut overlay_clip = clip("overlay", "#00ff00", 8, 8);
    overlay_clip.layer = 1;
    tl.clips.push(overlay_clip);

    render(&tl, &out).await;

    let (r, g, _) = mean_rgb(&verify::extract_frame(&out, 0.5).unwrap());
    assert!(r > 150 && g < 80, "before window: red, got ({r},{g})");
    let (r, g, _) = mean_rgb(&verify::extract_frame(&out, 1.5).unwrap());
    assert!(g > 120 && r < 100, "inside window: green overlay covers, got ({r},{g})");
    let (r, g, _) = mean_rgb(&verify::extract_frame(&out, 2.5).unwrap());
    assert!(r > 150 && g < 80, "after window: red again, got ({r},{g})");
}

#[tokio::test(flavor = "multi_thread")]
async fn tone_produces_audible_output() {
    if !ffmpeg_present() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    let mut tone = clip("tone", "#000000", 0, 16);
    tone.source = Source::Tone { frequency: 440.0 };
    tl.clips.push(tone);

    render(&tl, &out).await;

    assert!(verify::has_audio_stream(&out).unwrap(), "audio stream must exist");
    let loud = verify::loudness(&out).unwrap();
    // a 440Hz tone at unity volume is nowhere near silence (-91dB floor)
    assert!(loud.mean_db > -40.0, "tone must be audible, mean {}dB", loud.mean_db);
}

#[tokio::test(flavor = "multi_thread")]
async fn validation_rejects_impossible_geometry() {
    // overlapping layer-0 clips with no transition — ambiguous stacking.
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("a", "#ff0000", 0, 16));
    tl.clips.push(clip("b", "#0000ff", 8, 16));
    let errors = tl.validate();
    assert!(errors.iter().any(|e| e.contains("no transition")), "errors: {errors:?}");

    // crossfade mismatch: overlap 4 but transition 8
    let mut tl2 = Timeline::new(64, 64, Rational::integer(8));
    tl2.clips.push(clip("a", "#ff0000", 0, 16));
    let mut b = clip("b", "#0000ff", 12, 16);
    b.transition_in = Some(Transition::Crossfade { duration: 8 });
    tl2.clips.push(b);
    let errors = tl2.validate();
    assert!(errors.iter().any(|e| e.contains("must be equal")), "errors: {errors:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn volume_automation_follows_the_authored_curve() {
    if !ffmpeg_present() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    // 4s tone, volume ramping 0.05 → 1.0 linearly across the first 2s
    // (16 frames at 8fps), then holding. Clip-local keyframe space.
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    let mut tone = clip("tone", "#000000", 0, 32);
    tone.source = Source::Tone { frequency: 440.0 };
    tone.volume = opaline_video::keyframe::Keyframe::from_points(vec![
        opaline_video::keyframe::Point::linear(0.0, 0.05),
        opaline_video::keyframe::Point::linear(16.0, 1.0),
    ]);
    tl.clips.push(tone);

    render(&tl, &out).await;

    // the envelope: quiet start, loud end — windows measure the curve,
    // not an average that would hide it.
    let first = verify::loudness_window(&out, Some(0.1), Some(0.5)).unwrap();
    let last = verify::loudness_window(&out, Some(3.0), Some(0.8)).unwrap();
    eprintln!("[envelope] first {}dB last {}dB", first.mean_db, last.mean_db);
    assert!(
        last.mean_db - first.mean_db > 10.0,
        "the ramp must be audible: first {}dB vs last {}dB",
        first.mean_db,
        last.mean_db
    );
}

/// O8-32 — an audio-only clip in an overlay layer must never cover the
/// primary video with its synthesized black canvas. Pure graph-shape
/// pin: compile() is graph construction only (no ffmpeg execution), so
/// this test runs everywhere without skips.
#[test]
fn audio_only_overlay_never_covers_primary_video_in_the_graph() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    // Red primary at layer 0, a tone (audio-only by construction) at
    // layer 1 across the same span — the exact shape from the audit.
    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("red", "#ff0000", 0, 16));
    let mut tone = clip("tone", "#00ff00", 0, 16);
    tone.source = Source::Tone { frequency: 440.0 };
    tone.layer = 1;
    tl.clips.push(tone);

    let job = compile(&tl, &out).expect("compiles");
    let graph = &job.filter_graph;

    // The core pin: nothing overlays the tone's synthesized black canvas
    // onto the primary — with the only overlay candidate being audio-only,
    // the graph contains no overlay chain at all.
    assert!(
        !graph.contains("overlay="),
        "an audio-only clip must never enter the video overlay chain:
{}",
        graph.replace(';', ";
")
    );
    // No dead weight either: the black canvas synthesis existed only to
    // feed the overlay — with no consumer it is not even emitted.
    assert!(
        !graph.contains("color=c=black"),
        "the black canvas for a layer>0 audio-only clip is dead weight:
{}",
        graph.replace(';', ";
")
    );
    // …while the AUDIO half is fully preserved: the tone rides the mix.
    assert!(
        graph.contains("amix=inputs=2"),
        "audio-only clips still participate in the audio mix:
{}",
        graph.replace(';', ";
")
    );
}

/// The regression half: a REAL video overlay still composites — the fix
/// must not amputate the overlay path itself.
#[test]
fn video_overlay_still_composites_after_the_fix() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.mp4");

    let mut tl = Timeline::new(64, 64, Rational::integer(8));
    tl.clips.push(clip("red", "#ff0000", 0, 16));
    // A Color source generates video — as a layer-1 overlay it MUST composite.
    let mut green = clip("green", "#00ff00", 4, 8);
    green.layer = 1;
    tl.clips.push(green);

    let job = compile(&tl, &out).expect("compiles");
    assert!(
        job.filter_graph.contains("overlay="),
        "video overlays survive the fix:
{}",
        job.filter_graph.replace(';', ";
")
    );
}
