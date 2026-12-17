//! Design workspace: a Rust-native subset of OpenDesign (design systems,
//! canvas editing, artifact export) that lives inside Opaline.
//!
//! OpenDesign design systems are DESIGN.md prose plus machine tokens
//! (`design-tokens.json`, `tokens.css`) and HTML artifacts. This module reads
//! those token files, edits a small vector document, and exports the artifact
//! as HTML that can be saved to the workspace or handed to the agent.

use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementKind {
    Rect,
    Text,
}

#[derive(Debug, Clone)]
pub struct Element {
    pub id: u32,
    pub kind: ElementKind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub fill: egui::Color32,
    pub text: String,
    pub font_size: f32,
    pub radius: f32,
}

#[derive(Debug, Clone)]
pub struct DesignDoc {
    pub width: f32,
    pub height: f32,
    pub background: egui::Color32,
    pub elements: Vec<Element>,
}

impl Default for DesignDoc {
    fn default() -> Self {
        Self {
            width: 960.0,
            height: 600.0,
            background: egui::Color32::from_rgb(255, 255, 255),
            elements: Vec::new(),
        }
    }
}

impl DesignDoc {
    /// Topmost element containing `p` (canvas coordinates).
    pub fn hit_test(&self, p: egui::Pos2) -> Option<u32> {
        self.elements
            .iter()
            .rev()
            .find(|e| {
                p.x >= e.x && p.x <= e.x + e.w && p.y >= e.y && p.y <= e.y + e.h
            })
            .map(|e| e.id)
    }

    pub fn element_mut(&mut self, id: u32) -> Option<&mut Element> {
        self.elements.iter_mut().find(|e| e.id == id)
    }

    /// Move one element, keeping it inside the canvas.
    pub fn move_by(&mut self, id: u32, dx: f32, dy: f32) {
        let (width, height) = (self.width, self.height);
        if let Some(e) = self.element_mut(id) {
            e.x = (e.x + dx).clamp(0.0, (width - e.w).max(0.0));
            e.y = (e.y + dy).clamp(0.0, (height - e.h).max(0.0));
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.elements.retain(|e| e.id != id);
    }

    /// The artifact as standalone HTML (inline absolute-positioned elements).
    pub fn export_html(&self) -> String {
        let mut s = String::new();
        s.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
        s.push_str(&format!("<title>Design {}x{}</title>\n", self.width, self.height));
        s.push_str("<style>\nbody { margin: 0; background: #e5e5e5; }\n");
        s.push_str(&format!(
            ".canvas {{ position: relative; width: {}px; height: {}px; background: {}; overflow: hidden; margin: 24px auto; box-shadow: 0 8px 30px rgba(0,0,0,.18); }}\n",
            self.width, self.height, css_color(self.background)
        ));
        s.push_str(".el { position: absolute; box-sizing: border-box; }\n</style>\n</head>\n<body>\n");
        s.push_str(&format!("<div class=\"canvas\">\n"));
        for e in &self.elements {
            let radius = if e.radius > 0.0 {
                format!("border-radius: {}px; ", e.radius)
            } else {
                String::new()
            };
            match e.kind {
                ElementKind::Rect => s.push_str(&format!(
                    "  <div class=\"el\" style=\"left: {:.1}px; top: {:.1}px; width: {:.1}px; height: {:.1}px; background: {}; {radius}\"></div>\n",
                    e.x, e.y, e.w, e.h, css_color(e.fill)
                )),
                ElementKind::Text => s.push_str(&format!(
                    "  <div class=\"el\" style=\"left: {:.1}px; top: {:.1}px; width: {:.1}px; height: {:.1}px; color: {}; font-size: {:.1}px; white-space: pre-wrap; {radius}\">{}</div>\n",
                    e.x, e.y, e.w, e.h, css_color(e.fill), e.font_size, html_escape(&e.text)
                )),
            }
        }
        s.push_str("</div>\n</body>\n</html>\n");
        s
    }

    /// Compact JSON of the document for later editing.
    pub fn export_json(&self) -> String {
        let els: Vec<serde_json::Value> = self
            .elements
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "kind": match e.kind { ElementKind::Rect => "rect", ElementKind::Text => "text" },
                    "x": e.x, "y": e.y, "w": e.w, "h": e.h,
                    "fill": css_color(e.fill),
                    "text": e.text,
                    "font_size": e.font_size,
                    "radius": e.radius,
                })
            })
            .collect();
        serde_json::json!({
            "format": "opaline-design/v1",
            "width": self.width, "height": self.height,
            "background": css_color(self.background),
            "elements": els,
        })
        .to_string()
    }
}

