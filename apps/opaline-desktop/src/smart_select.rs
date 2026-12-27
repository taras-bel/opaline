//! Smart select — element candidates read off flat pixels. No models,
//! no DOM access: classic computer vision over the shot's own bitmap,
//! re-authored from EditHere's detector discipline (their TypeScript
//! implementation is Noncommercial-licensed — the algorithms here are
//! the textbook versions, written for this pipeline).
//!
//! The observation that carries everything: UI elements are either
//! SOLID color regions (buttons, chips, navbars, cards with fills) or
//! OUTLINED regions (cards whose border traces the rectangle). Both are
//! detectable by quantizing colors and flood-filling connected
//! components; the first falls out as high fill ratio, the second as a
//! component that traces its own bounding box's perimeter.
//!
//! Coordinates are image pixels, like everything in the annotation
//! channel.

/// One detected element candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// x1, y1, x2, y2 in image pixels, normalized.
    pub rect: (f32, f32, f32, f32),
    /// Bounding-box area — the hierarchy sort key.
    pub area: f32,
    /// Solid fill (true) or outlined card (false) — how it was caught.
    pub solid: bool,
}

/// The detector's bounds. Elements smaller than this are noise the user
/// never means (text glyphs, icons inside buttons); a region covering
/// nearly the whole image is the page background, never the intent.
const MIN_DIM: usize = 12;
const MAX_IMAGE_FRACTION: f32 = 0.95;
/// Fill ratio above which a component is a solid region.
const SOLID_FILL: f32 = 0.70;
/// Fill ratio floor of the outline case: the border color itself is a
/// thin fraction of its own bounding box.
const OUTLINE_FILL_MIN: f32 = 0.02;
/// Perimeter coverage above which a sparse component is an outlined card.
const OUTLINE_PERIMETER: f32 = 0.80;
/// IoU above which two candidates are the same element seen twice. The
/// union in the denominator is the whole point: a button nested inside
/// a card overlaps its parent fully yet is NOT a duplicate — their
/// areas differ by an order, the union is the card, the ratio stays
/// small. Only near-identical rectangles — the solid and outline
/// readings of one element — ever reach this bar.
const DEDUP_IOU: f32 = 0.80;
/// The detector's output budget — beyond this the page is noise, and a
/// longer list dilutes the hover hierarchy anyway.
const MAX_CANDIDATES: usize = 220;

/// Quantize one pixel to 5 bits per channel. The grid is the detector's
/// central trade-off, and the shots being lossless PNGs tips it: flat
/// design-system fills are EXACTLY uniform, so fine quantization loses
/// nothing to compression noise — while coarse quantization actively
/// merges the bread-and-butter case of light interfaces, a #f0f0f5 card
/// on a #ffffff page (both vanish into one bucket at 4 bits, distinct
/// at 5). Anti-aliased fringe fragments into 1px components either way;
/// the minimum-dimension filter owns those.
#[inline]
fn quantize(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 >> 3) << 10) | ((g as u16 >> 3) << 5) | (b as u16 >> 3)
}

