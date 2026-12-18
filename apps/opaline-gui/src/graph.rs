//! Knowledge graph of the workspace: sessions, projects, skills, memory and
//! needs-attention as nodes, their relations as edges.
//!
//! Everything is derived from data the GUI already has (no model is called):
//! the session tree, session directories, registered skills, references and
//! pending requests. Nodes carry their provenance in `detail`, edges carry a
//! confidence (`Extracted` for facts read from the API, `Inferred` for
//! heuristic links), following the graphify extraction schema.
//!
//! The layout is a small deterministic force-directed simulation (no external
//! crate), so the same graph always draws the same way.

use eframe::egui;
use opaline_client::{ReferenceInfo, SessionInfo, SkillInfo};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Session,
    Project,
    Skill,
    Memory,
    Attention,
    Directory,
}

impl NodeKind {
    pub const ALL: [NodeKind; 6] = [
        NodeKind::Session,
        NodeKind::Project,
        NodeKind::Skill,
        NodeKind::Memory,
        NodeKind::Attention,
        NodeKind::Directory,
    ];

    pub fn label(self) -> &'static str {
        match self {
            NodeKind::Session => "session",
            NodeKind::Project => "project",
            NodeKind::Skill => "skill",
            NodeKind::Memory => "memory",
            NodeKind::Attention => "needs",
            NodeKind::Directory => "dir",
        }
    }

    pub fn color(self) -> egui::Color32 {
        match self {
            NodeKind::Session => egui::Color32::from_rgb(0x2f, 0x6f, 0xed),
            NodeKind::Project => egui::Color32::from_rgb(0xff, 0x57, 0x01),
            NodeKind::Skill => egui::Color32::from_rgb(0x7f, 0xb0, 0x5f),
            NodeKind::Memory => egui::Color32::from_rgb(0x9e, 0xd1, 0x7a),
            NodeKind::Attention => egui::Color32::from_rgb(0xc0, 0x5f, 0x5f),
            NodeKind::Directory => egui::Color32::from_rgb(0x8a, 0x90, 0x9c),
        }
    }
}

/// How sure the edge is: read from the API or derived by a heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    Extracted,
    Inferred,
}

impl Confidence {
    pub fn key(self) -> &'static str {
        match self {
            Confidence::Extracted => "EXTRACTED",
            Confidence::Inferred => "INFERRED",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    /// Provenance or extra text (path, id, status).
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub relation: String,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Default)]
pub struct Graph {
    pub nodes: BTreeMap<String, Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn add_node(&mut self, id: String, kind: NodeKind, label: String, detail: String) {
        self.nodes.insert(
            id.clone(),
            Node { id, kind, label, detail },
        );
    }

    pub fn add_edge(&mut self, from: &str, to: &str, relation: &str, confidence: Confidence) {
        if from == to || !self.nodes.contains_key(from) || !self.nodes.contains_key(to) {
            return;
        }
        if self
            .edges
            .iter()
            .any(|e| e.from == from && e.to == to && e.relation == relation)
        {
            return;
        }
        self.edges.push(Edge {
            from: from.to_string(),
            to: to.to_string(),
            relation: relation.to_string(),
            confidence,
        });
    }

    /// Neighbours of a node with the relation of each edge.
    pub fn neighbors(&self, id: &str) -> Vec<(&Node, &str)> {
        let mut out = Vec::new();
        for e in &self.edges {
            if e.from == id {
                if let Some(n) = self.nodes.get(&e.to) {
                    out.push((n, e.relation.as_str()));
                }
            } else if e.to == id
                && let Some(n) = self.nodes.get(&e.from) {
                    out.push((n, e.relation.as_str()));
                }
        }
        out.sort_by(|a, b| a.0.label.cmp(&b.0.label));
        out
    }

    /// Nodes whose label, detail or kind matches `needle` (case-insensitive).
    pub fn search(&self, needle: &str) -> Vec<&Node> {
        let needle = needle.trim().to_lowercase();
        self.nodes
            .values()
            .filter(|n| {
                needle.is_empty()
                    || n.label.to_lowercase().contains(&needle)
                    || n.detail.to_lowercase().contains(&needle)
                    || n.kind.label().contains(&needle)
            })
            .collect()
    }

    /// Node count per kind.
    pub fn counts(&self) -> HashMap<NodeKind, usize> {
        let mut m = HashMap::new();
        for n in self.nodes.values() {
            *m.entry(n.kind).or_insert(0) += 1;
        }
        m
    }

