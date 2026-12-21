//! The keyframe engine — the crown of any motion system.
//!
//! Semantics adopted from a decade of libopenshot production use,
//! reimplemented from scratch (their license is LGPL, ours is original
//! MIT Rust — the math of cubic interpolation is universal, the
//! parameterization choices are what we adopt):
//!
//! - X is the frame number (f64 — fractional X exists for audio-rate
//!   automation), Y the value. Frames are the timeline's native unit.
//! - Points sort ascending by X; inserting at an existing X overwrites.
//! - The RIGHT point's interpolation mode governs the segment — a mode
//!   answers "how do I arrive at me".
//! - CONSTANT holds the LEFT value until the right point is reached.
//! - BEZIER is a cubic whose control points are expressed as fractions
//!   of the segment span measured from the left endpoint:
//!     p0 = left
//!     p1 = left + left.handle_right  · (ΔX, ΔY)
//!     p2 = left + right.handle_left  · (ΔX, ΔY)
//!     p3 = right
//!   The default handles — right (0.5, 0.0), left (0.5, 1.0) — yield a
//!   horizontal departure and horizontal arrival: classic ease-in-out.
//! - Evaluation solves x(t) = target by binary subdivision of the curve
//!   parameter, then returns y(t). x(t) is monotonic for sane handles.
//! - One point is a constant; outside the range the curve clamps to the
//!   edge values. Before everything, zero points means zero.
//!
//! One deliberate deviation: their solver loops `while(true)` and can
//! spin forever on pathological handles (x(t) non-monotonic). Ours caps
//! iterations and degrades to linear interpolation for that segment —
//! a wrong ease is recoverable, a hung render is not.

use serde::{Deserialize, Serialize};

/// How a segment interpolates — carried by the segment's RIGHT point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolation {
    Bezier,
    Linear,
    Constant,
}

/// One keyframe point. Handles are normalized fractions of the segment
/// span (0..1 of ΔX/ΔY), measured from the segment's left endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    pub handle_left: (f64, f64),
    pub handle_right: (f64, f64),
    pub interpolation: Interpolation,
}

impl Point {
    /// A bezier point with the default ease-in-out handles.
    pub fn bezier(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            handle_left: (0.5, 1.0),
            handle_right: (0.5, 0.0),
            interpolation: Interpolation::Bezier,
        }
    }

    pub fn linear(x: f64, y: f64) -> Self {
        Self { interpolation: Interpolation::Linear, ..Self::bezier(x, y) }
    }

    pub fn constant(x: f64, y: f64) -> Self {
        Self { interpolation: Interpolation::Constant, ..Self::bezier(x, y) }
    }
}

/// An animatable scalar. Even a constant IS a keyframe — one point —
/// so every property in the timeline speaks one protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    points: Vec<Point>,
}

impl Default for Keyframe {
    fn default() -> Self {
        Self::constant(0.0)
    }
}

impl Keyframe {
    /// Serde-default conveniences — the timeline's transform protocol.
    pub fn one() -> Self { Self::constant(1.0) }
    pub fn half() -> Self { Self::constant(0.5) }
    pub fn zero() -> Self { Self::constant(0.0) }

    /// A constant value — a single point at frame 1, matching the
    /// convention that an un-animated property never depends on time.
    pub fn constant(value: f64) -> Self {
        Self { points: vec![Point::linear(1.0, value)] }
    }

    pub fn from_points(points: Vec<Point>) -> Self {
        let mut kf = Self { points: Vec::new() };
        for p in points {
            kf.insert(p);
        }
        kf
    }

