# Opaline

A native graphical client for OpenCode servers, written in Rust without the
upstream Rune UI framework.

Opaline is a port of the OpenCode desktop shell (`packages/desktop` of
[sst/opencode](https://github.com/sst/opencode)) onto a self-contained Rust UI
stack built on [egui](https://github.com/emilk/egui)/eframe. The OpenCode server
keeps doing the agent work (sessions, models, tools, permissions); Opaline is
the window onto it: session sidebar, transcript, composer, streaming updates.

## Layout

```
apps/opaline-gui      the egui window (binary `opaline`)
crates/opaline-client HTTP/SSE client for the OpenCode V2 server API
opencode-upstream/    reference checkout of the original (not built, git-ignored)
docs/PORTING.md       scope, source mapping and milestones
```

## Build and run

```powershell
cargo build --release
.\target\release\opaline.exe --server http://127.0.0.1:4096
```

Options (also read from the environment):

| Flag | Env | Meaning |
|---|---|---|
| `--server URL` | `OPENCODE_SERVER` | OpenCode server base URL (default `http://127.0.0.1:4096`) |
| `--directory PATH` | `OPENCODE_DIRECTORY` | Location sent as `x-opencode-directory` |
| `--password PW` | `OPENCODE_PASSWORD` | Basic-auth password (user `opencode`) |
| `--probe` | | Headless smoke test: list sessions and exit |

## Tests

```powershell
cargo test --workspace
```

- unit tests of the client (wire types, SSE parser, URL encoding) and of the
  GUI logic (session tree, form seeding, running state, canvas math...);
- **frontend snapshot tests** (`apps/opaline-gui/tests/ui_snapshots.rs`):
  real widgets are rendered headlessly with `egui_kittest`/wgpu and compared
  against committed PNGs in `tests/snapshots/`. Regenerate after an
  intentional visual change with `UPDATE_SNAPSHOTS=1`; skip on machines
  without a GPU adapter with `OPALINE_SKIP_UI_SNAPSHOTS=1`;
- live tests against a running OpenCode V2 server when `OPENCODE_SERVER`
  (and optionally `OPENCODE_PASSWORD`/`OPENCODE_DIRECTORY`) are set; they are
  skipped otherwise. `apps/opaline-gui/tests/live_ui.rs` drives the whole
  window headlessly against that server: it clicks every tab, opens a session,
  types into the composer and runs the command palette from the keyboard,
  saving rendered frames to `%TEMP%\opaline-ui\`.

## Status

The client covers the V2 API surface the GUI needs (sessions, messages,
prompting with attachments, interrupt, permissions, forms, inbox, models and
agents, files with live reloads, VCS read-only views, worktrees, PTY terminal,
MCP servers, event stream) and the window is a working development
environment: session tree with search, streaming transcript rendered as
markdown with syntax highlighting, composer with per-session drafts, approval
and form dialogs, an attention center with toasts, a file browser/editor,
quick open, diff review with per-hunk decisions and comments to the agent,
a VT terminal with colors, notes, a two-session compare view, a spatial
canvas, a design workspace, an MCP/skills/providers panel, a session board, a
command palette, a context inspector and a knowledge graph of the workspace.
Sessions can be forked, handed off to a new session with a distilled prompt,
rewound with a staged revert, or restored from an exported transcript.

`docs/REVIEW-2026-12.md` is the honest review of this codebase against the
upstream server API: what is verified, what is missing and in which order to
close the gaps. `docs/DEV-ENVIRONMENT.md` maps every feature to its API and
status, `docs/PORTING.md` describes the port itself and
`docs/RESEARCH-INTEGRATION.md` what came from the surveyed projects.
