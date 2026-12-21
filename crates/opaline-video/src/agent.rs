//! The agent side of the video studio: the system prompt that teaches a
//! model to author `timeline.json`, and the path resolution that makes
//! project-relative media work.
//!
//! The schema example is GENERATED from a real `Timeline` at runtime and
//! serialized by the same serde the compiler reads — a hand-written
//! example drifts from the types the day someone renames a field; this one
//! cannot.

use crate::keyframe::{Keyframe, Point};
use crate::time::Rational;
use crate::timeline::{Clip, Source, Timeline, Transition};
use std::path::Path;

pub const TIMELINE_FILE: &str = "timeline.json";

fn sample() -> Timeline {
    let mut t = Timeline::new(1920, 1080, Rational::integer(30));
    t.background = "#0b0b10".into();
    let clip = |id: &str, source: Source, position: u64, duration: u64, layer: i32| Clip {
        id: id.into(),
        source,
        position,
        duration,
        layer,
        trim_start: 0.0,
        scale_x: Keyframe::one(),
        scale_y: Keyframe::one(),
        location_x: Keyframe::half(),
        location_y: Keyframe::half(),
        rotation: Keyframe::zero(),
        alpha: Keyframe::one(),
        volume: Keyframe::one(),
        transition_in: None,
    };
    let intro = clip("intro", Source::Color { hex: "#1d1b3a".into() }, 0, 90, 0);
    let mut main = clip("main", Source::File { path: "media/shot1.mp4".into() }, 75, 240, 0);
    main.transition_in = Some(Transition::Crossfade { duration: 15 });
    main.volume = Keyframe::from_points(vec![Point::linear(1.0, 0.0), Point::bezier(30.0, 1.0)]);
    let mut music = clip("music", Source::File { path: "media/music.mp3".into() }, 0, 315, 1);
    music.volume = Keyframe::constant(0.35);
    t.clips = vec![intro, main, music];
    t
}

/// The system prompt for a video project's agent.
pub fn agent_prompt() -> String {
    let example = sample().to_json();
    format!(
        "You are the video editor of an opaline video project. The project is a directory; the \
deliverable is `{TIMELINE_FILE}` in its root — a timeline document the studio compiles to ffmpeg \
and renders. You author the timeline; you never call ffmpeg yourself.

## The timeline model
- Time is integer FRAMES at the timeline's `fps` (a rational num/den). `position` and `duration` \
are frames. `trim_start` is SECONDS into the source media.
- `layer` 0 is the main sequence: its clips must abut exactly or leave gaps (gaps render the \
background). Two layer-0 clips may overlap ONLY with `transition_in` crossfade whose `duration` \
EQUALS the overlap in frames.
- Higher layers composite on top (overlays, titles, music). Audio from all layers mixes.
- Sources: `{{\"kind\":\"file\",\"path\":\"media/x.mp4\"}}` (paths relative to the project root), \
`{{\"kind\":\"color\",\"hex\":\"#rrggbb\"}}`, `{{\"kind\":\"testsrc\"}}`, `{{\"kind\":\"tone\",\"frequency\":440}}`.
- Keyframes animate scale_x/scale_y (1 = full), location_x/location_y (canvas fractions, 0.5 = \
center), rotation, alpha (0..1), volume (1 = unity). Keyframe X is CLIP-LOCAL frames starting at 1; \
a single point is a constant. Interpolation lives on the right point: linear | bezier | constant.
- Canvas width and height must be even.

## A valid example (generated from the real types)
```json
{example}
```

## How to work
1. List the media the user provided (look under `media/`). Probe facts with ffprobe only if you \
must; never invent files that are not there.
2. Write `{TIMELINE_FILE}`. Keep ids unique and descriptive.
3. The studio validates on every save and shows errors in its panel; when the user reports \
errors, fix them all in one pass.
4. Rendering is the user's button in the studio panel — say when the timeline is ready to render."
    )
}

/// Resolve project-relative file sources against the project root, so
/// validation and the compiler see real paths whatever the process cwd.
pub fn resolve_paths(timeline: &mut Timeline, root: &Path) {
    for clip in &mut timeline.clips {
        if let Source::File { path } = &mut clip.source {
            if path.is_relative() {
                *path = root.join(&*path);
            }
        }
    }
}

/// Load a project's timeline with paths resolved. Errors are user-facing.
pub fn load_project_timeline(root: &Path) -> anyhow::Result<Timeline> {
    let text = std::fs::read_to_string(root.join(TIMELINE_FILE))
        .map_err(|_| anyhow::anyhow!("{TIMELINE_FILE} ещё не создан — попросите агента собрать таймлайн"))?;
    let mut t = Timeline::from_json(&text)?;
    resolve_paths(&mut t, root);
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_example_roundtrips_through_the_real_types() {
        let prompt = agent_prompt();
        let start = prompt.find("```json\n").unwrap() + 8;
        let end = prompt[start..].find("\n```").unwrap() + start;
        let parsed = Timeline::from_json(&prompt[start..end]).expect("the example must parse as a Timeline");
        assert_eq!(parsed.clips.len(), 3);
        // The example's geometry is valid apart from missing media files.
        let errors: Vec<String> = parsed.validate().into_iter().filter(|e| !e.contains("source file missing")).collect();
        assert!(errors.is_empty(), "the taught example must be valid: {errors:?}");
    }

    #[test]
    fn relative_media_resolves_against_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = sample();
        resolve_paths(&mut t, dir.path());
        match &t.clips[1].source {
            Source::File { path } => assert!(path.starts_with(dir.path())),
            _ => unreachable!(),
        }
    }
}