    /// Insert sorted; an existing X is overwritten (last write wins —
    /// the only sane answer to two values claiming one instant).
    pub fn insert(&mut self, point: Point) {
        match self.points.iter().position(|p| p.x >= point.x) {
            Some(i) if self.points[i].x == point.x => self.points[i] = point,
            Some(i) => self.points.insert(i, point),
            None => self.points.push(point),
        }
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// The value at frame `x` — the single evaluation entry every
    /// consumer uses. Clamping, interpolation, degenerate cases all
    /// live here and nowhere else.
    pub fn value_at(&self, x: f64) -> f64 {
        if self.points.is_empty() {
            return 0.0;
        }
        let Some((left, right)) = self.enclosing(x) else {
            // Outside the range or in a degenerate corner: clamp to the
            // edge the query sits on — before the first point reads the
            // first value, past the last reads the last.
            let first = self.points.first().expect("non-empty checked");
            let last = self.points.last().expect("non-empty checked");
            return if x <= first.x { first.y } else { last.y };
        };
        interpolate_between(left, right, x)
    }

    /// The enclosing segment for x, or None when outside the point range
    /// (clamping handles that case in the caller).
    fn enclosing(&self, x: f64) -> Option<(Point, Point)> {
        if self.points.len() < 2 || x < self.points[0].x || x > self.points[self.points.len() - 1].x {
            return None;
        }
        for pair in self.points.windows(2) {
            if x >= pair[0].x && x <= pair[1].x {
                return Some((pair[0], pair[1]));
            }
        }
        // x inside range but past a duplicate-x edge — fall to clamping.
        None
    }

    /// Integer convenience — most evaluation is exact frames.
    pub fn value_at_frame(&self, frame: u64) -> f64 {
        self.value_at(frame as f64)
    }

    /// The first-difference at a frame — the time-remap consumer reads
    /// playback speed off this (delta zero means frozen, negative reverse).
    pub fn delta_at(&self, x: f64) -> f64 {
        self.value_at(x) - self.value_at(x - 1.0)
    }
}

fn interpolate_between(left: Point, right: Point, target: f64) -> f64 {
    // Out-of-segment queries clamp — scrubbing fast can land the
    // playhead between exact evaluation windows.
    if target <= left.x {
        return left.y;
    }
    if target >= right.x {
        return right.y;
    }
    match right.interpolation {
        Interpolation::Constant => left.y,
        Interpolation::Linear => {
            let slope = (right.y - left.y) / (right.x - left.x);
            left.y + slope * (target - left.x)
        }
        Interpolation::Bezier => interpolate_bezier(left, right, target),
    }
}

/// Cubic bezier evaluation: solve x(t) = target by binary subdivision,
/// return y(t). Capped at 64 iterations — beyond convergence certainty
/// for any sane span — degrading to linear rather than spinning.
fn interpolate_bezier(left: Point, right: Point, target: f64) -> f64 {
    let dx = right.x - left.x;
    let dy = right.y - left.y;
    let p0 = (left.x, left.y);
    let p1 = (p0.0 + left.handle_right.0 * dx, p0.1 + left.handle_right.1 * dy);
    let p2 = (p0.0 + right.handle_left.0 * dx, p0.1 + right.handle_left.1 * dy);
    let p3 = (right.x, right.y);

    // Bernstein cubic basis: b0=(1-t)³, b1=3t(1-t)², b2=3t²(1-t), b3=t³.
    let eval = |t: f64, c: [f64; 4]| -> f64 {
        let mt = 1.0 - t;
        c[0] * mt * mt * mt + 3.0 * c[1] * t * mt * mt + 3.0 * c[2] * t * t * mt + c[3] * t * t * t
    };
    let xs = [p0.0, p1.0, p2.0, p3.0];
    let ys = [p0.1, p1.1, p2.1, p3.1];

    let allowed_error = 0.01;
    let mut t = 0.5f64;
    let mut step = 0.25f64;
    for _ in 0..64 {
        let x = eval(t, xs);
        if (target - x).abs() < allowed_error {
            return eval(t, ys);
        }
        if x > target {
            t -= step;
        } else {
            t += step;
        }
        step /= 2.0;
    }
    // Pathological handles (x(t) non-monotonic) — the solver cannot
    // converge. Linear is the honest degradation: monotone, bounded,
    // and the renderer keeps moving.
    let slope = (right.y - left.y) / (right.x - left.x);
    left.y + slope * (target - left.x)
}
