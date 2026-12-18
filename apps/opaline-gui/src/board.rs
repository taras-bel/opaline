//! Kanban board of sessions: the "many parallel agents" overview.
//!
//! Columns are a local working state; `Running` and `Waiting` are derived
//! from live data (a busy session, or one with a pending permission/form),
//! so the board never lies about what an agent is doing. The manual
//! placement (Backlog / Ready / Review / Done) is persisted as JSON.

use eframe::egui;
use opaline_client::SessionInfo;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Column {
    Backlog,
    Ready,
    Running,
    Waiting,
    Review,
    Done,
}

impl Column {
    pub const ALL: [Column; 6] = [
        Column::Backlog,
        Column::Ready,
        Column::Running,
        Column::Waiting,
        Column::Review,
        Column::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Column::Backlog => "Backlog",
            Column::Ready => "Ready",
            Column::Running => "Running",
            Column::Waiting => "Waiting",
            Column::Review => "Review",
            Column::Done => "Done",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Column::Backlog => "backlog",
            Column::Ready => "ready",
            Column::Running => "running",
            Column::Waiting => "waiting",
            Column::Review => "review",
            Column::Done => "done",
        }
    }

    pub fn from_key(k: &str) -> Option<Column> {
        Column::ALL.into_iter().find(|c| c.key() == k)
    }

    /// Running and waiting are computed, the rest is the user's choice.
    pub fn is_derived(self) -> bool {
        matches!(self, Column::Running | Column::Waiting)
    }
}

/// Persisted board: one column per session id.
#[derive(Debug, Clone, Default)]
pub struct BoardState {
    placed: HashMap<String, Column>,
    /// Set when the placement changed and should be saved.
    pub dirty: bool,
}

impl BoardState {
    pub fn to_json(&self) -> String {
        let columns: std::collections::BTreeMap<&String, &str> =
            self.placed.iter().map(|(id, c)| (id, c.key())).collect();
        serde_json::json!({ "format": "opaline-board/v1", "columns": columns }).to_string()
    }

    pub fn from_json(text: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        if v.get("format")?.as_str()? != "opaline-board/v1" {
            return None;
        }
        let mut s = BoardState::default();
        for (id, c) in v.get("columns")?.as_object()? {
            if let Some(col) = c.as_str().and_then(Column::from_key) {
                s.placed.insert(id.clone(), col);
            }
        }
        Some(s)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = crate::settings::data_dir();
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("board.json"), self.to_json())
    }

    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(crate::settings::data_dir().join("board.json")).ok()?;
        Self::from_json(&text)
    }

    pub fn place(&mut self, id: &str, col: Column) {
        if self.placed.insert(id.to_string(), col) != Some(col) {
            self.dirty = true;
        }
    }

    pub fn column_of(&self, id: &str) -> Column {
        self.placed.get(id).copied().unwrap_or(Column::Backlog)
    }

    /// The column a session shows in: live running/waiting win over the
    /// manual placement.
    pub fn effective(&self, s: &SessionInfo, waiting: bool) -> Column {
        if s.time.busy() {
            Column::Running
        } else if waiting {
            Column::Waiting
        } else {
            self.column_of(&s.id)
        }
    }

    /// Draw the board; returns the session that was clicked.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        sessions: &[SessionInfo],
        waiting: &HashSet<String>,
        selected: Option<&str>,
    ) -> Option<String> {
        let mut open: Option<String> = None;
        let mut drop: Option<(String, Column)> = None;
        egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                for col in Column::ALL {
                    let mut cards: Vec<&SessionInfo> = sessions
                        .iter()
                        .filter(|s| self.effective(s, waiting.contains(&s.id)) == col)
                        .collect();
                    cards.sort_by_key(|s| std::cmp::Reverse(s.sort_key()));
                    let frame = egui::Frame::new()
                        .fill(ui.visuals().faint_bg_color)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(6));
                    let (_, payload) = ui.dnd_drop_zone::<String, _>(frame, |ui| {
                        ui.vertical(|ui| {
                        ui.set_width(220.0);
                        ui.horizontal(|ui| {
                            ui.strong(col.label());
                            ui.small(format!("{}", cards.len()));
                        });
                        ui.separator();
                        if cards.is_empty() {
                            ui.add_space(24.0);
                            ui.small(egui::RichText::new("drop a session here").color(crate::app::MUTED));
                        }
                        for s in cards {
                            let id = s.id.clone();
                            let title = s.title_or_id();
                            let resp = ui.dnd_drag_source(egui::Id::unique(("board-card", &s.id)), id, |ui| {
                                egui::Frame::new()
                                    .fill(if selected == Some(s.id.as_str()) {
                                        egui::Color32::from_rgb(0x2f, 0x6f, 0xed)
                                    } else {
                                        ui.visuals().widgets.inactive.bg_fill
                                    })
                                    .corner_radius(egui::CornerRadius::same(6))
                                    .inner_margin(egui::Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.vertical(|ui| {
                                            ui.set_width(190.0);
                                            ui.label(egui::RichText::new(title).small());
                                            if let Some(t) = s.time.updated_millis() {
                                                ui.small(
                                                    egui::RichText::new(crate::app::ago(t))
                                                        .color(crate::app::MUTED),
                                                );
                                            }
                                        });
                                    });
                            });
                            if resp.response.clicked() {
                                open = Some(s.id.clone());
                            }
                            ui.add_space(4.0);
                        }
                        });
                    });
                    if let Some(id) = payload {
                        drop = Some(((**id).to_string(), col));
                    }
                    ui.add_space(6.0);
                }
            });
        });
        if let Some((id, col)) = drop {
            // Running/waiting are derived: dropping there means "ready".
            self.place(&id, if col.is_derived() { Column::Ready } else { col });
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(id: &str, busy: bool) -> SessionInfo {
        let mut v = serde_json::json!({"id": id});
        if busy {
            v["time"] = serde_json::json!({"busy": 1});
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn placement_roundtrip_and_foreign_json() {
        let mut b = BoardState::default();
        b.place("ses_a", Column::Ready);
        b.place("ses_b", Column::Done);
        let back = BoardState::from_json(&b.to_json()).unwrap();
        assert_eq!(back.column_of("ses_a"), Column::Ready);
        assert_eq!(back.column_of("ses_b"), Column::Done);
        assert_eq!(back.column_of("ses_x"), Column::Backlog);
        assert!(BoardState::from_json("not json").is_none());
        assert!(BoardState::from_json(r#"{"format":"other"}"#).is_none());
    }

    #[test]
    fn live_state_wins_over_placement() {
        let mut b = BoardState::default();
        b.place("ses_a", Column::Done);
        assert_eq!(b.effective(&sess("ses_a", false), false), Column::Done);
        assert_eq!(b.effective(&sess("ses_a", true), false), Column::Running);
        assert_eq!(b.effective(&sess("ses_a", false), true), Column::Waiting);
        // Busy wins over waiting: an agent that runs is not waiting.
        assert_eq!(b.effective(&sess("ses_a", true), true), Column::Running);
    }

    #[test]
    fn placing_marks_dirty_once() {
        let mut b = BoardState::default();
        b.place("s", Column::Ready);
        assert!(b.dirty);
        b.dirty = false;
        b.place("s", Column::Ready);
        assert!(!b.dirty, "same column must not dirty the board");
        b.place("s", Column::Review);
        assert!(b.dirty);
    }

    #[test]
    fn keys_are_stable() {
        for c in Column::ALL {
            assert_eq!(Column::from_key(c.key()), Some(c));
        }
        assert_eq!(Column::from_key("nope"), None);
    }
}
