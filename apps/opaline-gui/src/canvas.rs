//! Spatial session workspace (the OpenCove idea): an infinite pan/zoom canvas
//! where every session is a card. Cards are draggable, the background pans,
//! the wheel zooms, and clicking a card opens that session.
//!
//! The layout math is pure (world <-> screen transforms, grid placement, hit
//! testing) and unit-tested; only `ui` touches egui.

use eframe::egui::{self, Pos2, Rect, Vec2};
use opaline_client::SessionInfo;
use std::collections::HashMap;

pub const CARD: Vec2 = Vec2::new(220.0, 110.0);
/// Smaller card for a project file.
pub const CARD_FILE: Vec2 = Vec2::new(180.0, 46.0);

/// What a click on the canvas hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasClick {
    Session(String),
    File(String),
}

pub struct CanvasState {
    /// Screen offset of the world origin.
    pub offset: Vec2,
    pub zoom: f32,
    /// World position of each session card.
    pub cards: HashMap<String, Pos2>,
    /// World position of each project file card.
    pub file_cards: HashMap<String, Pos2>,
    /// Card being dragged, or the background when None during a drag.
    drag_card: Option<String>,
    /// File card being dragged.
    drag_file: Option<String>,
    dragging_background: bool,
    /// Set when the layout changed and should be persisted.
    pub dirty: bool,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            offset: Vec2::new(24.0, 24.0),
            zoom: 1.0,
            cards: HashMap::new(),
            file_cards: HashMap::new(),
            drag_card: None,
            drag_file: None,
            dragging_background: false,
            dirty: false,
        }
    }
}

/// Where the layout is persisted (`%APPDATA%\opaline\canvas.json` on Windows,
/// XDG config elsewhere).
pub fn layout_path() -> std::path::PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(std::path::PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from)
    }
    .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
    .unwrap_or_else(std::env::temp_dir);
    base.join("opaline").join("canvas.json")
}

/// Grid slot for the `i`-th card (world coordinates).
pub fn grid_pos(i: usize) -> Pos2 {
    let cols = 4;
    let x = (i % cols) as f32 * (CARD.x + 24.0);
    let y = (i / cols) as f32 * (CARD.y + 24.0);
    Pos2::new(x, y)
}

pub fn world_to_screen(offset: Vec2, zoom: f32, p: Pos2) -> Pos2 {
    (p.to_vec2() * zoom + offset).to_pos2()
}

pub fn screen_to_world(offset: Vec2, zoom: f32, p: Pos2) -> Pos2 {
    ((p.to_vec2() - offset) / zoom).to_pos2()
}

/// Topmost card containing the world point (iteration order is stable enough
/// for non-overlapping cards; overlapping picks the last inserted).
pub fn hit_card(cards: &HashMap<String, Pos2>, world: Pos2) -> Option<String> {
    let mut hits: Vec<(&String, &Pos2)> = cards
        .iter()
        .filter(|(_, p)| Rect::from_min_size(**p, CARD).contains(world))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(b.0));
    hits.last().map(|(id, _)| (*id).clone())
}

impl CanvasState {
    /// Persistable layout: pan, zoom and card positions (drag state is not).
    pub fn to_layout_json(&self) -> String {
        let cards: std::collections::BTreeMap<&String, [f32; 2]> = self
            .cards
            .iter()
            .map(|(id, p)| (id, [p.x, p.y]))
            .collect();
        let files: std::collections::BTreeMap<&String, [f32; 2]> = self
            .file_cards
            .iter()
            .map(|(id, p)| (id, [p.x, p.y]))
            .collect();
        serde_json::json!({
            "format": "opaline-canvas/v1",
            "offset": [self.offset.x, self.offset.y],
            "zoom": self.zoom,
            "cards": cards,
            "files": files,
        })
        .to_string()
    }