fn css_color(c: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One design token: a CSS custom property with a value and optional type.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub name: String,
    pub value: String,
    pub kind: String,
}

/// A design system read from OpenDesign token files.
#[derive(Debug, Clone, Default)]
pub struct DesignSystem {
    pub name: String,
    pub tokens: Vec<Token>,
}

impl DesignSystem {
    /// Parse `design-tokens.json` (`format: od-design-tokens/v1`): a `tokens`
    /// array of `{name, value, type}`. Unknown fields are ignored.
    pub fn from_tokens_json(text: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let arr = v.get("tokens")?.as_array()?;
        let mut tokens = Vec::new();
        for t in arr {
            let name = t.get("name")?.as_str()?.to_string();
            let value = match t.get("value")? {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let kind = t
                .get("type")
                .and_then(|k| k.as_str())
                .unwrap_or("")
                .to_string();
            tokens.push(Token { name, value, kind });
        }
        Some(Self { name: String::new(), tokens })
    }

    /// Parse CSS custom properties (`--name: value;`), as in `tokens.css`.
    pub fn from_css(text: &str) -> Self {
        let mut tokens = Vec::new();
        for decl in text.split(';') {
            // Drop the selector before the first declaration (its own `:`
            // would otherwise be taken as the name/value separator).
            let decl = match decl.rsplit_once('{') {
                Some((_, rest)) => rest,
                None => decl,
            };
            let Some((name, value)) = decl.split_once(':') else { continue };
            let name = name.trim();
            let value = value.trim().trim_end_matches('}').trim();
            if !name.starts_with("--") || value.is_empty() {
                continue;
            }
            let kind = if value.starts_with('#') || value.starts_with("rgb") || value.starts_with("hsl") {
                "color"
            } else if value.ends_with("px") {
                "dimension"
            } else {
                ""
            };
            tokens.push(Token {
                name: name.to_string(),
                value: value.to_string(),
                kind: kind.to_string(),
            });
        }
        Self { name: String::new(), tokens }
    }

    /// Read a design system from a directory or a single file: prefers
    /// `design-tokens.json`, then `tokens.css`, then hex colors and font
    /// families from `DESIGN.md`. The directory name becomes the name.
    pub fn from_path(path: &std::path::Path) -> anyhow::Result<Self> {
        use anyhow::Context;
        let (dir, name) = if path.is_dir() {
            (path.to_path_buf(), path.file_name().and_then(|n| n.to_str()).unwrap_or("design").to_string())
        } else {
            let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let stem = path.file_stem().and_then(|n| n.to_str()).unwrap_or("design").to_string();
            (parent, stem)
        };
        if dir.join("design-tokens.json").is_file() {
            let text = std::fs::read_to_string(dir.join("design-tokens.json"))?;
            if let Some(mut sys) = Self::from_tokens_json(&text) {
                sys.name = name;
                return Ok(sys);
            }
        }
        if dir.join("tokens.css").is_file() {
            let text = std::fs::read_to_string(dir.join("tokens.css"))?;
            let mut sys = Self::from_css(&text);
            sys.name = name;
            return Ok(sys);
        }
        if dir.join("DESIGN.md").is_file() {
            let text = std::fs::read_to_string(dir.join("DESIGN.md"))?;
            let mut sys = Self::from_design_md(&text);
            sys.name = name;
            return Ok(sys);
        }
        if path.is_file() {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            let mut sys = if path.extension().and_then(|e| e.to_str()) == Some("json") {
                Self::from_tokens_json(&text).unwrap_or_default()
            } else {
                Self::from_css(&text)
            };
            sys.name = name;
            return Ok(sys);
        }
        anyhow::bail!("{} has no design-tokens.json, tokens.css or DESIGN.md", dir.display())
    }

    /// Extract hex colors and the `Families:` line from a DESIGN.md.
    pub fn from_design_md(text: &str) -> Self {
        let mut tokens = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let bytes = text.as_bytes();
        let mut i = 0;
        while i + 7 <= bytes.len() {
            if bytes[i] == b'#' {
                let hex = &text[i + 1..i + 7];
                if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    let value = format!("#{hex}");
                    if seen.insert(value.clone()) {
                        tokens.push(Token {
                            name: format!("--color-{}", tokens.len() + 1),
                            value,
                            kind: "color".into(),
                        });
                    }
                    i += 7;
                    continue;
                }
            }
            i += 1;
        }
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("- **Families:**") {
                for part in rest.split(',') {
                    let fam = part.split('=').last().unwrap_or(part).trim();
                    if !fam.is_empty() {
                        tokens.push(Token {
                            name: format!("--font-{}", tokens.len() + 1),
                            value: fam.to_string(),
                            kind: "font".into(),
                        });
                    }
                }
            }
        }
        Self { name: String::new(), tokens }
    }

    pub fn colors(&self) -> impl Iterator<Item = (&Token, egui::Color32)> {
        self.tokens.iter().filter_map(|t| parse_color(&t.value).map(|c| (t, c)))
    }

    pub fn fonts(&self) -> impl Iterator<Item = &Token> {
        self.tokens
            .iter()
            .filter(|t| t.kind == "font" || t.name.contains("font"))
    }
}

