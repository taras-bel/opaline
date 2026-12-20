//! The vault view: knowledge the fleet has accumulated, visible to the
//! human — not just injected into agent prompts. Until this view existed,
//! the only way to see what agents had learned was opening markdown files
//! by hand, which is exactly the visibility gap §3 of the spec warns about:
//! a learning system whose knowledge is invisible to its operator is a
//! system the operator stops trusting.
//!
//! Deliberately read-only in v1: agents write, humans browse and search.
//! The confirmation queue (approve/edit/reject what the agent remembered)
//! is a separate milestone with its own design; pretending this list is
//! that queue would be worse than honest absence.
//!
//! State is plain data: scanning fills it in real use, tests hand-build it
//! — the same discipline as the transcript's DisplayItems.

use cpui::Ui;
use opaline_vault::{Note, Vault};
use std::path::{Path, PathBuf};

/// What one row of the note list needs — copied out of SearchHit so the
/// view's data is plain and the vault connection can drop after scanning.
#[derive(Debug, Clone)]
pub struct VaultRow {
    pub path: String,
    pub note_type: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Default)]
pub struct VaultView {
    pub rows: Vec<VaultRow>,
    pub query: String,
    pub selected: Option<String>,
    /// The selected note's body markdown, frontmatter stripped — the human
    /// reads prose, not yaml.
    pub content: String,
    pub meta_line: String,
    pub backlinks: Vec<String>,
    pub scanned: bool,
    pub error: Option<String>,
    /// Count of notes at last scan — the headline number next to the title.
    pub total: usize,
    #[allow(dead_code)]
    vault_root: Option<PathBuf>,
}

impl VaultView {
    /// Resolve the repository vault for the app's workspace root. The vault
    /// lives at repo level — fleet worktrees share it — so resolution
    /// starts at the app root, never at a lane's worktree.
    fn vault_dir(workspace_root: &Path) -> PathBuf {
        workspace_root.join(".opaline").join("vault")
    }

    /// Scan or refresh the note list. Rescan is cheap because the index
    /// short-circuits on mtimes; correctness matters more than cleverness
    /// here because agents write to the vault BETWEEN the human's visits —
    /// a stale list is precisely the lie this view exists to prevent.
    pub fn scan(&mut self, workspace_root: &Path) {
        let dir = Self::vault_dir(workspace_root);
        if !dir.exists() {
            self.rows.clear();
            self.total = 0;
            self.scanned = true;
            self.error = None;
            return;
        }
        match Vault::open(&dir) {
            Ok(vault) => {
                let _ = vault.rescan();
                let result = if self.query.trim().is_empty() {
                    vault.list()
                } else {
                    vault.search(self.query.trim(), 100)
                };
                match result {
                    Ok(hits) => {
                        self.total = vault.list().map(|all| all.len()).unwrap_or(hits.len());
                        self.rows = hits
                            .into_iter()
                            .map(|h| VaultRow {
                                path: h.path,
                                note_type: h.note_type,
                                title: h.title,
                                snippet: h.snippet,
                            })
                            .collect();
                        self.error = None;
                    }
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
                self.scanned = true;
                self.vault_root = Some(dir);
            }
            Err(e) => {
                self.error = Some(format!("vault unavailable: {e:#}"));
                self.scanned = true;
            }
        }
    }

    /// Load one note into the content pane. The body is markdown truth;
    /// provenance facts the machine injected (session, date) surface in the
    /// meta line — visible, but not masquerading as prose.
    pub fn select(&mut self, workspace_root: &Path, path: &str) {
        let dir = Self::vault_dir(workspace_root);
        let Ok(vault) = Vault::open(&dir) else {
            self.error = Some("vault unavailable".into());
            return;
        };
        match vault.read(path) {
            Ok(note) => {
                self.selected = Some(path.to_string());
                self.content = note.body.clone();
                self.meta_line = meta_line(&note);
                self.backlinks = vault.backlinks(path).unwrap_or_default();
                self.error = None;
            }
            Err(e) => {
                self.error = Some(format!("cannot read {path}: {e:#}"));
            }
        }
    }
}

fn meta_line(note: &Note) -> String {
    let kind = if note.frontmatter.note_type.is_empty() { "note" } else { note.frontmatter.note_type.as_str() };
    let mut parts = vec![kind.to_string()];
    if !note.frontmatter.confidence.is_empty() {
        parts.push(format!("уверенность: {}", note.frontmatter.confidence));
    }
    let date = if !note.frontmatter.created.is_empty() { note.frontmatter.created.clone() } else { note.frontmatter.updated.clone() };
    if !date.is_empty() {
        parts.push(date);
    }
    if !note.frontmatter.provenance.session.is_empty() {
        let session = &note.frontmatter.provenance.session;
        parts.push(format!("сессия {}", &session[..session.len().min(8)]));
    }
    if !note.frontmatter.superseded_by.is_empty() {
        parts.push(format!("⚠ замещена → {}", note.frontmatter.superseded_by));
    }
    parts.join(" · ")
}

/// Type ordering for the grouped list: knowledge the human most often
/// looks for first. Unknown/future types land in the tail group rather
/// than vanishing — forward compatibility is a rendering concern too.
const TYPE_ORDER: &[&str] = &[
    "lesson",
    "procedure",
    "episode",
    "preference",
    "project-note",
    "skill",
    "entity",
    "daily",
];

fn type_label(note_type: &str) -> &'static str {
    match note_type {
        "lesson" => "уроки",
        "procedure" => "процедуры",
        "episode" => "эпизоды",
        "preference" => "предпочтения",
        "project-note" => "проект",
        "skill" => "навыки",
        "entity" => "сущности",
        "daily" => "журнал",
        _ => "прочее",
    }
}

