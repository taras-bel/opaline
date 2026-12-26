//! opaline-video — the video studio: timeline model, keyframe engine,
//! ffmpeg-compiled rendering, deterministic verification probes.
//!
//! The architecture in one line: the timeline is a COMPILER, ffmpeg is
//! the backend — the same external-binary discipline as git/obscura/cqs.

pub mod agent;
pub mod compile;
pub mod concat;
pub mod ffmpeg;
pub mod keyframe;
pub mod time;
pub mod timeline;
pub mod verify;