/// `#rrggbb`, `#rgb` and `rgb(r,g,b)` to an egui color.
pub fn parse_color(v: &str) -> Option<egui::Color32> {
    let v = v.trim();
    if let Some(hex) = v.strip_prefix('#') {
        let h = hex.trim();
        return match h.len() {
            6 => egui::Color32::from_rgb(
                u8::from_str_radix(&h[0..2], 16).ok()?,
                u8::from_str_radix(&h[2..4], 16).ok()?,
                u8::from_str_radix(&h[4..6], 16).ok()?,
            ).into(),
            3 => egui::Color32::from_rgb(
                u8::from_str_radix(&h[0..1].repeat(2), 16).ok()?,
                u8::from_str_radix(&h[1..2].repeat(2), 16).ok()?,
                u8::from_str_radix(&h[2..3].repeat(2), 16).ok()?,
            ).into(),
            _ => None,
        };
    }
    if let Some(rest) = v.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = rest.split(',').collect();
        if parts.len() >= 3 {
            let r = parts[0].trim().parse::<f32>().ok()? as u8;
            let g = parts[1].trim().parse::<f32>().ok()? as u8;
            let b = parts[2].trim().parse::<f32>().ok()? as u8;
            return Some(egui::Color32::from_rgb(r, g, b));
        }
    }
    None
}

/// What the design panel asks the shell to do.
pub enum DesignAction {
    None,
    /// Fetch a page and import its design tokens.
    FetchUrl(String),
    /// Put a prompt (with the exported artifact) into the composer.
    InsertPrompt(String),
    /// Save an artifact next to the session files.
    SaveFile { path: String, text: String },
}

pub struct DesignState {
    pub doc: DesignDoc,
    pub system: DesignSystem,
    pub selected: Option<u32>,
    next_id: u32,
    pub tokens_path: String,
    /// URL of a page whose design tokens are imported.
    pub import_url: String,
    drag_last: Option<egui::Pos2>,
}

impl Default for DesignState {
    fn default() -> Self {
        Self {
            doc: DesignDoc::default(),
            system: DesignSystem::default(),
            selected: None,
            next_id: 1,
            tokens_path: String::new(),
            import_url: String::new(),
            drag_last: None,
        }
    }
}

impl DesignState {
    fn add(&mut self, kind: ElementKind) {
        let id = self.next_id;
        self.next_id += 1;
        let (w, h, text, fill, fs) = match kind {
            ElementKind::Rect => (160.0, 90.0, String::new(), egui::Color32::from_rgb(0x2f, 0x6f, 0xed), 14.0),
            ElementKind::Text => (240.0, 40.0, "Text".to_string(), egui::Color32::BLACK, 20.0),
        };
        self.doc.elements.push(Element {
            id,
            kind,
            x: 40.0 + (self.doc.elements.len() as f32 % 6.0) * 24.0,
            y: 40.0 + (self.doc.elements.len() as f32 % 6.0) * 20.0,
            w,
            h,
            fill,
            text,
            font_size: fs,
            radius: if kind == ElementKind::Rect { 8.0 } else { 0.0 },
        });
        self.selected = Some(id);
    }

