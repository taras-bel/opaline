//! The design studio's annotation layer — the visual feedback channel.
//!
//! The user draws on the shot: a drag is a region, a click is a point —
//! no mode switch, EditHere's own discipline (point for a word, box for
//! an area) without the toolbar. Every annotation carries a number that
//! is burned into the pixels BOTH ways: what the user sees in the panel
//! and what the agent receives as a vision attachment are the same image,
//! so "2. [region]" in the text and the badge on the picture can never
//! disagree. Coordinates are image pixels, never CSS pixels — the layout
//! translation charter owns the conversion doctrine.

/// One annotation on the shot. Coordinates are IMAGE pixels of the shot
/// it was drawn on — the bitmap's own coordinate space, independent of
/// how the panel happens to scale the image for display.
#[derive(Clone, Debug, PartialEq)]
pub enum AnnShape {
    /// x1, y1, x2, y2 — normalized so x1 <= x2, y1 <= y2.
    Region(f32, f32, f32, f32),
    /// x, y — a pin for a word or an icon too small for a box.
    Point(f32, f32),
    /// A moved element: the ORIGINAL bounds plus the displacement the
    /// user dragged — never a target rectangle. The agent reads intent
    /// ("this thing goes there"), not geometry to replicate: the layout
    /// charter owns the translation into DOM structure.
    Move {
        rect: (f32, f32, f32, f32),
        dx: f32,
        dy: f32,
    },
}

/// The in-progress gesture's kind. The grammar is the one design tools
/// taught everyone: a drag starting on empty pixels is a marquee, a
/// drag starting ON a detected element moves that element. There is no
/// mode switch — the press point decides, exactly like Figma's canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnnDrag {
    /// Freehand: start and current, image pixels.
    Region { start: (f32, f32), cur: (f32, f32) },
    /// Explode: the candidate's ORIGINAL rect plus start and current of
    /// the pointer — the displacement is cur - start, applied to rect.
    Move { rect: (f32, f32, f32, f32), start: (f32, f32), cur: (f32, f32) },
}