/// Intents the view raises during declaration — the app applies them after
/// the borrow ends, the same discipline as every other interaction here.
#[derive(Default)]
pub struct VaultIntents {
    pub select: Option<String>,
    pub refresh: bool,
    pub close: bool,
}

pub fn vault_ui(view: &mut VaultView, ui: &mut Ui<'_>) -> VaultIntents {
    let mut intents = VaultIntents::default();

    ui.row().w_fill().h_fill().children(|ui| {
        // ── Note list column ──
        ui.column().w(300).h_fill().p(10).gap(6).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.heading(format_args!("vault · {}", view.total));
                ui.spacer();
                if ui.button("↻").ghost().small().clicked() {
                    intents.refresh = true;
                }
                if ui.button("✕").ghost().small().clicked() {
                    intents.close = true;
                }
            });
            ui.text_input(&mut view.query).w_fill().placeholder("поиск по знаниям…");
            ui.separator();
            if let Some(err) = &view.error {
                ui.text(err.clone()).muted().text_sm();
            }
            if view.rows.is_empty() && view.error.is_none() {
                ui.column().p(16).gap(6).children(|ui| {
                    ui.text("пока пусто").muted();
                    ui.text("Знания появятся здесь, когда агенты начнут писать уроки, эпизоды и процедуры через memory-инструменты.")
                        .muted()
                        .text_sm();
                });
            }
            // Group ordering is a deliberate ranking (TYPE_ORDER), not the
            // scan's freshness order: interleaved types would otherwise
            // print the same group header repeatedly, and the groups the
            // human looks for most — lessons first — stay in a stable place.
            // During search the BM25 relevance order is the truth and rows
            // stay ungrouped — reordering hits by type would be the view
            // second-guessing the index the user explicitly queried.
            let mut rows = view.rows.clone();
            if view.query.trim().is_empty() {
                rows.sort_by_key(|r| TYPE_ORDER.iter().position(|t| *t == r.note_type).unwrap_or(TYPE_ORDER.len()));
            }
            let selected = view.selected.clone();
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    let mut last_group = String::new();
                    let grouped = view.query.trim().is_empty();
                    for row in &rows {
                        if grouped && row.note_type != last_group {
                            last_group = row.note_type.clone();
                            ui.text(type_label(&row.note_type)).text_sm().muted();
                        }
                        let title = if row.title.is_empty() { row.path.clone() } else { row.title.clone() };
                        let current = selected.as_deref() == Some(row.path.as_str());
                        let b = ui.button(title).w_fill();
                        let b = if current { b } else { b.ghost() };
                        if b.clicked() {
                            intents.select = Some(row.path.clone());
                        }
                        if !row.snippet.is_empty() {
                            ui.text(truncate(&row.snippet, 90)).muted().text_sm();
                        }
                    }
                });
            });
        });

        ui.vertical_separator();

        // ── Content pane ──
        ui.column().w_fill().h_fill().p(14).gap(8).children(|ui| {
            if view.selected.is_none() {
                ui.column().p(24).gap(6).children(|ui| {
                    ui.text("выбери заметку слева").muted();
                    ui.text("Уроки — обобщения с цепочкой замещения; эпизоды — карточки исправлений с диагнозом; процедуры — кандидаты на продвижение в навыки.")
                        .muted()
                        .text_sm();
                });
                return;
            }
            if !view.meta_line.is_empty() {
                ui.text(view.meta_line.clone()).muted().text_sm();
            }
            ui.separator();
            let content = view.content.clone();
            let backlinks = view.backlinks.clone();
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().max_w(760).gap(4).children(|ui| {
                    render_markdown(ui, &content);
                    if !backlinks.is_empty() {
                        ui.separator();
                        ui.text("обратные ссылки").text_sm().muted();
                        for link in &backlinks {
                            if ui.button(link.clone()).ghost().small().clicked() {
                                intents.select = Some(link.clone());
                            }
                        }
                    }
                });
            });
        });
    });

    intents
}