    /// Stable index of every node (the order of `nodes`).
    pub fn index(&self) -> HashMap<String, usize> {
        self.nodes
            .keys()
            .enumerate()
            .map(|(i, id)| (id.clone(), i))
            .collect()
    }

    /// Edges as index pairs for the layout.
    pub fn index_edges(&self) -> Vec<(usize, usize)> {
        let idx = self.index();
        self.edges
            .iter()
            .filter_map(|e| Some((*idx.get(&e.from)?, *idx.get(&e.to)?)))
            .collect()
    }
}

/// Build the graph from the data the shell already holds.
pub fn build(
    sessions: &[SessionInfo],
    skills: &[SkillInfo],
    refs: &[ReferenceInfo],
    attention: &[(String, String)],
) -> Graph {
    let mut g = Graph::default();
    let session_ids: std::collections::HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    for s in sessions {
        let id = format!("session:{}", s.id);
        g.add_node(
            id.clone(),
            NodeKind::Session,
            s.title_or_id(),
            s.id.clone(),
        );
        if let Some(dir) = s.directory() {
            let norm = opaline_client::normalize_path(dir);
            let pid = format!("project:{norm}");
            g.add_node(pid.clone(), NodeKind::Project, dir_tail(dir), norm.clone());
            g.add_edge(&id, &pid, "in", Confidence::Extracted);
        }
        if let Some(parent) = &s.parent_id
            && session_ids.contains(parent.as_str())
        {
            g.add_edge(
                &format!("session:{parent}"),
                &id,
                "parent",
                Confidence::Extracted,
            );
        }
    }
    for sk in skills {
        let id = format!("skill:{}", sk.id);
        let label = if sk.name.is_empty() { sk.id.clone() } else { sk.name.clone() };
        g.add_node(id.clone(), NodeKind::Skill, label, sk.path.clone());
        if !sk.path.is_empty() {
            let dir = std::path::Path::new(&sk.path)
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            if !dir.is_empty() {
                let did = format!("dir:{}", opaline_client::normalize_path(&dir));
                g.add_node(
                    did.clone(),
                    NodeKind::Directory,
                    dir_tail(&dir),
                    dir.clone(),
                );
                g.add_edge(&id, &did, "lives-in", Confidence::Extracted);
            }
        }
    }
    for r in refs {
        let id = format!("ref:{}", r.name);
        g.add_node(
            id.clone(),
            if r.kind() == "local" { NodeKind::Memory } else { NodeKind::Project },
            r.name.clone(),
            r.description.clone().unwrap_or_else(|| r.path.clone()),
        );
        let did = format!("dir:{}", opaline_client::normalize_path(&r.path));
        g.add_node(
            did.clone(),
            NodeKind::Directory,
            dir_tail(&r.path),
            r.path.clone(),
        );
        g.add_edge(&id, &did, "lives-in", Confidence::Extracted);
    }
    for (session, kind) in attention {
        let sid = format!("session:{session}");
        if !g.nodes.contains_key(&sid) {
            continue;
        }
        let aid = format!("attention:{session}:{kind}");
        g.add_node(aid.clone(), NodeKind::Attention, kind.clone(), session.clone());
        g.add_edge(&sid, &aid, "needs", Confidence::Extracted);
    }
    g
}

/// Last path component, for short labels.
fn dir_tail(path: &str) -> String {
    let t = path.trim_end_matches(['/', '\\']);
    t.rsplit(['/', '\\']).next().unwrap_or(t).to_string()
}