    /// Restore a saved layout; malformed or foreign JSON yields None.
    pub fn from_layout_json(text: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        if v.get("format")?.as_str()? != "opaline-canvas/v1" {
            return None;
        }
        let off = v.get("offset")?.as_array()?;
        let mut s = CanvasState {
            offset: Vec2::new(off.first()?.as_f64()? as f32, off.get(1)?.as_f64()? as f32),
            zoom: v.get("zoom")?.as_f64()? as f32,
            ..Default::default()
        };
        if let Some(cards) = v.get("cards").and_then(|c| c.as_object()) {
            for (id, p) in cards {
                let a = p.as_array()?;
                s.cards.insert(
                    id.clone(),
                    Pos2::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32),
                );
            }
        }
        // File cards were added later: older layouts simply have none.
        if let Some(files) = v.get("files").and_then(|c| c.as_object()) {
            for (id, p) in files {
                let a = p.as_array()?;
                s.file_cards.insert(
                    id.clone(),
                    Pos2::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32),
                );
            }
        }
        s.zoom = s.zoom.clamp(0.25, 2.5);
        Some(s)
    }

    /// Write the layout, creating the directory if needed.
    pub fn save(&self) -> std::io::Result<()> {
        let path = layout_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.to_layout_json())
    }

    /// Read the saved layout, if any.
    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(layout_path()).ok()?;
        Self::from_layout_json(&text)
    }

    /// Give every project file a card slot the first time it is seen.
    pub fn ensure_files(&mut self, files: &[String]) {
        for f in files {
            if !self.file_cards.contains_key(f) {
                let slot = self.cards.len() + self.file_cards.len();
                self.file_cards.insert(f.clone(), grid_pos(slot));
                self.dirty = true;
            }
        }
    }

    /// Give every session a card slot the first time it is seen.
    pub fn ensure_cards(&mut self, sessions: &[SessionInfo]) {
        for s in sessions {
            if !self.cards.contains_key(&s.id) {
                let slot = self.cards.len();
                self.cards.insert(s.id.clone(), grid_pos(slot));
            }
        }
    }

    /// Draw the canvas (sessions and project files with their links);
    /// returns what was clicked.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        sessions: &[SessionInfo],
        selected: Option<&str>,
        files: &[String],
        links: &[(String, String)],
    ) -> Option<CanvasClick> {
        self.ensure_cards(sessions);
        self.ensure_files(files);
        let (rect, resp) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let bg = ui.visuals().extreme_bg_color;
        painter.rect_filled(rect, 0, bg);

        // Dotted grid for spatial orientation.
        let step = 32.0 * self.zoom;
        if step > 8.0 {
            let dot = egui::Color32::from_gray(if ui.visuals().dark_mode { 60 } else { 200 });
            let x0 = rect.min.x + self.offset.x.rem_euclid(step);
            let y0 = rect.min.y + self.offset.y.rem_euclid(step);
            let mut y = y0;
            while y < rect.max.y {
                let mut x = x0;
                while x < rect.max.x {
                    painter.circle_filled(Pos2::new(x, y), 1.0, dot);
                    x += step;
                }
                y += step;
            }
        }

        // Zoom around the pointer.
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                let old = self.zoom;
                self.zoom = (self.zoom * (1.0 + scroll * 0.0015)).clamp(0.25, 2.5);
                if let Some(pointer) = ui.input(|i| i.pointer.hover_pos()) {
                    // Keep the world point under the cursor fixed.
                    let world = screen_to_world(self.offset, old, pointer);
                    self.offset = pointer.to_vec2() - world.to_vec2() * self.zoom;
                }
                self.dirty = true;
            }
        }

        // Relations between files, drawn behind the cards.
        for (a, b) in links {
            let (Some(pa), Some(pb)) = (self.file_cards.get(a), self.file_cards.get(b)) else {
                continue;
            };
            let ca = world_to_screen(self.offset, self.zoom, *pa) + CARD_FILE * self.zoom / 2.0;
            let cb = world_to_screen(self.offset, self.zoom, *pb) + CARD_FILE * self.zoom / 2.0;
            painter.line_segment(
                [ca, cb],
                egui::Stroke::new(1.0, egui::Color32::from_gray(110).gamma_multiply(0.55)),
            );
        }

        // File cards.
        for (path, world) in &self.file_cards {
            let p = world_to_screen(self.offset, self.zoom, *world);
            let size = CARD_FILE * self.zoom;
            let rect_c = Rect::from_min_size(p, size);
            if !rect.intersects(rect_c) {
                continue;
            }
            painter.rect_filled(
                rect_c,
                egui::CornerRadius::same(6),
                ui.visuals().faint_bg_color,
            );
            painter.rect_stroke(
                rect_c,
                egui::CornerRadius::same(6),
                egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
                egui::StrokeKind::Inside,
            );
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
            painter.text(
                rect_c.min + Vec2::new(8.0, 8.0) * self.zoom,
                egui::Align2::LEFT_TOP,
                name,
                egui::FontId::proportional(12.0 * self.zoom),
                ui.visuals().text_color(),
            );
            painter.text(
                rect_c.min + Vec2::new(8.0, 26.0) * self.zoom,
                egui::Align2::LEFT_TOP,
                crate::app::truncate(path, 40),
                egui::FontId::proportional(9.5 * self.zoom),
                crate::app::MUTED,
            );
        }

        // Session cards.
        let mut open: Option<CanvasClick> = None;
        for s in sessions {
            let Some(world) = self.cards.get(&s.id).copied() else {
                continue;
            };
            let p = world_to_screen(self.offset, self.zoom, world);
            let size = CARD * self.zoom;
            let rect_c = Rect::from_min_size(p, size);
            if !rect.intersects(rect_c) {
                continue;
            }
            let is_sel = selected == Some(s.id.as_str());
            let base = if is_sel {
                egui::Color32::from_rgb(0x2f, 0x6f, 0xed)
            } else if s.time.busy() {
                egui::Color32::from_rgb(0x2e, 0x7d, 0x32)
            } else {
                ui.visuals().faint_bg_color
            };
            painter.rect_filled(rect_c, egui::CornerRadius::same(8), base);
            painter.rect_stroke(
                rect_c,
                egui::CornerRadius::same(8),
                egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
                egui::StrokeKind::Inside,
            );
            let text_color = if is_sel {
                egui::Color32::WHITE
            } else {
                ui.visuals().text_color()
            };
            let title = s.title_or_id();
            let title: String = title.chars().take(26).collect();
            painter.text(
                rect_c.min + Vec2::new(10.0, 10.0) * self.zoom,
                egui::Align2::LEFT_TOP,
                title,
                egui::FontId::proportional(13.0 * self.zoom),
                text_color,
            );
            if let Some(t) = s.time.updated_millis() {
                painter.text(
                    rect_c.max - Vec2::new(10.0, 8.0) * self.zoom,
                    egui::Align2::RIGHT_BOTTOM,
                    crate::app::ago(t),
                    egui::FontId::proportional(10.0 * self.zoom),
                    text_color.gamma_multiply(0.7),
                );
            }
            if s.time.busy() {
                painter.circle_filled(
                    rect_c.min + Vec2::new(size.x - 14.0, 14.0),
                    4.0 * self.zoom,
                    egui::Color32::LIGHT_GREEN,
                );
            }
        }

        // Interaction: pointer position is in screen space.
        if let Some(pos) = resp.interact_pointer_pos() {
            let world = screen_to_world(self.offset, self.zoom, pos);
            if resp.drag_started() {
                match hit_card(&self.cards, world) {
                    Some(id) => self.drag_card = Some(id),
                    None => match hit_file(&self.file_cards, world) {
                        Some(path) => self.drag_file = Some(path),
                        None => self.dragging_background = true,
                    },
                }
            } else if resp.dragged() {
                let delta = resp.drag_delta();
                if let Some(id) = &self.drag_card {
                    if let Some(p) = self.cards.get_mut(id) {
                        *p += delta / self.zoom;
                        self.dirty = true;
                    }
                } else if let Some(id) = &self.drag_file {
                    if let Some(p) = self.file_cards.get_mut(id) {
                        *p += delta / self.zoom;
                        self.dirty = true;
                    }
                } else if self.dragging_background {
                    self.offset += delta;
                    self.dirty = true;
                }
            } else if resp.clicked() {
                if let Some(id) = hit_card(&self.cards, world) {
                    open = Some(CanvasClick::Session(id));
                } else if let Some(path) = hit_file(&self.file_cards, world) {
                    open = Some(CanvasClick::File(path));
                }
            }
        }
        if resp.drag_stopped() {
            self.drag_card = None;
            self.drag_file = None;
            self.dragging_background = false;
        }
        open
    }
}