impl AnnDrag {
    /// The pointer positions regardless of kind.
    pub fn positions(&self) -> ((f32, f32), (f32, f32)) {
        match *self {
            AnnDrag::Region { start, cur } => (start, cur),
            AnnDrag::Move { start, cur, .. } => (start, cur),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Annotation {
    pub number: usize,
    pub shape: AnnShape,
    pub note: String,
}

/// The drag classifier: movement past this many image pixels makes the
/// gesture a region, anything smaller completes as a point. Chosen so a
/// shaky click never spawns a degenerate 3px box nobody can see.
pub const CLICK_DRAG_THRESHOLD: f32 = 8.0;

/// Classify a completed gesture. Pure — the interaction layer feeds raw
/// start/end positions and never thinks about kinds.
pub fn classify_gesture(start: (f32, f32), end: (f32, f32)) -> AnnShape {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    if dx.hypot(dy) < CLICK_DRAG_THRESHOLD {
        AnnShape::Point(start.0, start.1)
    } else {
        AnnShape::Region(
            start.0.min(end.0),
            start.1.min(end.1),
            start.0.max(end.0),
            start.1.max(end.1),
        )
    }
}

/// Map a pointer position in panel space into image pixels. The panel
/// scales the bitmap to fit; annotations must land in the bitmap's own
/// coordinate space or every number the agent reads is wrong by the
/// scale factor. Pure.
pub fn panel_to_image(
    pos: (f32, f32),
    image_rect: (f32, f32, f32, f32),
    image_size: (u32, u32),
) -> Option<(f32, f32)> {
    let (rx, ry, rw, rh) = image_rect;
    if rw <= 0.0 || rh <= 0.0 {
        return None;
    }
    let x = (pos.0 - rx) * image_size.0 as f32 / rw;
    let y = (pos.1 - ry) * image_size.1 as f32 / rh;
    if x < 0.0 || y < 0.0 || x >= image_size.0 as f32 || y >= image_size.1 as f32 {
        return None;
    }
    Some((x, y))
}

/// The structured text the agent receives. The geometric truth: headless
/// chromium captures at device scale 1 (the width probe pins it — ask
/// 390, receive exactly 390 pixels), so a screenshot pixel IS the
/// document's CSS pixel at the stated viewport width, y measured from
/// the page's top. The annotated image rides as the attachment with the
/// same numbers burned in, so vision and text cross-check.
pub fn compile_feedback(annotations: &[Annotation], viewport: u32) -> String {
    let mut out = format!("[разметка снимка — viewport {viewport}px; координаты в пикселях снимка, которые при масштабе захвата 1:1 совпадают с CSS-пикселями документа на этой ширине, отсчёт от верха страницы]\n");
    for a in annotations {
        let geom = match a.shape {
            AnnShape::Region(x1, y1, x2, y2) => {
                format!("регион [{x1:.0},{y1:.0} → {x2:.0},{y2:.0}]")
            }
            AnnShape::Point(x, y) => format!("точка [{x:.0},{y:.0}]"),
            AnnShape::Move { rect, dx, dy } => format!(
                "перемещение элемента [{:.0},{:.0} → {:.0},{:.0}] на смещение ({:+.0},{:+.0})",
                rect.0, rect.1, rect.2, rect.3, dx, dy
            ),
        };
        let note = if a.note.trim().is_empty() {
            "(без текста — смысл по контексту)".to_string()
        } else {
            a.note.clone()
        };
        out.push_str(&format!("{}. {}: {}\n", a.number, geom, note));
    }
    out
}

/// The composite revision: one hash folding everything the drawn
/// surface depends on — the shot's generation, every annotation, the
/// in-progress gesture, and the display size (the cache stores pixels
/// already resized for the panel). design.rs and App::paint both hash
/// through this — two implementations of the same key would drift.
pub fn composite_revision(
    generation: u64,
    annotations: &[Annotation],
    disp_w: f32,
    disp_h: f32,
) -> u64 {
    let mut rev = generation.wrapping_mul(0x100000001b3).wrapping_add(disp_w.to_bits() as u64).wrapping_add((disp_h.to_bits() as u64) << 1);
    for a in annotations {
        rev = rev.wrapping_mul(31).wrapping_add(a.number as u64);
        // The note is NOT in this hash on purpose: badges burn only
        // numbers, so the pixels cannot depend on the text — and a hash
        // that includes it recomposites a megapixel image on every
        // keystroke of the note input (the strip's lag, measured live).
        let coords: [f32; 6] = match a.shape {
            AnnShape::Region(x1, y1, x2, y2) => [x1, y1, x2, y2, 0.0, 0.0],
            AnnShape::Point(x, y) => [x, y, 0.0, 0.0, 0.0, 0.0],
            AnnShape::Move { rect, dx, dy } => [rect.0, rect.1, rect.2, rect.3, dx, dy],
        };
        for v in coords {
            rev = rev.wrapping_mul(31).wrapping_add(v.to_bits() as u64);
        }
    }
    rev
}

/// Map a window-space pointer position onto the image, CLAMPED to the
/// image bounds — the mid-drag counterpart of panel_to_image. A drag
/// that leaves the surface keeps updating at the edge instead of dying:
/// the user overshooting by a few pixels still means the edge.
pub fn panel_to_image_clamped(
    pos: (f32, f32),
    image_rect: (f32, f32, f32, f32),
    image_size: (u32, u32),
) -> (f32, f32) {
    let (rx, ry, rw, rh) = image_rect;
    if rw <= 0.0 || rh <= 0.0 {
        return (0.0, 0.0);
    }
    let x = ((pos.0 - rx) * image_size.0 as f32 / rw).clamp(0.0, image_size.0 as f32 - 1.0);
    let y = ((pos.1 - ry) * image_size.1 as f32 / rh).clamp(0.0, image_size.1 as f32 - 1.0);
    (x, y)
}

// ── pixel compositing ─────────────────────────────────────────────

/// Accent orange — reads on both light and dark shots.
const ACCENT: (u8, u8, u8) = (255, 120, 40);
const BADGE_BG: (u8, u8, u8) = (20, 20, 24);
const BADGE_FG: (u8, u8, u8) = (255, 255, 255);

/// 3x5 pixel font for digits, scaled at render time. A tiny embedded
/// font is honest: no font-file dependency for ten digits, crisp at any
/// scale, and visually deliberate — the badges read as instrumentation,
/// not as page content.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111], // 0
    [0b010, 0b110, 0b010, 0b010, 0b111], // 1
    [0b111, 0b001, 0b111, 0b100, 0b111], // 2
    [0b111, 0b001, 0b111, 0b001, 0b111], // 3
    [0b101, 0b101, 0b111, 0b001, 0b001], // 4
    [0b111, 0b100, 0b111, 0b001, 0b111], // 5
    [0b111, 0b100, 0b111, 0b101, 0b111], // 6
    [0b111, 0b001, 0b010, 0b010, 0b010], // 7
    [0b111, 0b101, 0b111, 0b101, 0b111], // 8
    [0b111, 0b101, 0b111, 0b001, 0b111], // 9
];

fn put(px: &mut [u8], w: usize, h: usize, x: i64, y: i64, c: (u8, u8, u8)) {
    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
        let i = (y as usize * w + x as usize) * 4;
        px[i] = c.0;
        px[i + 1] = c.1;
        px[i + 2] = c.2;
        px[i + 3] = 255;
    }
}

fn fill_rect(px: &mut [u8], w: usize, h: usize, x: i64, y: i64, rw: i64, rh: i64, c: (u8, u8, u8)) {
    for yy in y..y + rh {
        for xx in x..x + rw {
            put(px, w, h, xx, yy, c);
        }
    }
}

fn stroke_rect(px: &mut [u8], w: usize, h: usize, x1: i64, y1: i64, x2: i64, y2: i64, t: i64, c: (u8, u8, u8)) {
    for i in 0..t {
        for xx in x1..=x2 {
            put(px, w, h, xx, y1 + i, c);
            put(px, w, h, xx, y2 - i, c);
        }
        for yy in y1..=y2 {
            put(px, w, h, x1 + i, yy, c);
            put(px, w, h, x2 - i, yy, c);
        }
    }
}

/// A dashed stroke — the grammar of "was here": every third pixel of
/// the perimeter, one pixel thin.
fn dashed_rect(px: &mut [u8], w: usize, h: usize, x1: i64, y1: i64, x2: i64, y2: i64, t: i64, c: (u8, u8, u8)) {
    for i in 0..t {
        for xx in x1..=x2 {
            if (xx - x1) % 3 != 0 {
                put(px, w, h, xx, y1 + i, c);
                put(px, w, h, xx, y2 - i, c);
            }
        }
        for yy in y1..=y2 {
            if (yy - y1) % 3 != 0 {
                put(px, w, h, x1 + i, yy, c);
                put(px, w, h, x2 - i, yy, c);
            }
        }
    }
}

/// One digit of a badge at scale s, origin at the digit's top-left.
fn draw_digit(px: &mut [u8], w: usize, h: usize, d: usize, x: i64, y: i64, s: i64, c: (u8, u8, u8)) {
    let glyph = DIGITS[d % 10];
    for (row, bits) in glyph.iter().enumerate() {
        for col in 0..3 {
            if bits >> (2 - col) & 1 == 1 {
                fill_rect(px, w, h, x + col as i64 * s, y + row as i64 * s, s, s, c);
            }
        }
    }
}

/// The numbered badge: dark chip, white digits, sized to its content.
fn draw_badge(px: &mut [u8], w: usize, h: usize, number: usize, x: i64, y: i64) {
    let s = 3i64; // digit scale — 9x15 px per digit, readable at any zoom
    let digits = number.max(1).to_string();
    let n = digits.len() as i64;
    let bw = n * 4 * s - s + 8;
    let bh = 5 * s + 6;
    fill_rect(px, w, h, x, y, bw, bh, BADGE_BG);
    let mut cx = x + 4;
    for ch in digits.chars() {
        draw_digit(px, w, h, ch.to_digit(10).unwrap_or(0) as usize, cx, y + 3, s, BADGE_FG);
        cx += 4 * s;
    }
}

/// Render every annotation into a COPY of the shot's pixels. The base
/// is never mutated — the composite is a derived artifact, rebuilt when
/// annotations change. The in-progress gesture and the smart-select
/// hover are NOT here on purpose: they repaint per mousemove, so they
/// ride as vector overlays in App::paint instead of reburning a
/// megapixel composite at pointer rate.
pub fn render_annotations(
    base: &[u8],
    w: usize,
    h: usize,
    annotations: &[Annotation],
) -> Vec<u8> {
    let mut px = base.to_vec();
    for a in annotations {
        match a.shape {
            AnnShape::Region(x1, y1, x2, y2) => {
                stroke_rect(&mut px, w, h, x1 as i64, y1 as i64, x2 as i64, y2 as i64, 2, ACCENT);
                // The badge sits above the box's top-left corner unless
                // that would clip off-image — then inside the box.
                let badge_y = if y1 as i64 >= 22 { y1 as i64 - 22 } else { y1 as i64 + 2 };
                draw_badge(&mut px, w, h, a.number, x1 as i64 + 2, badge_y);
            }
            AnnShape::Point(x, y) => {
                let (cx, cy) = (x as i64, y as i64);
                for dy in -6i64..=6 {
                    for dx in -6i64..=6 {
                        if dx * dx + dy * dy <= 36 {
                            put(&mut px, w, h, cx + dx, cy + dy, ACCENT);
                        }
                    }
                }
                draw_badge(&mut px, w, h, a.number, cx + 9, cy - 10);
            }
            AnnShape::Move { rect, dx, dy } => {
                let (x1, y1, x2, y2) = rect;
                // Where it was — dashed and dim: the ghost of the old
                // position. Where it goes — solid and bright, displaced
                // exactly by the user's gesture.
                dashed_rect(&mut px, w, h, x1 as i64, y1 as i64, x2 as i64, y2 as i64, 1, ACCENT);
                stroke_rect(
                    &mut px, w, h,
                    (x1 + dx) as i64, (y1 + dy) as i64,
                    (x2 + dx) as i64, (y2 + dy) as i64,
                    2, ACCENT,
                );
                draw_badge(&mut px, w, h, a.number, (x1 + dx) as i64 + 2, (y1 + dy) as i64 - 22);
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gesture_classification_split() {
        // A click — sub-threshold jitter — is a point at the START.
        assert_eq!(classify_gesture((50.0, 60.0), (53.0, 62.0)), AnnShape::Point(50.0, 60.0));
        // A drag is a region, normalized regardless of direction.
        assert_eq!(
            classify_gesture((100.0, 100.0), (40.0, 60.0)),
            AnnShape::Region(40.0, 60.0, 100.0, 100.0)
        );
        // Exactly at the threshold the gesture is a region — the user
        // demonstrably meant to drag.
        let end = (8.0, 0.0);
        assert!(matches!(classify_gesture((0.0, 0.0), end), AnnShape::Region(..)));
    }

    #[test]
    fn panel_mapping_inverts_the_display_scale() {
        // A 390x844 image displayed at half size: panel (97.5, 211) is
        // image (195, 422). Outside the image is None, never a phantom.
        let rect = (0.0, 0.0, 195.0, 422.0);
        assert_eq!(panel_to_image((97.5, 211.0), rect, (390, 844)), Some((195.0, 422.0)));
        assert_eq!(panel_to_image((300.0, 10.0), rect, (390, 844)), None);
        assert_eq!(panel_to_image((-1.0, 10.0), rect, (390, 844)), None);
        // Degenerate rects never divide by zero.
        assert_eq!(panel_to_image((0.0, 0.0), (0.0, 0.0, 0.0, 0.0), (390, 844)), None);
    }

    #[test]
    fn feedback_compilation_names_everything() {
        let anns = vec![
            Annotation { number: 1, shape: AnnShape::Region(10.0, 20.0, 100.0, 60.0), note: "оранжевая как наушники".into() },
            Annotation { number: 2, shape: AnnShape::Point(50.0, 200.0), note: String::new() },
        ];
        let text = compile_feedback(&anns, 390);
        assert!(text.contains("viewport 390px"), "the viewport is named: {text}");
        assert!(text.contains("CSS-пикселями документа"), "the pixel doctrine rides: {text}");
        assert!(text.contains("1. регион [10,20 → 100,60]: оранжевая как наушники"), "region line: {text}");
        assert!(text.contains("2. точка [50,200]:"), "point line: {text}");
        assert!(text.contains("без текста"), "empty notes are explicit, not silent: {text}");
    }

    #[test]
    fn move_feedback_carries_original_bounds_and_displacement() {
        let anns = vec![Annotation {
            number: 1,
            shape: AnnShape::Move { rect: (10.0, 20.0, 100.0, 60.0), dx: 150.0, dy: 40.0 },
            note: "кнопку сюда".into(),
        }];
        let text = compile_feedback(&anns, 390);
        assert!(
            text.contains("1. перемещение элемента [10,20 → 100,60] на смещение (+150,+40): кнопку сюда"),
            "original bounds plus displacement, never a target rect: {text}"
        );
    }

    #[test]
    fn move_compositing_shows_both_positions() {
        let w = 120usize;
        let h = 60usize;
        let base = vec![255u8; w * h * 4];
        let anns = vec![Annotation {
            number: 1,
            shape: AnnShape::Move { rect: (10.0, 10.0, 30.0, 30.0), dx: 60.0, dy: 10.0 },
            note: String::new(),
        }];
        let out = render_annotations(&base, w, h, &anns);
        let at = |x: usize, y: usize| (out[(y * w + x) * 4], out[(y * w + x) * 4 + 1]);
        // The original position's edge — dashed, so the perimeter is
        // mostly but not entirely accent; probe a few pixels along it.
        let mut hits = 0;
        for x in 10..=30 {
            if at(x, 10) == ACCENT_2 {
                hits += 1;
            }
        }
        assert!(hits > 5 && hits < 20, "the ghost is dashed: {hits} of 21");
        // The displaced position's edge is solid accent at (70..90, 20).
        assert_eq!(at(80, 20), ACCENT_2, "the target rect is burned");
    }

    #[test]
    fn compositing_burns_what_the_user_sees() {
        // A 40x40 white canvas; one region and one point.
        let w = 40usize;
        let h = 40usize;
        let base = vec![255u8; w * h * 4];
        let anns = vec![
            Annotation { number: 1, shape: AnnShape::Region(5.0, 25.0, 20.0, 35.0), note: String::new() },
            Annotation { number: 2, shape: AnnShape::Point(30.0, 8.0), note: String::new() },
        ];
        let out = render_annotations(&base, w, h, &anns);
        let at = |x: usize, y: usize| (out[(y * w + x) * 4], out[(y * w + x) * 4 + 1]);
        // Region border is accent-orange on the top edge.
        assert_eq!(at(10, 25), ACCENT_2, "border burned");
        // Interior untouched.
        assert_eq!(at(10, 30).0, 255, "interior intact");
        // Badge background: region (5,25)-(20,35) puts the chip at
        // x1+2=7, y1-22=3 — its interior pixel (10, 6) is the dark chip.
        assert_eq!(at(10, 6).0, 20, "badge chip burned");
        // The point's circle.
        assert_eq!(at(30, 8), ACCENT_2, "pin dot burned");
        // The base was never mutated.
        assert!(base.iter().all(|b| *b == 255), "base immutable");
    }

    #[test]
    fn clamped_mapping_holds_the_edge() {
        let rect = (0.0, 0.0, 195.0, 422.0);
        // Inside maps exactly like the strict version.
        assert_eq!(panel_to_image_clamped((97.5, 211.0), rect, (390, 844)), (195.0, 422.0));
        // Outside clamps to the edge instead of vanishing.
        assert_eq!(panel_to_image_clamped((400.0, 10.0), rect, (390, 844)), (389.0, 20.0));
        assert_eq!(panel_to_image_clamped((-50.0, -50.0), rect, (390, 844)), (0.0, 0.0));
    }

    #[test]
    fn revision_tracks_everything_it_draws() {
        let anns = vec![Annotation { number: 1, shape: AnnShape::Point(10.0, 10.0), note: "a".into() }];
        let base = composite_revision(1, &anns, 300.0, 600.0);
        // A note edit does NOT rekey — the badge burns only the number,
        // so the pixels are provably identical. The inverse caused the
        // note-input lag: every keystroke recomposited the whole shot.
        let mut edited = anns.clone();
        edited[0].note = "b".into();
        assert_eq!(base, composite_revision(1, &edited, 300.0, 600.0));
        // A new shot rekeys.
        assert_ne!(base, composite_revision(2, &anns, 300.0, 600.0));
        // A resize rekeys — the cache stores display-sized pixels.
        assert_ne!(base, composite_revision(1, &anns, 301.0, 600.0));
        // Stability: same inputs, same key.
        assert_eq!(base, composite_revision(1, &anns, 300.0, 600.0));
    }

    // ACCENT as a tuple for the two-component comparisons above.
    const ACCENT_2: (u8, u8) = (255, 120);
}