    /// Replace the design system with the tokens found in a fetched page.
    /// Returns the number of tokens imported.
    pub fn apply_html(&mut self, html: &str) -> usize {
        let sys = tokens_from_html(html);
        let n = sys.tokens.len();
        self.system = sys;
        n
    }

    pub fn load_tokens(&mut self) -> Result<(), String> {
        let path = std::path::Path::new(self.tokens_path.trim());
        if self.tokens_path.trim().is_empty() {
            return Err("enter a design system directory or token file".into());
        }
        match DesignSystem::from_path(path) {
            Ok(sys) => {
                self.system = sys;
                Ok(())
            }
            Err(e) => Err(format!("{e:#}")),
        }
    }

    /// Draw the design workspace; `prompt` is returned when the user asks to
    /// hand the artifact to the agent, `save` when they ask to save it.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> DesignAction {
        let mut action = DesignAction::None;

        ui.horizontal_wrapped(|ui| {
            if ui.button("+ Rect").clicked() {
                self.add(ElementKind::Rect);
            }
            if ui.button("+ Text").clicked() {
                self.add(ElementKind::Text);
            }
            if ui.button("Delete").clicked() {
                if let Some(id) = self.selected.take() {
                    self.doc.remove(id);
                }
            }
            ui.separator();
            if ui.button("Send to agent").clicked() {
                action = DesignAction::InsertPrompt(agent_prompt(&self.doc));
            }
            if ui.button("Save design.html").clicked() {
                action = DesignAction::SaveFile {
                    path: "design.html".into(),
                    text: self.doc.export_html(),
                };
            }
            if ui.button("Save design.json").clicked() {
                action = DesignAction::SaveFile {
                    path: "design.json".into(),
                    text: self.doc.export_json(),
                };
            }
            ui.separator();
            // Prefixes double as accessible names for the spin buttons.
            ui.add(
                egui::DragValue::new(&mut self.doc.width)
                    .range(200.0..=4096.0)
                    .speed(2.0)
                    .prefix("w "),
            );
            ui.add(
                egui::DragValue::new(&mut self.doc.height)
                    .range(200.0..=4096.0)
                    .speed(2.0)
                    .prefix("h "),
            );
            ui.color_edit_button_srgba(&mut self.doc.background);
        });
        ui.separator();