/// Topmost file card containing the world point.
pub fn hit_file(cards: &HashMap<String, Pos2>, world: Pos2) -> Option<String> {
    let mut hits: Vec<(&String, &Pos2)> = cards
        .iter()
        .filter(|(_, p)| Rect::from_min_size(**p, CARD_FILE).contains(world))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(b.0));
    hits.last().map(|(id, _)| (*id).clone())
}

/// Infer file-to-file links from import-like lines: a line that looks like an
/// import and mentions another file's name (or a distinctive stem) links the
/// two. Heuristic (`INFERRED`), not a parser.
pub fn file_links(files: &[(String, String)]) -> Vec<(String, String)> {
    let names: Vec<(&String, String, String)> = files
        .iter()
        .map(|(p, _)| {
            let name = p.rsplit(['/', '\\']).next().unwrap_or(p).to_string();
            let stem = name.split_once('.').map(|(s, _)| s.to_string()).unwrap_or(name.clone());
            (p, name, stem)
        })
        .collect();
    let mut out = Vec::new();
    for (path, text) in files {
        let mut per_file = 0;
        for line in text.lines() {
            if per_file >= 4 {
                break;
            }
            let l = line.trim();
            let importish = l.starts_with("use ")
                || l.starts_with("pub use")
                || l.starts_with("import ")
                || l.starts_with("from ")
                || l.starts_with("#include")
                || l.starts_with("mod ")
                || l.starts_with("require(")
                || l.starts_with("extern crate")
                || l.contains("import ")
                || l.contains("require(");
            if !importish {
                continue;
            }
            for (other, name, stem) in &names {
                if other.as_str() == path.as_str() || per_file >= 4 {
                    continue;
                }
                let hit = l.contains(name.as_str()) || (stem.len() >= 4 && l.contains(stem.as_str()));
                if hit {
                    out.push((path.clone(), (*other).clone()));
                    per_file += 1;
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_roundtrip_and_rejects_foreign_json() {
        let mut s = CanvasState {
            offset: Vec2::new(11.0, -7.5),
            zoom: 1.75,
            ..Default::default()
        };
        s.cards.insert("ses_a".into(), Pos2::new(3.0, 4.0));
        s.cards.insert("ses_b".into(), Pos2::new(-5.0, 8.5));
        let json = s.to_layout_json();
        let back = CanvasState::from_layout_json(&json).unwrap();
        assert_eq!(back.offset, s.offset);
        assert!((back.zoom - s.zoom).abs() < 1e-4);
        assert_eq!(back.cards.len(), 2);
        assert_eq!(back.cards["ses_b"], Pos2::new(-5.0, 8.5));
        assert!(!back.dirty);
        assert!(CanvasState::from_layout_json("not json").is_none());
        assert!(CanvasState::from_layout_json("{\"format\":\"other\"}").is_none());
        // zoom out of range is clamped on load
        let weird = "{\"format\":\"opaline-canvas/v1\",\"offset\":[0,0],\"zoom\":99,\"cards\":{}}";
        assert_eq!(CanvasState::from_layout_json(weird).unwrap().zoom, 2.5);
    }

    #[test]
    fn layout_path_is_under_opaline() {
        let p = layout_path();
        assert!(p.ends_with(std::path::Path::new("opaline").join("canvas.json")));
    }

    #[test]
    fn screen_world_roundtrip() {
        let offset = Vec2::new(37.0, -12.0);
        for zoom in [0.25, 1.0, 2.5] {
            let world = Pos2::new(123.5, -44.0);
            let screen = world_to_screen(offset, zoom, world);
            let back = screen_to_world(offset, zoom, screen);
            assert!((back.x - world.x).abs() < 1e-4 && (back.y - world.y).abs() < 1e-4);
        }
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let offset = Vec2::new(10.0, 20.0);
        let pointer = Pos2::new(300.0, 200.0);
        let old = 1.0f32;
        let new = 1.7f32;
        let world = screen_to_world(offset, old, pointer);
        let new_offset = pointer.to_vec2() - world.to_vec2() * new;
        let back = world_to_screen(new_offset, new, world);
        assert!((back.x - pointer.x).abs() < 1e-3 && (back.y - pointer.y).abs() < 1e-3);
    }

    #[test]
    fn grid_slots_do_not_overlap() {
        let a = Rect::from_min_size(grid_pos(0), CARD);
        let b = Rect::from_min_size(grid_pos(1), CARD);
        let c = Rect::from_min_size(grid_pos(4), CARD);
        assert!(!a.intersects(b));
        assert!(!a.intersects(c));
        assert!(c.min.y > a.min.y);
    }

    #[test]
    fn file_cards_roundtrip_and_hit() {
        let mut s = CanvasState::default();
        s.ensure_files(&["src/main.rs".into(), "src/app.rs".into()]);
        assert_eq!(s.file_cards.len(), 2);
        let back = CanvasState::from_layout_json(&s.to_layout_json()).unwrap();
        assert_eq!(back.file_cards.len(), 2);
        let p = back.file_cards["src/main.rs"];
        assert_eq!(
            hit_file(&back.file_cards, p + Vec2::new(5.0, 5.0)).as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(hit_file(&back.file_cards, Pos2::new(-500.0, -500.0)), None);
        // A layout saved before file cards existed still loads.
        let old = r#"{"format":"opaline-canvas/v1","offset":[0,0],"zoom":1,"cards":{}}"#;
        assert!(CanvasState::from_layout_json(old).unwrap().file_cards.is_empty());
        // New files never reuse a slot.
        s.ensure_files(&["src/other.rs".into()]);
        assert_eq!(s.file_cards.len(), 3);
        let mut seen: Vec<(f32, f32)> = Vec::new();
        assert!(s.file_cards.values().all(|p| {
            let key = (p.x, p.y);
            if seen.contains(&key) {
                false
            } else {
                seen.push(key);
                true
            }
        }));
    }

    #[test]
    fn links_are_inferred_from_imports_only() {
        let files = vec![
            ("src/main.rs".to_string(), "use crate::engine::start;\n".to_string()),
            ("src/engine.rs".to_string(), "use crate::util::x;\n".to_string()),
            ("src/util.rs".to_string(), "pub fn x() {}\n".to_string()),
            ("notes.txt".to_string(), "see engine.rs for details\n".to_string()),
        ];
        let links = file_links(&files);
        assert!(
            links.contains(&("src/main.rs".to_string(), "src/engine.rs".to_string())),
            "{links:?}"
        );
        assert!(
            links.contains(&("src/engine.rs".to_string(), "src/util.rs".to_string())),
            "{links:?}"
        );
        // A prose mention is not an import.
        assert!(!links.iter().any(|(a, _)| a == "notes.txt"), "{links:?}");
        assert!(!links.iter().any(|(a, b)| a == b));
        let mut dedup = links.clone();
        dedup.dedup();
        assert_eq!(dedup, links);
    }

    #[test]
    fn hit_test_finds_card_inside_only() {
        let mut cards = HashMap::new();
        cards.insert("a".to_string(), Pos2::new(0.0, 0.0));
        cards.insert("b".to_string(), Pos2::new(400.0, 0.0));
        assert_eq!(hit_card(&cards, Pos2::new(10.0, 10.0)).as_deref(), Some("a"));
        assert_eq!(hit_card(&cards, Pos2::new(410.0, 100.0)).as_deref(), Some("b"));
        assert_eq!(hit_card(&cards, Pos2::new(300.0, 10.0)), None);
        assert_eq!(hit_card(&cards, Pos2::new(10.0, 200.0)), None);
    }
}
