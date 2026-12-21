//! Workspace creation dialog: name, kind, repo. Worktree workspaces fork
//! off a registered repo (the default and the isolation guarantee); chat
//! workspaces are scratch directories for questions and research; local is
//! the migration path and lives outside this dialog — the launch import
//! covers it.

use cpui::Ui;
use opaline_fleet::{Repo, Workspace, WorkspaceKind, WorkspaceStatus};

pub const DIALOG_KEY: &str = "workspace-new";

pub struct WsDialogState {
    pub name: String,
    pub kind: WorkspaceKind,
    /// Repo id for worktree creation; empty picks the first.
    pub repo_id: String,
    /// Parent workspace id for stacked creation (§2.5); empty = root layer
    /// forking off the repo's default branch.
    pub parent_id: String,
    /// Path input for registering a NEW repo — the fleet grows from here.
    pub new_repo_path: String,
    pub status: String,
    pub open: bool,
}

impl WsDialogState {
    pub fn new() -> Self {
        WsDialogState {
            name: String::new(),
            kind: WorkspaceKind::Worktree,
            repo_id: String::new(),
            parent_id: String::new(),
            new_repo_path: String::new(),
            status: String::new(),
            open: false,
        }
    }
}

pub struct WsIntents {
    pub create: bool,
    pub add_repo: bool,
    pub close: bool,
}

pub fn render_dialog(ui: &mut Ui<'_>, state: &mut WsDialogState, repos: &[Repo], workspaces: &[Workspace]) -> WsIntents {
    let mut intents = WsIntents { create: false, add_repo: false, close: false };
    let tk = crate::theme::tokens(ui);
    let t = ui.theme();
    ui.dialog(DIALOG_KEY).title("Новый workspace").children(|ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            ui.field("Название").children(|ui| {
                ui.text_input(&mut state.name).w_fill().placeholder("например: fix-auth").autofocus();
            });

            ui.segmented(&mut state.kind).w_fill().aria_label("Тип").children(|g| {
                g.item(WorkspaceKind::Worktree, "Worktree").icon(cpui::IconName::Worktree);
                g.item(WorkspaceKind::Chat, "Chat").icon(cpui::IconName::MessageSquare);
            });
            let hint = if state.kind == WorkspaceKind::Worktree {
                "Изолированная копия репозитория со своей веткой — агенты работают параллельно и не мешают друг другу."
            } else {
                "Каталог без git — для вопросов, исследований и черновиков."
            };
            ui.text(hint).text_size(12).text_color(tk.faint).line_height(18);

            if state.kind == WorkspaceKind::Worktree {
                if repos.is_empty() {
                    ui.row().w_fill().p(10).gap(8).rounded(8).bg(tk.warning.alpha(0.1)).items_center().children(|ui| {
                        ui.icon(cpui::IconName::Info).size(14).text_color(tk.warning);
                        ui.text("Нет зарегистрированных репозиториев — добавьте путь к git-клону ниже.")
                            .text_size(12)
                            .line_height(18);
                    });
                } else {
                    let options: Vec<(String, String)> =
                        repos.iter().map(|r| (r.id.clone(), r.name.clone())).collect();
                    if state.repo_id.is_empty() {
                        state.repo_id = repos[0].id.clone();
                    }
                    ui.field("Репозиторий").children(|ui| {
                        ui.select(&mut state.repo_id, &options).w_fill();
                    });

                    // Stacked creation (§2.5): fork off another layer's
                    // branch instead of the repo default. Only live
                    // worktree workspaces of THIS repo can parent — a
                    // stack is one object database deep by construction.
                    let mut parents: Vec<(String, String)> = vec![(String::new(), "нет — от основной ветки".into())];
                    for w in workspaces.iter().filter(|w| {
                        w.repo_id == state.repo_id
                            && w.kind == WorkspaceKind::Worktree
                            && w.status != WorkspaceStatus::Archived
                    }) {
                        parents.push((w.id.clone(), format!("слой поверх {}", w.name)));
                    }
                    if parents.len() > 1 {
                        if !parents.iter().any(|(id, _)| id == &state.parent_id) {
                            state.parent_id = String::new();
                        }
                        ui.field("Стек").children(|ui| {
                            ui.select(&mut state.parent_id, &parents).w_fill();
                        });
                    }
                }
                ui.column().w_fill().h(1).bg(t.border).children(|_| {});
                ui.field("Добавить репозиторий — путь к git-клону").children(|ui| {
                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.text_input(&mut state.new_repo_path).w_fill().placeholder("D:\\projects\\my-repo");
                        if ui.button("Добавить").icon(cpui::IconName::FolderPlus).outline().clicked() {
                            intents.add_repo = true;
                        }
                    });
                });
            }

            if !state.status.is_empty() {
                ui.text(&state.status).text_size(12).text_color(t.muted_foreground);
            }

            ui.row().w_fill().gap(8).pt(4).children(|ui| {
                ui.spacer();
                if ui.button("Отмена").ghost().clicked() {
                    intents.close = true;
                }
                let can_create = state.kind == WorkspaceKind::Chat || !repos.is_empty();
                if ui.button("Создать").primary().disabled(!can_create).clicked() {
                    intents.create = true;
                }
            });
        });
    });
    intents
}