        ui.horizontal_top(|ui| {
            // ---- canvas ----
            let avail = ui.available_size();
            let canvas_size = egui::vec2(
                self.doc.width.min((avail.x - 280.0).max(200.0)),
                self.doc.height.min((avail.y - 8.0).max(200.0)),
            );
            let (rect, resp) =
                ui.allocate_exact_size(canvas_size, egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0, self.doc.background);
            let scale = (canvas_size.x / self.doc.width).min(canvas_size.y / self.doc.height);
            let origin = rect.min;
            let to_screen = |x: f32, y: f32| egui::pos2(origin.x + x * scale, origin.y + y * scale);
            for e in &self.doc.elements {
                let r = egui::Rect::from_min_size(
                    to_screen(e.x, e.y),
                    egui::vec2(e.w * scale, e.h * scale),
                );
                let selected = self.selected == Some(e.id);
                match e.kind {
                    ElementKind::Rect => {
                        painter.rect_filled(r, egui::CornerRadius::same(e.radius.min(255.0) as u8), e.fill);
                    }
                    ElementKind::Text => {
                        painter.text(
                            r.min,
                            egui::Align2::LEFT_TOP,
                            &e.text,
                            egui::FontId::proportional((e.font_size * scale).max(6.0)),
                            e.fill,
                        );
                    }
                }
                if selected {
                    painter.rect_stroke(
                        r,
                        0,
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(0xff, 0x57, 0x01)),
                        egui::StrokeKind::Outside,
                    );
                }
            }
            // interaction in canvas coordinates
            if let Some(pos) = resp.interact_pointer_pos() {
                let cp = egui::pos2((pos.x - origin.x) / scale, (pos.y - origin.y) / scale);
                if resp.drag_started() {
                    self.selected = self.doc.hit_test(cp);
                    self.drag_last = Some(cp);
                } else if resp.dragged() {
                    if let (Some(id), Some(last)) = (self.selected, self.drag_last) {
                        self.doc.move_by(id, cp.x - last.x, cp.y - last.y);
                    }
                    self.drag_last = Some(cp);
                } else if resp.clicked() {
                    self.selected = self.doc.hit_test(cp);
                }
            }
            if resp.drag_stopped() {
                self.drag_last = None;
            }

            // ---- inspector ----
            egui::Panel::right("design-inspector")
                .resizable(false)
                .default_size(270.0)
                .show(ui, |ui| {
                    ui.heading("Inspector");
                    if let Some(id) = self.selected {
                        if let Some(e) = self.doc.element_mut(id) {
                            ui.label(format!("#{} {:?}", e.id, e.kind));
                            egui::Grid::new("geom").num_columns(4).show(ui, |ui| {
                                ui.label("x");
                                ui.add(egui::DragValue::new(&mut e.x).speed(1.0));
                                ui.label("y");
                                ui.add(egui::DragValue::new(&mut e.y).speed(1.0));
                                ui.end_row();
                                ui.label("w");
                                ui.add(egui::DragValue::new(&mut e.w).speed(1.0).range(8.0..=4096.0));
                                ui.label("h");
                                ui.add(egui::DragValue::new(&mut e.h).speed(1.0).range(8.0..=4096.0));
                                ui.end_row();
                                ui.label("radius");
                                ui.add(egui::DragValue::new(&mut e.radius).speed(1.0).range(0.0..=64.0));
                                ui.label("font");
                                ui.add(egui::DragValue::new(&mut e.font_size).speed(1.0).range(6.0..=96.0));
                                ui.end_row();
                            });
                            ui.horizontal(|ui| {
                                ui.label("fill");
                                ui.color_edit_button_srgba(&mut e.fill);
                            });
                            if e.kind == ElementKind::Text {
                                ui.label("text");
                                ui.add(egui::TextEdit::multiline(&mut e.text).desired_rows(2));
                            }
                        }
                    } else {
                        ui.small("Nothing selected. Click an element on the canvas.");
                    }
                    ui.separator();
                    ui.heading("Design system");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.tokens_path)
                            .hint_text(r"path to design system dir or tokens file")
                            .desired_width(f32::INFINITY),
                    );
                    if ui.button("Load tokens").clicked() {
                        if let Err(err) = self.load_tokens() {
                            ui.label(egui::RichText::new(err).color(ui.visuals().error_fg_color));
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.import_url)
                            .hint_text("https://site.example (import tokens)")
                            .desired_width(f32::INFINITY),
                    );
                    if ui.button("Import from page").clicked() {
                        let url = self.import_url.trim().to_string();
                        if url.is_empty() {
                            ui.label(
                                egui::RichText::new("enter a URL")
                                    .color(ui.visuals().error_fg_color),
                            );
                        } else {
                            action = DesignAction::FetchUrl(url);
                        }
                    }
                    if !self.system.name.is_empty() || !self.system.tokens.is_empty() {
                        ui.label(format!("{} ({} tokens)", self.system.name, self.system.tokens.len()));
                        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                            let mut apply: Option<egui::Color32> = None;
                            for (tok, color) in self.system.colors() {
                                ui.horizontal(|ui| {
                                    let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                                    ui.painter().rect_filled(rect, 2, color);
                                    if ui.small_button(&tok.name).clicked() {
                                        apply = Some(color);
                                    }
                                });
                            }
                            if let (Some(c), Some(id)) = (apply, self.selected) {
                                if let Some(e) = self.doc.element_mut(id) {
                                    e.fill = c;
                                }
                            }
                            for f in self.system.fonts() {
                                ui.small(format!("{}: {}", f.name, f.value));
                            }
                        });
                    }
                });
        });
        action
    }
}