/// Deterministic force-directed layout: circle start, then repulsion between
/// all pairs and attraction along edges, cooling down. Returns one position
/// per node inside `area`.
pub fn force_layout(n: usize, edges: &[(usize, usize)], area: egui::Vec2, iterations: usize) -> Vec<egui::Pos2> {
    let mut pos: Vec<egui::Pos2> = (0..n)
        .map(|i| {
            let a = i as f32 / n.max(1) as f32 * std::f32::consts::TAU;
            egui::pos2(
                area.x / 2.0 + (area.x / 3.0) * a.cos(),
                area.y / 2.0 + (area.y / 3.0) * a.sin(),
            )
        })
        .collect();
    if n <= 1 {
        return pos;
    }
    let k = (area.x * area.y / n as f32).sqrt().max(1.0);
    for it in 0..iterations {
        let mut disp = vec![egui::Vec2::ZERO; n];
        // Repulsion (O(n^2): the graph is meant for hundreds of nodes).
        for i in 0..n {
            for j in (i + 1)..n {
                let mut d = pos[i] - pos[j];
                let len = d.length().max(0.01);
                d = d / len * (k * k / len);
                disp[i] += d;
                disp[j] -= d;
            }
        }
        // Weak pull to the center keeps disconnected components in view.
        let center = egui::pos2(area.x / 2.0, area.y / 2.0);
        for i in 0..n {
            disp[i] -= (pos[i] - center) * 0.02;
        }
        // Attraction along edges.
        for &(a, b) in edges {
            let d = pos[a] - pos[b];
            let len = d.length().max(0.01);
            let f = d / len * (len * len / k);
            disp[a] -= f;
            disp[b] += f;
        }
        // Cool down and clamp to the area.
        let t = (area.x.max(area.y) / 10.0) * (1.0 - it as f32 / iterations.max(1) as f32).max(0.05);
        for i in 0..n {
            let l = disp[i].length().max(0.01);
            pos[i] += disp[i] / l * l.min(t);
            pos[i].x = pos[i].x.clamp(0.0, area.x);
            pos[i].y = pos[i].y.clamp(0.0, area.y);
        }
    }
    // Disconnected components can end up on the same point: push them apart
    // deterministically so every node stays visible.
    for i in 0..n {
        for j in 0..i {
            if pos[i].distance(pos[j]) < 10.0 {
                let a = (i * 47 % 360) as f32 * std::f32::consts::TAU / 360.0;
                pos[i] += egui::vec2(a.cos(), a.sin()) * 16.0;
                pos[i].x = pos[i].x.clamp(0.0, area.x);
                pos[i].y = pos[i].y.clamp(0.0, area.y);
            }
        }
    }
    pos
}

/// Interactive state of the Graph view.
#[derive(Debug, Default)]
pub struct GraphState {
    pub selected: Option<String>,
    pub search: String,
    /// Layout keyed by the node set it was computed for.
    positions: HashMap<String, egui::Pos2>,
    layout_key: usize,
    /// Node hovered under the pointer.
    hovered: Option<String>,
}

