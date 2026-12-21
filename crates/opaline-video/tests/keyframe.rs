//! Mathematical verification of the keyframe engine — exact values
//! where exactness exists, proven properties where it doesn't.

use opaline_video::keyframe::{Keyframe, Point};

#[test]
fn linear_interpolation_is_exact() {
    let kf = Keyframe::from_points(vec![Point::linear(0.0, 10.0), Point::linear(100.0, 210.0)]);
    assert!((kf.value_at(50.0) - 110.0).abs() < 1e-9);
    assert!((kf.value_at(0.0) - 10.0).abs() < 1e-9);
    assert!((kf.value_at(100.0) - 210.0).abs() < 1e-9);
    // quarter point
    assert!((kf.value_at(25.0) - 60.0).abs() < 1e-9);
}

#[test]
fn constant_holds_left_value_until_point() {
    let kf = Keyframe::from_points(vec![Point::linear(0.0, 5.0), Point::constant(50.0, 99.0)]);
    // the whole segment up to the right point reads the LEFT value
    assert!((kf.value_at(25.0) - 5.0).abs() < 1e-9);
    assert!((kf.value_at(49.999) - 5.0).abs() < 1e-9);
    // AT the right point the value arrives — jump discontinuity by design
    assert!((kf.value_at(50.0) - 99.0).abs() < 1e-9);
}

#[test]
fn bezier_passes_through_both_endpoints() {
    let kf = Keyframe::from_points(vec![Point::bezier(10.0, 100.0), Point::bezier(90.0, 300.0)]);
    // a curve that misses its endpoints is not a keyframe curve at all
    assert!((kf.value_at(10.0) - 100.0).abs() < 0.5, "left endpoint: {}", kf.value_at(10.0));
    assert!((kf.value_at(90.0) - 300.0).abs() < 0.5, "right endpoint: {}", kf.value_at(90.0));
}

#[test]
fn default_bezier_is_ease_in_out() {
    // segment (0,0) → (100,100) with default handles: horizontal
    // departure AND horizontal arrival means: slow start, fast middle,
    // slow finish — and the curve must be symmetric about its midpoint.
    let kf = Keyframe::from_points(vec![Point::bezier(0.0, 0.0), Point::bezier(100.0, 100.0)]);

    let at = |x: f64| kf.value_at(x);
    // monotonic non-decreasing across the whole span
    let mut prev = at(0.0);
    for i in 1..=100 {
        let v = at(i as f64);
        assert!(v >= prev - 1e-6, "monotonicity broken at {i}: {prev} -> {v}");
        prev = v;
    }
    // midpoint is the center of symmetry for this symmetric curve
    assert!((at(50.0) - 50.0).abs() < 1.0, "midpoint: {}", at(50.0));
    // ease-in: the first quarter moves LESS than linear (slow departure)
    assert!(at(25.0) < 25.0, "first quarter should lag linear: {}", at(25.0));
    // ease-out: the third quarter is AHEAD of linear's complement — symmetric check
    assert!(at(75.0) > 75.0, "third quarter should lead linear: {}", at(75.0));
    // symmetry: v(x) + v(100-x) = 100 for the symmetric ease
    let sum = at(20.0) + at(80.0);
    assert!((sum - 100.0).abs() < 1.0, "symmetry broken: {}", sum);
}

#[test]
fn single_point_is_constant_everywhere() {
    let kf = Keyframe::constant(42.0);
    assert!((kf.value_at(0.0) - 42.0).abs() < 1e-9);
    assert!((kf.value_at(1.0) - 42.0).abs() < 1e-9);
    assert!((kf.value_at(99999.0) - 42.0).abs() < 1e-9);
}

#[test]
fn empty_keyframe_is_zero() {
    let kf = Keyframe::from_points(vec![]);
    assert!((kf.value_at(50.0)).abs() < 1e-9);
}

#[test]
fn clamping_outside_range() {
    let kf = Keyframe::from_points(vec![Point::linear(10.0, 5.0), Point::linear(20.0, 15.0)]);
    assert!((kf.value_at(0.0) - 5.0).abs() < 1e-9, "before range clamps to first");
    assert!((kf.value_at(999.0) - 15.0).abs() < 1e-9, "after range clamps to last");
}

#[test]
fn insertion_orders_and_overwrites() {
    let mut kf = Keyframe::constant(0.0);
    kf.insert(Point::linear(50.0, 100.0));
    kf.insert(Point::linear(10.0, 20.0));
    kf.insert(Point::linear(90.0, 200.0));
    let xs: Vec<f64> = kf.points().iter().map(|p| p.x).collect();
    let mut sorted = xs.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(xs, sorted, "points must stay sorted after out-of-order insertion");

    // overwrite at same x — last write wins
    kf.insert(Point::linear(50.0, 777.0));
    assert!((kf.value_at(50.0) - 777.0).abs() < 1e-9);
    assert_eq!(kf.points().iter().filter(|p| p.x == 50.0).count(), 1, "no duplicate x");
}

#[test]
fn multi_segment_evaluation() {
    // three segments, mixed modes — the machine that real timelines use
    let kf = Keyframe::from_points(vec![
        Point::linear(0.0, 0.0),
        Point::linear(10.0, 100.0),
        Point::constant(20.0, 100.0), // hold
        Point::linear(30.0, 0.0),
    ]);
    assert!((kf.value_at(5.0) - 50.0).abs() < 1e-9);
    assert!((kf.value_at(15.0) - 100.0).abs() < 1e-9, "constant segment holds");
    assert!((kf.value_at(25.0) - 50.0).abs() < 1e-9, "third segment descends");
}

#[test]
fn pathological_handles_degrade_to_linear_not_hang() {
    // handles that make x(t) non-monotonic — the solver cannot converge
    // by bisection. The contract: an answer, wrong-eased but bounded,
    // never a hang. The test completing at all IS the assertion.
    let mut p = Point::bezier(0.0, 0.0);
    p.handle_right = (2.0, 0.0); // x-control far past the segment end
    let mut q = Point::bezier(100.0, 100.0);
    q.handle_left = (-1.0, 1.0); // x-control far before the segment start
    let kf = Keyframe::from_points(vec![p, q]);
    let v = kf.value_at(50.0);
    assert!(v.is_finite(), "must produce a finite answer, got {v}");
}

#[test]
fn delta_reads_speed() {
    let kf = Keyframe::from_points(vec![Point::linear(0.0, 0.0), Point::linear(100.0, 200.0)]);
    // slope 2 per frame — the delta at any interior frame is 2
    assert!((kf.delta_at(50.0) - 2.0).abs() < 1e-9);
}