/// Extract a design system from a page: CSS custom properties from inline
/// `<style>` blocks and `style="..."` attributes, plus every hex color.
/// Linked stylesheets are not fetched (that would need a second request per
/// URL); the page's inline tokens and colors are usually enough for a first
/// import and the design system can also be loaded from a local file.
pub fn tokens_from_html(html: &str) -> DesignSystem {
    let lower = html.to_ascii_lowercase();
    let mut sys = DesignSystem {
        name: "imported".into(),
        tokens: Vec::new(),
    };
    let push_unique = |sys: &mut DesignSystem, tok: Token| {
        if sys.tokens.len() >= 512 {
            return;
        }
        if sys.tokens.iter().any(|t| t.name == tok.name) {
            return;
        }
        sys.tokens.push(tok);
    };
    // <style> blocks
    let mut i = 0;
    while let Some(start) = lower[i..].find("<style") {
        let start = i + start;
        let Some(gt) = html[start..].find('>') else { break };
        let body_start = start + gt + 1;
        let Some(end) = lower[body_start..].find("</style>") else { break };
        let css = &html[body_start..body_start + end];
        for tok in DesignSystem::from_css(css).tokens {
            push_unique(&mut sys, tok);
        }
        i = body_start + end + 8;
    }
    // style="..." attributes
    let mut i = 0;
    while let Some(start) = lower[i..].find("style=\"") {
        let start = i + start + 7;
        let Some(end) = html[start..].find('"') else { break };
        for tok in DesignSystem::from_css(&html[start..start + end]).tokens {
            push_unique(&mut sys, tok);
        }
        i = start + end;
    }
    // hex colors anywhere in the document
    let bytes = html.as_bytes();
    let mut j = 0;
    while j + 7 <= bytes.len() {
        if bytes[j] == b'#' {
            let hex = &html[j + 1..j + 7];
            if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                let value = format!("#{}", hex.to_ascii_lowercase());
                if !sys.tokens.iter().any(|t| t.value == value) {
                    let name = format!("--color-{}", sys.tokens.len() + 1);
                    push_unique(&mut sys, Token { name, value, kind: "color".into() });
                }
                j += 7;
                continue;
            }
        }
        j += 1;
    }
    sys
}

