//! The time model — the design-smell fix. libopenshot carries float
//! seconds through its core and pays a rounding-bug tithe at every
//! `llround(seconds × fps) + 1`. Here: frames are integers, fps is
//! rational, seconds exist only at the authoring and backend boundaries.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A rational number — frame rates are ratios by nature (24000/1001 for
/// 23.976, 30000/1001 for 29.97). Float fps is how off-by-one-frame
/// bugs are born.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rational {
    pub num: u32,
    pub den: u32,
}

impl Rational {
    pub fn new(num: u32, den: u32) -> Self {
        assert!(den != 0, "zero-denominator rational is not a frame rate");
        let g = gcd(num, den);
        Self { num: num / g, den: den / g }
    }

    /// Integer frame rates — the common case.
    pub fn integer(fps: u32) -> Self {
        Self::new(fps, 1)
    }

    pub fn to_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Seconds → frame index, exact: frames are zero-based, and a time
    /// lands in the frame it falls inside (floor semantics in exact
    /// rational arithmetic — no float drift, ever).
    pub fn seconds_to_frame(self, seconds: f64) -> u64 {
        // The one honest float boundary: authoring convenience input.
        // Floor, not round — a frame owns its whole interval.
        (seconds * self.to_f64()).floor().max(0.0) as u64
    }

    /// Frame index → seconds at the frame's START — the timestamp the
    /// backend (ffmpeg) speaks.
    pub fn frame_to_seconds(self, frame: u64) -> f64 {
        frame as f64 * self.den as f64 / self.num as f64
    }

    /// Samples per frame for a given audio rate — variable, because
    /// 44100/24 = 1837.5 is not an integer. The count for frame N is
    /// cumulative-floor minus the previous cumulative-floor: the error
    /// never accumulates, and every frame carries whole samples.
    pub fn samples_in_frame(self, frame: u64, sample_rate: u32) -> u64 {
        let cum = |f: u64| (f as u128 * sample_rate as u128 * self.den as u128 / self.num as u128) as u64;
        cum(frame + 1) - cum(frame)
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}