/// The same minimal markdown the transcript renders — one parser, one
/// visual language for prose everywhere in the app.
fn render_markdown(ui: &mut Ui<'_>, text: &str) {
    use crate::markdown::{parse, Block, Run};
    for block in &parse(text) {
        match block {
            Block::Paragraph(runs) => {
                ui.rich_text::<()>(|t| {
                    for run in runs {
                        match run {
                            Run::Text(s) => t.text(s),
                            Run::Bold(s) => t.bold(s),
                            Run::Italic(s) => t.italic(s),
                            Run::Code(s) => t.code(s),
                            Run::Link { text, .. } => t.text(text),
                        };
                    }
                });
            }
            Block::Code { text, .. } => {
                ui.column().w_fill().p(8).bg_muted().rounded_md().children(|ui| {
                    ui.text(text).mono();
                });
            }
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The data half of the view against a REAL vault on disk: scan lists
    /// what agents wrote, select loads content with frontmatter stripped
    /// and backlinks resolved. No GUI, no mocks — the vault files are the
    /// truth this view exists to show.
    #[test]
    fn scan_and_select_roundtrip_real_vault() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".opaline").join("vault");
        let vault = Vault::open(&dir).unwrap();

        // Notes as agents actually write them: markdown text with
        // frontmatter, parsed by the vault's own grammar.
        let lesson = Note::parse(
            "---
type: lesson
confidence: high
created: '2026-12-19'
provenance:
  session: session-abc123
---

# Never trust lenient parsing

Strictness is the default. See [[procedures/review-loop]].
",
        )
        .unwrap();
        vault.write("lessons/strict-parsing", &lesson).unwrap();

        let proc = Note::parse(
            "---
type: procedure
---

# Review loop

One pass, then verify.
",
        )
        .unwrap();
        vault.write("procedures/review-loop", &proc).unwrap();

        let root = tmp.path();
        let mut view = VaultView::default();
        view.scan(root);
        assert!(view.scanned);
        assert_eq!(view.total, 2, "both notes listed");
        assert_eq!(view.rows.len(), 2);

        // Search narrows by content — FTS is the vault's own, the view
        // merely asks.
        view.query = "strictness".into();
        view.scan(root);
        assert_eq!(view.rows.len(), 1, "FTS narrows the list");
        assert!(view.rows[0].path.contains("strict-parsing"));

        // Select: body without frontmatter, meta line carries provenance,
        // backlinks resolve the wiki-link from the lesson to the procedure.
        view.query.clear();
        view.select(root, "lessons/strict-parsing");
        assert!(view.content.contains("Never trust lenient parsing"), "body visible");
        assert!(!view.content.contains("confidence"), "frontmatter stripped from the prose");
        assert!(view.meta_line.contains("high"), "confidence in meta line: {}", view.meta_line);
        assert!(view.meta_line.contains("2026-12-19"), "date in meta line");
        assert!(view.meta_line.contains("lesson"), "type in meta line");

        view.select(root, "procedures/review-loop");
        assert_eq!(view.backlinks.len(), 1, "the lesson links here");
        assert!(view.backlinks[0].contains("strict-parsing"));
    }

    /// An empty or missing vault is a calm empty state, never an error —
    /// most repos have no vault yet on day one.
    #[test]
    fn missing_vault_is_empty_not_error() {
        let tmp = tempfile::tempdir().unwrap();
        let mut view = VaultView::default();
        view.scan(tmp.path());
        assert!(view.scanned);
        assert!(view.rows.is_empty());
        assert!(view.error.is_none(), "absence is not an error: {:?}", view.error);
    }
}