/// Prompt that hands the exported artifact to the coding agent.
pub fn agent_prompt(doc: &DesignDoc) -> String {
    format!(
        "Implement this design as a working page. Keep the layout, colors and text of the \
         artifact, and use semantic HTML/CSS with reasonable responsive behavior.\n\n```html\n{}\n```\n",
        doc.export_html()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_token_json() {
        let text = r##"{"format":"od-design-tokens/v1","tokens":[
            {"name":"--bg","value":"#0b1020","type":"color"},
            {"name":"--radius","value":"8px","type":"dimension"}]}"##;
        let sys = DesignSystem::from_tokens_json(text).unwrap();
        assert_eq!(sys.tokens.len(), 2);
        assert_eq!(sys.tokens[0].name, "--bg");
        assert_eq!(sys.colors().count(), 1);
        assert!(DesignSystem::from_tokens_json("{\"tokens\": 5}").is_none());
    }

    #[test]
    fn parses_css_variables() {
        let sys = DesignSystem::from_css(":root { --bg: #ffffff; --accent: rgb(10, 20, 30); --gap: 8px; --note: hi; }");
        assert_eq!(sys.tokens.len(), 4);
        assert_eq!(sys.colors().count(), 2);
        assert_eq!(sys.tokens[2].kind, "dimension");
    }

    #[test]
    fn parses_design_md_colors_and_fonts() {
        let md = "## 2. Color\n- **Primary:** `#FF5701`\n- **Text:** `#111827`\n## 3. Typography\n- **Families:** primary=Playfair Display, mono=JetBrains Mono\n";
        let sys = DesignSystem::from_design_md(md);
        assert_eq!(sys.colors().count(), 2);
        let fonts: Vec<&str> = sys.fonts().map(|t| t.value.as_str()).collect();
        assert!(fonts.contains(&"Playfair Display"));
        assert!(fonts.contains(&"JetBrains Mono"));
    }

    #[test]
    fn html_imports_css_variables_and_colors() {
        let html = r##"<html><head><style>
            :root { --bg: #101010; --accent: #ff5701; --gap: 8px; }
            .btn { color: var(--accent); }
        </style>
        <link rel="stylesheet" href="/app.css">
        </head><body>
        <div style="--card: #ffffff; padding: 4px">hi</div>
        <p data-color="#ABCDEF">x</p>
        </body></html>"##;
        let sys = tokens_from_html(html);
        let names: Vec<&str> = sys.tokens.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"--bg"));
        assert!(names.contains(&"--accent"));
        assert!(names.contains(&"--gap"));
        assert!(names.contains(&"--card"));
        // inline #ABCDEF is normalized and deduplicated against #ffffff etc.
        assert!(sys.tokens.iter().any(|t| t.value == "#abcdef"));
        // no duplicates by name or by color value
        let mut vals: Vec<&str> = sys.tokens.iter().map(|t| t.value.as_str()).collect();
        let n = vals.len();
        vals.sort();
        vals.dedup();
        assert_eq!(vals.len(), n.min(sys.tokens.len()));
        assert!(sys.tokens.len() <= 512);
    }

    #[test]
    fn html_without_tokens_is_empty() {
        assert!(tokens_from_html("<p>plain</p>").tokens.is_empty());
        assert!(tokens_from_html("").tokens.is_empty());
    }

    #[test]
    fn parses_hex_and_rgb_colors() {
        assert_eq!(parse_color("#ff5701"), Some(egui::Color32::from_rgb(255, 87, 1)));
        assert_eq!(parse_color("#fff"), Some(egui::Color32::WHITE));
        assert_eq!(parse_color("rgb(1, 2, 3)"), Some(egui::Color32::from_rgb(1, 2, 3)));
        assert_eq!(parse_color("not-a-color"), None);
        assert_eq!(parse_color("#12"), None);
    }

    fn doc_with_rect() -> (DesignDoc, u32) {
        let mut doc = DesignDoc::default();
        doc.elements.push(Element {
            id: 7,
            kind: ElementKind::Rect,
            x: 10.0,
            y: 20.0,
            w: 100.0,
            h: 50.0,
            fill: egui::Color32::RED,
            text: String::new(),
            font_size: 12.0,
            radius: 0.0,
        });
        (doc, 7)
    }

    #[test]
    fn hit_test_picks_topmost_and_misses_outside() {
        let (mut doc, id) = doc_with_rect();
        doc.elements.push(Element {
            id: 8,
            kind: ElementKind::Rect,
            x: 12.0,
            y: 22.0,
            w: 30.0,
            h: 20.0,
            ..doc.elements[0].clone()
        });
        assert_eq!(doc.hit_test(egui::pos2(50.0, 30.0)), Some(id));
        assert_eq!(doc.hit_test(egui::pos2(15.0, 25.0)), Some(8));
        assert_eq!(doc.hit_test(egui::pos2(1.0, 1.0)), None);
    }

    #[test]
    fn moving_clamps_to_canvas() {
        let (mut doc, id) = doc_with_rect();
        doc.move_by(id, -100.0, -100.0);
        let find = |doc: &DesignDoc| {
            let e = doc.elements.iter().find(|e| e.id == id).unwrap();
            (e.x, e.y)
        };
        assert_eq!(find(&doc), (0.0, 0.0));
        doc.move_by(id, 10_000.0, 10_000.0);
        assert_eq!(find(&doc), (doc.width - 100.0, doc.height - 50.0));
    }

    #[test]
    fn exports_standalone_html() {
        let (doc, _) = doc_with_rect();
        let html = doc.export_html();
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("width: 960px"));
        assert!(html.contains("left: 10.0px; top: 20.0px; width: 100.0px; height: 50.0px"));
        assert!(html.contains("#ff0000"));
        assert!(html.ends_with("</html>\n"));
    }

    #[test]
    fn text_is_escaped_in_html() {
        let mut doc = DesignDoc::default();
        doc.elements.push(Element {
            id: 1,
            kind: ElementKind::Text,
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 20.0,
            fill: egui::Color32::BLACK,
            text: "<script>&\"".into(),
            font_size: 12.0,
            radius: 0.0,
        });
        let html = doc.export_html();
        assert!(html.contains("&lt;script&gt;&amp;&quot;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn json_roundtrip_contains_elements() {
        let (doc, _) = doc_with_rect();
        let json = doc.export_json();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["format"], "opaline-design/v1");
        assert_eq!(v["elements"][0]["kind"], "rect");
        assert_eq!(v["elements"][0]["fill"], "#ff0000");
    }

    #[test]
    fn agent_prompt_embeds_artifact() {
        let (doc, _) = doc_with_rect();
        let p = agent_prompt(&doc);
        assert!(p.contains("```html"));
        assert!(p.contains(&doc.export_html()));
    }
}