/// Detect element candidates in the shot's pixels. Pure — the same
/// bitmap always yields the same list, sorted by ascending area (the
/// hover hierarchy's order: innermost first).
pub fn detect_candidates(rgba: &[u8], w: usize, h: usize) -> Vec<Candidate> {
    if w < MIN_DIM * 2 || h < MIN_DIM * 2 || rgba.len() < w * h * 4 {
        return Vec::new();
    }
    // Quantized color keys per pixel.
    let mut keys = vec![0u16; w * h];
    for (i, px) in rgba.chunks_exact(4).take(w * h).enumerate() {
        keys[i] = quantize(px[0], px[1], px[2]);
    }
    // Connected components over equal keys, 4-connectivity. Iterative
    // flood fill — recursion on a megapixel image is a stack bet.
    let mut labels = vec![0u32; w * h];
    let mut next_label = 1u32;
    let mut stack = Vec::with_capacity(256);
    // Per-component stats, in label order: (count, min_x, min_y, max_x, max_y).
    let mut stats: Vec<(usize, usize, usize, usize, usize)> = Vec::new();
    for start in 0..w * h {
        if labels[start] != 0 {
            continue;
        }
        let key = keys[start];
        let label = next_label;
        next_label += 1;
        let (mut count, mut min_x, mut min_y, mut max_x, mut max_y) = (0usize, w, h, 0usize, 0usize);
        stack.push(start);
        labels[start] = label;
        while let Some(i) = stack.pop() {
            count += 1;
            let (x, y) = (i % w, i / w);
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            // 4-neighbors, same key, unlabeled.
            if x > 0 {
                let n = i - 1;
                if labels[n] == 0 && keys[n] == key {
                    labels[n] = label;
                    stack.push(n);
                }
            }
            if x + 1 < w {
                let n = i + 1;
                if labels[n] == 0 && keys[n] == key {
                    labels[n] = label;
                    stack.push(n);
                }
            }
            if y > 0 {
                let n = i - w;
                if labels[n] == 0 && keys[n] == key {
                    labels[n] = label;
                    stack.push(n);
                }
            }
            if y + 1 < h {
                let n = i + w;
                if labels[n] == 0 && keys[n] == key {
                    labels[n] = label;
                    stack.push(n);
                }
            }
        }
        stats.push((count, min_x, min_y, max_x, max_y));
    }

    // Components into candidates.
    let image_area = (w * h) as f32;
    let mut out: Vec<Candidate> = Vec::new();
    for (idx, (count, min_x, min_y, max_x, max_y)) in stats.iter().copied().enumerate() {
        let bw = max_x + 1 - min_x;
        let bh = max_y + 1 - min_y;
        if bw < MIN_DIM || bh < MIN_DIM {
            continue;
        }
        let bbox_area = (bw * bh) as f32;
        if bbox_area > image_area * MAX_IMAGE_FRACTION {
            continue;
        }
        let fill = count as f32 / bbox_area;
        let solid = fill >= SOLID_FILL;
        let outline = !solid
            && fill >= OUTLINE_FILL_MIN
            && perimeter_coverage(&labels, w, idx as u32 + 1, min_x, min_y, max_x, max_y) >= OUTLINE_PERIMETER;
        if !solid && !outline {
            continue;
        }
        out.push(Candidate {
            rect: (min_x as f32, min_y as f32, max_x as f32 + 1.0, max_y as f32 + 1.0),
            area: bbox_area,
            solid,
        });
    }

    // Dedupe: sorted by descending area, drop anything the union test
    // identifies as the same element in a second reading — while true
    // nesting (button in card, card in section) legitimately survives.
    out.sort_by(|a, b| b.area.partial_cmp(&a.area).unwrap_or(std::cmp::Ordering::Equal));
    let mut kept: Vec<Candidate> = Vec::new();
    'outer: for c in out {
        for k in &kept {
            if iou(c.rect, k.rect) >= DEDUP_IOU {
                continue 'outer;
            }
        }
        kept.push(c);
        if kept.len() >= MAX_CANDIDATES {
            break;
        }
    }
    // The hover hierarchy's order: smallest first — the innermost
    // element is the most specific intent.
    kept.sort_by(|a, b| a.area.partial_cmp(&b.area).unwrap_or(std::cmp::Ordering::Equal));
    kept
}

/// The fraction of the bounding box's perimeter ring occupied by the
/// component itself. An outlined card's border color traces its own
/// edges — coverage near 1; a noise blob's edges are mostly other
/// colors — coverage low.
fn perimeter_coverage(
    labels: &[u32],
    w: usize,
    target: u32,
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
) -> f32 {
    let mut total = 0usize;
    let mut hits = 0usize;
    for x in min_x..=max_x {
        total += 2;
        if labels[min_y * w + x] == target {
            hits += 1;
        }
        if labels[max_y * w + x] == target {
            hits += 1;
        }
    }
    for y in min_y + 1..max_y {
        total += 2;
        if labels[y * w + min_x] == target {
            hits += 1;
        }
        if labels[y * w + max_x] == target {
            hits += 1;
        }
    }
    if total == 0 {
        0.0
    } else {
        hits as f32 / total as f32
    }
}

