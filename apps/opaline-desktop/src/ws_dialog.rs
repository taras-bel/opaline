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
    ui.dialog(DIALOG_KEY).title("Новый workspace").children(|ui| {
        ui.column().w(480).h(360).p(4).gap(10).children(|ui| {
            ui.text("Worktree — изолированная копия репозитория со своей веткой: агенты параллельно не мешают друг другу. Chat — каталог без git для вопросов и исследований.")
                .text_sm()
                .muted();

            ui.text("имя").text_sm().muted();
            ui.text_input(&mut state.name).w_fill();

            let kinds = [
                (WorkspaceKind::Worktree, "worktree"),
                (WorkspaceKind::Chat, "chat"),
            ];
            ui.row().gap(8).items_center().children(|ui| {
                ui.text("тип").text_sm().muted();
                ui.select(&mut state.kind, &kinds);
            });

            if state.kind == WorkspaceKind::Worktree {
                if repos.is_empty() {
                    ui.text("Нет зарегистрированных репозиториев — добавьте ниже путь к git-клону.")
                        .text_sm()
                        .muted();
                } else {
                    let options: Vec<(String, String)> =
                        repos.iter().map(|r| (r.id.clone(), r.name.clone())).collect();
                    if state.repo_id.is_empty() {
                        state.repo_id = repos[0].id.clone();
                    }
                    ui.row().gap(8).items_center().children(|ui| {
                        ui.text("репозиторий").text_sm().muted();
                        ui.select(&mut state.repo_id, &options);
                    });

                    // Stacked creation (§2.5): fork off another layer's
                    // branch instead of the repo default. Only live
                    // worktree workspaces of THIS repo can parent — a
                    // stack is one object database deep by construction.
                    let mut parents: Vec<(String, String)> = vec![(String::new(), "— нет, от default-ветки".into())];
                    for w in workspaces.iter().filter(|w| {
                        w.repo_id == state.repo_id
                            && w.kind == WorkspaceKind::Worktree
                            && w.status != WorkspaceStatus::Archived
                    }) {
                        parents.push((w.id.clone(), format!("слой: {}", w.name)));
                    }
                    if parents.len() > 1 {
                        if !parents.iter().any(|(id, _)| id == &state.parent_id) {
                            state.parent_id = String::new();
                        }
                        ui.row().gap(8).items_center().children(|ui| {
                            ui.text("стек").text_sm().muted();
                            ui.select(&mut state.parent_id, &parents);
                        });
                    }
                }
                ui.separator();
                ui.text("добавить репозиторий (путь к git-клону)").text_sm().muted();
                ui.row().gap(8).children(|ui| {
                    ui.text_input(&mut state.new_repo_path).w_fill();
                    if ui.button("Добавить").clicked() {
                        intents.add_repo = true;
                    }
                });
            }

            if !state.status.is_empty() {
                ui.text(&state.status).text_sm();
            }

            ui.spacer();
            ui.row().gap(8).children(|ui| {
                let can_create = state.kind == WorkspaceKind::Chat || !repos.is_empty();
                let btn = ui.button("Создать").primary();
                let btn = btn.disabled(!can_create);
                if btn.clicked() {
                    intents.create = true;
                }
                if ui.button("Отмена").ghost().clicked() {
                    intents.close = true;
                }
            });
        });
    });
    intents
}
