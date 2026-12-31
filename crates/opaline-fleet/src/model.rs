//! The fleet's nouns. A Repo is a git repository the user pointed Opaline
//! at; a Workspace is one unit of work against it — usually a git worktree
//! with its own branch, fully isolated from its siblings by the filesystem,
//! which is the whole point of the design.

use serde::{Deserialize, Serialize};

/// How a workspace physically exists on disk. The doc's table (§2.2):
/// worktree is the default because isolation is what makes parallel agents
/// safe; local is the concession to reality; chat is no git at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceKind {
    Worktree,
    Local,
    Chat,
}

impl WorkspaceKind {
    pub fn name(self) -> &'static str {
        match self {
            WorkspaceKind::Worktree => "worktree",
            WorkspaceKind::Local => "local",
            WorkspaceKind::Chat => "chat",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "worktree" => Some(WorkspaceKind::Worktree),
            "local" => Some(WorkspaceKind::Local),
            "chat" => Some(WorkspaceKind::Chat),
            _ => None,
        }
    }
}

/// Kanban lanes of the control tower (§2.7). The lane is user-facing state
/// about where the work stands in the human's head, distinct from the
/// mechanical lifecycle (ready/archived) the system tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lane {
    InProgress,
    Review,
    Done,
    Backlog,
    Canceled,
}

impl Lane {
    pub fn name(self) -> &'static str {
        match self {
            Lane::InProgress => "in-progress",
            Lane::Review => "review",
            Lane::Done => "done",
            Lane::Backlog => "backlog",
            Lane::Canceled => "canceled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "in-progress" => Some(Lane::InProgress),
            "review" => Some(Lane::Review),
            "done" => Some(Lane::Done),
            "backlog" => Some(Lane::Backlog),
            "canceled" => Some(Lane::Canceled),
            _ => None,
        }
    }
}

/// Mechanical lifecycle (§2.2): create → setup → ready → archived →
/// (restored | deleted). Creating is instant; the worktree and setup script
/// catch up in the background, so "creating" is a real observable state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceStatus {
    Creating,
    Ready,
    Archived,
    /// Provisioning failed — the row stays as visible evidence instead of
    /// silently sticking in `creating` forever or vanishing without a trace.
    Failed,
}

impl WorkspaceStatus {
    pub fn name(self) -> &'static str {
        match self {
            WorkspaceStatus::Creating => "creating",
            WorkspaceStatus::Ready => "ready",
            WorkspaceStatus::Archived => "archived",
            WorkspaceStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "creating" => Some(WorkspaceStatus::Creating),
            "ready" => Some(WorkspaceStatus::Ready),
            "archived" => Some(WorkspaceStatus::Archived),
            "failed" => Some(WorkspaceStatus::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    pub id: String,
    pub name: String,
    /// The user's clone — worktrees branch off its object store.
    pub path: String,
    pub default_branch: String,
    /// Detected or declared forge: "github" | "gitlab" | "" for unknown —
    /// ship actions degrade honestly when there is no forge.
    pub forge: String,
    /// API base, e.g. https://api.github.com — empty when unknown.
    pub forge_api: String,
    /// Owner/repo slug for the forge API when known.
    pub forge_slug: String,
    pub created_at: i64,
    /// §2.2 automation: a merged workspace archives itself — shelving,
    /// never destruction, since restore rebuilds from the recorded commit.
    pub archive_on_merge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub repo_id: String,
    pub name: String,
    pub kind: WorkspaceKind,
    pub status: WorkspaceStatus,
    /// Absolute path of the checkout — for worktree kind under the
    /// configured workspaces root, for local the user's own directory.
    pub path: String,
    /// Branch backing the workspace. Empty for chat workspaces.
    pub branch: String,
    /// True when Opaline generated the branch name — archive deletes only
    /// those, user-owned branches are never destroyed.
    pub auto_branch: bool,
    /// Commit the workspace sat on when archived — restore recreates the
    /// worktree from it, which is what makes archive non-destructive.
    pub archived_commit: String,
    pub lane: Lane,
    pub pinned: bool,
    pub unread: bool,
    /// Stacked PRs: the parent workspace this one's branch forks from.
    /// Empty means a root stack or no stack at all.
    pub parent_id: String,
    /// Centrally allocated dev-server port (§2.3) — five parallel dev
    /// servers must not fight.
    pub port: i64,
    pub created_at: i64,
    pub archived_at: i64,
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