impl GraphState {
    /// Draw the graph and return the session id to open when the user asks.
    pub fn ui(&mut self, ui: &mut egui::Ui, graph: &Graph) -> Option<String> {
        let mut open: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            ui.strong("Knowledge graph");
            ui.small(format!(
                "{} nodes · {} edges",
                graph.nodes.len(),
                graph.edges.len()
            ));
            let counts = graph.counts();
            for k in NodeKind::ALL {
                if let Some(n) = counts.get(&k) {
                    ui.label(
                        egui::RichText::new(format!("{} {n}", k.label()))
                            .small()
                            .color(k.color()),
                    );
                }
            }
            ui.separator();
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("find node")
                    .desired_width(180.0),
            );
        });
        ui.separator();
        if graph.nodes.is_empty() {
            ui.small("Nothing to graph yet: open a server with sessions.");
            return None;
        }
        // Recompute the layout when the node set changed.
        let key = graph.nodes.len() * 10_000 + graph.edges.len();
        if key != self.layout_key || self.positions.len() != graph.nodes.len() {
            let area = egui::vec2(900.0, 620.0);
            let pos = force_layout(graph.nodes.len(), &graph.index_edges(), area, 160);
            self.positions = graph
                .nodes
                .keys()
                .zip(pos)
                .map(|(id, p)| (id.clone(), p))
                .collect();
            self.layout_key = key;
        }
        let idx = graph.index();
        let matches: std::collections::HashSet<String> =
            graph.search(&self.search).into_iter().map(|n| n.id.clone()).collect();

        ui.horizontal_top(|ui| {
            let avail = ui.available_size();
            let (rect, resp) = ui.allocate_exact_size(
                egui::vec2((avail.x - 300.0).max(320.0), avail.y),
                egui::Sense::click(),
            );
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0, ui.visuals().extreme_bg_color);
            let area = egui::vec2(900.0, 620.0);
            let scale = (rect.width() / area.x).min(rect.height() / area.y);
            let to_screen = |p: egui::Pos2| rect.min + p.to_vec2() * scale + egui::vec2(8.0, 8.0);
            let dim = !self.search.trim().is_empty();
            for e in &graph.edges {
                let (Some(a), Some(b)) = (self.positions.get(&e.from), self.positions.get(&e.to)) else {
                    continue;
                };
                let visible = !dim || matches.contains(&e.from) || matches.contains(&e.to);
                let alpha = if visible { if e.confidence == Confidence::Extracted { 110 } else { 55 } } else { 16 };
                painter.line_segment(
                    [to_screen(*a), to_screen(*b)],
                    egui::Stroke::new(1.0, egui::Color32::from_gray(120).gamma_multiply(alpha as f32 / 255.0)),
                );
            }
            let mut hovered: Option<String> = None;
            // Circles first, labels in a second pass: a node drawn later must
            // not paint over the label of one at the same spot.
            let mut labels: Vec<(egui::Pos2, String)> = Vec::new();
            for (id, node) in &graph.nodes {
                let Some(p) = self.positions.get(id) else { continue };
                let sp = to_screen(*p);
                let selected = self.selected.as_deref() == Some(id.as_str());
                let matched = !dim || matches.contains(id);
                let r = if selected { 8.0 } else { 5.5 };
                let color = if matched { node.kind.color() } else { node.kind.color().gamma_multiply(0.25) };
                painter.circle_filled(sp, r, color);
                if selected {
                    painter.circle_stroke(sp, r + 3.0, egui::Stroke::new(1.5, egui::Color32::WHITE));
                }
                let near = resp.hover_pos().map(|h| h.distance(sp) < 10.0).unwrap_or(false);
                if near {
                    hovered = Some(id.clone());
                }
                if (selected || near || graph.nodes.len() <= 30) && matched {
                    labels.push((sp, node.label.clone()));
                }
            }
            for (sp, label) in labels {
                // Near the right edge the text goes to the left of the node;
                // at the top edge it is pushed down inside the canvas.
                let (anchor, align) = if sp.x > rect.right() - 170.0 {
                    (egui::pos2(sp.x - 8.0, sp.y - 6.0), egui::Align2::RIGHT_BOTTOM)
                } else {
                    (egui::pos2(sp.x + 8.0, sp.y - 6.0), egui::Align2::LEFT_BOTTOM)
                };
                let lp = egui::pos2(
                    anchor.x.clamp(rect.left() + 4.0, rect.right() - 4.0),
                    anchor.y.max(rect.top() + 12.0),
                );
                painter.text(
                    lp,
                    align,
                    label,
                    egui::FontId::proportional(11.0),
                    egui::Color32::from_gray(210),
                );
            }
            self.hovered = hovered.clone();
            if resp.clicked()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                // Nearest node within a click radius.
                let mut best: Option<(f32, String)> = None;
                for (id, p) in &self.positions {
                    let d = to_screen(*p).distance(pos);
                    if d < 14.0 && best.as_ref().map(|(bd, _)| d < *bd).unwrap_or(true) {
                        best = Some((d, id.clone()));
                    }
                }
                if let Some((_, id)) = best {
                    self.selected = Some(id);
                }
            }
            let _ = idx;

            // ---- details ----
            egui::Panel::right("graph-details")
                .resizable(false)
                .default_size(290.0)
                .show(ui, |ui| {
                    let show = self
                        .selected
                        .clone()
                        .or_else(|| self.hovered.clone());
                    let Some(id) = show else {
                        ui.small("Click a node to inspect it.");
                        return;
                    };
                    let Some(node) = graph.nodes.get(&id) else { return };
                    ui.heading(&node.label);
                    ui.small(egui::RichText::new(node.kind.label()).color(node.kind.color()));
                    ui.monospace(&node.detail);
                    if node.kind == NodeKind::Session
                        && let Some(sid) = node.id.strip_prefix("session:")
                            && ui.button("Open session").clicked()
                        {
                            open = Some(sid.to_string());
                        }
                    ui.separator();
                    ui.strong("Neighbours");
                    for (n, rel) in graph.neighbors(&id) {
                        ui.horizontal(|ui| {
                            ui.small(rel);
                            if ui.link(&n.label).clicked() {
                                self.selected = Some(n.id.clone());
                            }
                        });
                    }
                });
        });
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(id: &str, parent: Option<&str>, dir: Option<&str>) -> SessionInfo {
        let mut v = serde_json::json!({"id": id});
        if let Some(p) = parent {
            v["parentID"] = serde_json::json!(p);
        }
        if let Some(d) = dir {
            v["location"] = serde_json::json!({"directory": d});
        }
        serde_json::from_value(v).unwrap()
    }

    fn skill(id: &str, path: &str) -> SkillInfo {
        serde_json::from_value(serde_json::json!({"id": id, "name": id, "path": path})).unwrap()
    }

    fn reference(name: &str, path: &str, kind: &str) -> ReferenceInfo {
        serde_json::from_value(
            serde_json::json!({"name": name, "path": path, "source": {"type": kind}}),
        )
        .unwrap()
    }

    #[test]
    fn session_tree_and_projects_are_linked() {
        let sessions = vec![
            sess("a", None, Some(r"D:\work\one")),
            sess("b", Some("a"), Some(r"D:\work\one")),
            sess("c", None, Some(r"D:\work\two")),
        ];
        let g = build(&sessions, &[], &[], &[]);
        assert_eq!(g.nodes.len(), 5, "3 sessions + 2 projects");
        assert_eq!(g.neighbors("session:a").len(), 2, "child + project");
        // b shares the project of a
        let proj = g
            .neighbors("session:b")
            .into_iter()
            .find(|(_n, r)| *r == "in")
            .map(|(n, _)| n.id.clone())
            .unwrap();
        assert!(g.neighbors(&proj).iter().any(|(n, _)| n.id == "session:a"));
        // Orphan parent is not invented.
        let g2 = build(&[sess("x", Some("missing"), None)], &[], &[], &[]);
        assert_eq!(g2.edges.len(), 0);
    }

    #[test]
    fn skills_memory_and_attention_become_nodes() {
        let sessions = vec![sess("a", None, Some(r"D:\p"))];
        let skills = vec![skill("s1", r"C:\cfg\skills\s1\SKILL.md")];
        let refs = vec![reference("files", r"C:\data\files", "local")];
        let attention = vec![("a".to_string(), "permission".to_string())];
        let g = build(&sessions, &skills, &refs, &attention);
        assert!(g.nodes.contains_key("skill:s1"));
        assert!(g.nodes.contains_key("ref:files"));
        assert!(g.nodes.contains_key("attention:a:permission"));
        assert_eq!(g.nodes["ref:files"].kind, NodeKind::Memory);
        let att = g.neighbors("session:a");
        assert!(att.iter().any(|(n, r)| n.kind == NodeKind::Attention && *r == "needs"));
        // The skill's directory is shared with nothing else but exists.
        let sk = g.neighbors("skill:s1");
        assert_eq!(sk.len(), 1);
        assert_eq!(sk[0].1, "lives-in");
    }

    #[test]
    fn search_is_case_insensitive_and_covers_detail() {
        let g = build(
            &[sess("ses_1", None, Some(r"D:\Work\Opaline"))],
            &[],
            &[],
            &[],
        );
        assert_eq!(g.search("OPALINE").len(), 1);
        assert_eq!(g.search("project").len(), 1);
        assert_eq!(g.search("ses_1").len(), 1);
        assert!(g.search("zzz").is_empty());
        assert_eq!(g.search("").len(), g.nodes.len());
    }

    #[test]
    fn layout_is_deterministic_and_inside_the_area() {
        let area = egui::vec2(400.0, 300.0);
        let edges = vec![(0, 1), (1, 2)];
        let a = force_layout(4, &edges, area, 60);
        let b = force_layout(4, &edges, area, 60);
        assert_eq!(a, b);
        for p in &a {
            assert!(p.x >= 0.0 && p.x <= area.x && p.y >= 0.0 && p.y <= area.y);
        }
        // Distinct points, not all stacked in one corner.
        let spread = a.iter().map(|p| p.x).fold(f32::MIN, f32::max)
            - a.iter().map(|p| p.x).fold(f32::MAX, f32::min);
        assert!(spread > 10.0, "layout collapsed: {a:?}");
    }

    #[test]
    fn duplicate_edges_and_dangling_edges_are_dropped() {
        let mut g = Graph::default();
        g.add_node("a".into(), NodeKind::Session, "A".into(), String::new());
        g.add_node("b".into(), NodeKind::Session, "B".into(), String::new());
        g.add_edge("a", "b", "parent", Confidence::Extracted);
        g.add_edge("a", "b", "parent", Confidence::Extracted);
        g.add_edge("a", "missing", "parent", Confidence::Extracted);
        g.add_edge("a", "a", "self", Confidence::Extracted);
        assert_eq!(g.edges.len(), 1);
        assert_eq!(g.index_edges().len(), 1);
    }
}