/// Intersection over union — the dedupe measure. One for the same
/// rectangle twice, small for genuine nesting, zero for disjointness.
fn iou(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> f32 {
    let x1 = a.0.max(b.0);
    let y1 = a.1.max(b.1);
    let x2 = a.2.min(b.2);
    let y2 = a.3.min(b.3);
    let inter = if x2 > x1 && y2 > y1 { (x2 - x1) * (y2 - y1) } else { 0.0 };
    let area_a = (a.2 - a.0) * (a.3 - a.1);
    let area_b = (b.2 - b.0) * (b.3 - b.1);
    let union = area_a + area_b - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// The candidates containing a point, innermost first — the hover
/// hierarchy at one position. Index 0 is the most specific element;
/// cycling the index walks outward through the nesting.
pub fn hierarchy_at(candidates: &[Candidate], x: f32, y: f32) -> Vec<usize> {
    let mut out: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| x >= c.rect.0 && x < c.rect.2 && y >= c.rect.1 && y < c.rect.3)
        .map(|(i, _)| i)
        .collect();
    // Candidates are stored area-ascending, so the filter already rides
    // innermost-first — but sort explicitly: the storage order is a
    // detector detail this function must not secretly depend on.
    out.sort_by(|a, b| {
        candidates[*a]
            .area
            .partial_cmp(&candidates[*b].area)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paint a solid rect into a test canvas.
    fn fill(px: &mut [u8], w: usize, x1: usize, y1: usize, x2: usize, y2: usize, c: (u8, u8, u8)) {
        for y in y1..y2 {
            for x in x1..x2 {
                let i = (y * w + x) * 4;
                px[i] = c.0;
                px[i + 1] = c.1;
                px[i + 2] = c.2;
                px[i + 3] = 255;
            }
        }
    }

    #[test]
    fn solid_button_is_caught_exactly() {
        // A 100x40 red button at (50,60) on a white 300x300 page.
        let (w, h) = (300usize, 300usize);
        let mut px = vec![255u8; w * h * 4];
        fill(&mut px, w, 50, 60, 150, 100, (220, 40, 40));
        let found = detect_candidates(&px, w, h);
        let button = found
            .iter()
            .find(|c| (c.rect.0 - 50.0).abs() < 1.0 && (c.rect.1 - 60.0).abs() < 1.0);
        assert!(button.is_some(), "the button is detected: {found:?}");
        let b = button.unwrap();
        assert!(b.solid, "a filled button reads as solid");
        assert!(
            (b.rect.2 - 150.0).abs() < 1.0 && (b.rect.3 - 100.0).abs() < 1.0,
            "exact bounds: {:?}",
            b.rect
        );
    }

    #[test]
    fn outlined_card_is_caught_by_its_border() {
        // A card: 2px dark border, interior SAME white as the page —
        // only the outline exists as a component.
        let (w, h) = (300usize, 300usize);
        let mut px = vec![255u8; w * h * 4];
        for x in 40..240 {
            for t in 0..2usize {
                for yy in [30 + t, 198 + t] {
                    let i = (yy * w + x) * 4;
                    px[i] = 30;
                    px[i + 1] = 30;
                    px[i + 2] = 30;
                }
            }
        }
        for y in 30..200 {
            for t in 0..2usize {
                for xx in [40 + t, 238 + t] {
                    let i = (y * w + xx) * 4;
                    px[i] = 30;
                    px[i + 1] = 30;
                    px[i + 2] = 30;
                }
            }
        }
        let found = detect_candidates(&px, w, h);
        let card = found.iter().find(|c| {
            (c.rect.0 - 40.0).abs() < 2.0
                && (c.rect.1 - 30.0).abs() < 2.0
                && (c.rect.2 - 240.0).abs() < 2.0
                && (c.rect.3 - 200.0).abs() < 2.0
        });
        assert!(card.is_some(), "the outlined card is detected: {found:?}");
        assert!(!card.unwrap().solid, "an outline reads as outline");
    }

    #[test]
    fn nested_elements_keep_their_hierarchy() {
        // A solid card with a solid button inside — both detected, the
        // button first in the innermost-first order.
        let (w, h) = (300usize, 300usize);
        let mut px = vec![255u8; w * h * 4];
        fill(&mut px, w, 30, 30, 270, 270, (240, 240, 245));
        fill(&mut px, w, 60, 100, 180, 140, (40, 90, 220));
        let found = detect_candidates(&px, w, h);
        assert!(found.len() >= 2, "card and button both detected: {found:?}");
        let inside = hierarchy_at(&found, 100.0, 120.0);
        assert!(inside.len() >= 2, "both nest levels at the button's center: {inside:?}");
        let first = &found[inside[0]];
        assert!(first.area < found[inside[1]].area, "innermost first");
        assert!((first.rect.0 - 60.0).abs() < 1.0, "the innermost is the button: {:?}", first.rect);
    }

    #[test]
    fn noise_yields_nothing() {
        // Deterministic pseudo-random pixels — no connected structure,
        // no candidates. A detector that fires on noise is worse than
        // none: it teaches the user to distrust the highlight.
        let (w, h) = (200usize, 200usize);
        let mut px = vec![0u8; w * h * 4];
        let mut state = 0x12345678u32;
        for chunk in px.chunks_exact_mut(4) {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            chunk[0] = (state >> 24) as u8;
            chunk[1] = (state >> 16) as u8;
            chunk[2] = (state >> 8) as u8;
            chunk[3] = 255;
        }
        let found = detect_candidates(&px, w, h);
        assert!(found.len() <= 2, "noise is not structure: {} candidates", found.len());
    }

    #[test]
    fn full_image_background_is_never_a_candidate() {
        // A uniform page: the entire image is one solid component —
        // selecting "everything" is never the intent.
        let (w, h) = (200usize, 200usize);
        let px = vec![255u8; w * h * 4];
        assert!(detect_candidates(&px, w, h).is_empty(), "the page itself is not an element");
    }

    #[test]
    fn tiny_glyphs_are_not_elements() {
        // Text-sized blobs — under the minimum dimension — never fire.
        let (w, h) = (200usize, 200usize);
        let mut px = vec![255u8; w * h * 4];
        fill(&mut px, w, 50, 50, 56, 58, (30, 30, 30)); // a "letter", 6x8
        assert!(detect_candidates(&px, w, h).is_empty(), "glyphs are noise at this scale");
    }

    #[test]
    fn iou_separates_duplicates_from_nesting() {
        // The same rect twice — a duplicate by any reading.
        assert!(iou((10.0, 10.0, 100.0, 50.0), (11.0, 10.0, 101.0, 51.0)) > 0.8);
        // A button filling 8% of its card — nesting, never a duplicate.
        assert!(iou((30.0, 30.0, 270.0, 270.0), (60.0, 100.0, 180.0, 140.0)) < 0.1);
        // Disjoint is zero.
        assert_eq!(iou((0.0, 0.0, 10.0, 10.0), (20.0, 20.0, 30.0, 30.0)), 0.0);
    }

    #[test]
    fn detection_cost_on_a_real_size_shot() {
        // The detector runs once per shot arrival. This pins the cost
        // shape on a 1280x720 composite of many nested elements — the
        // worst realistic input. Not a hard timing assert (machines
        // differ), but a printed measurement plus a generous ceiling
        // that catches accidental quadratic regressions.
        let (w, h) = (1280usize, 720usize);
        let mut px = vec![255u8; w * h * 4];
        let mut rng = 0xabcdefu32;
        for i in 0..40usize {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let x = (rng as usize % (w - 200)) + 10;
            let y = ((rng >> 8) as usize % (h - 120)) + 10;
            fill(&mut px, w, x, y, x + 180, y + 100, ((i * 37 % 200 + 30) as u8, 90, 220));
            let _ = i;
        }
        let start = std::time::Instant::now();
        let found = detect_candidates(&px, w, h);
        let elapsed = start.elapsed();
        eprintln!("detect 1280x720: {:?} for {} candidates", elapsed, found.len());
        assert!(elapsed < std::time::Duration::from_secs(2), "detection must never be quadratic: {elapsed:?}");
    }

    #[test]
    fn hierarchy_walks_outward() {
        // Three nesting levels — section, card, button.
        let (w, h) = (400usize, 400usize);
        let mut px = vec![255u8; w * h * 4];
        fill(&mut px, w, 20, 20, 380, 380, (245, 245, 250));
        fill(&mut px, w, 60, 60, 340, 300, (235, 235, 240));
        fill(&mut px, w, 100, 100, 200, 140, (40, 90, 220));
        let found = detect_candidates(&px, w, h);
        let inside = hierarchy_at(&found, 150.0, 120.0);
        assert_eq!(inside.len(), 3, "three levels at the button: {inside:?}");
        let areas: Vec<f32> = inside.iter().map(|i| found[*i].area).collect();
        assert!(areas[0] < areas[1] && areas[1] < areas[2], "outward is ascending: {areas:?}");
    }
}
