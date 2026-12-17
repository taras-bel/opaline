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
  skipped otherwise.

## Status

Milestone 1: the client (sessions, messages, prompt, interrupt, event SSE) and
the window shell (session list, transcript, composer, stop, new session,
delete, connect/reconnect).
Milestone 2 (partial): assistant content updates streamed in place, running
state from execution events, session rename, parallel isolated sessions in git
worktrees (`+ Worktree` creates a worktree through the server's worktree API and
opens a session inside it), session tree/search and a context-usage meter.
Milestone 3: multimodal input: dropping images or files onto the window attaches
them to the next prompt as inline `data:` URLs, and user messages show their
attachments, so a vision-capable model on the server can see them. The right
panel lists the session directory and opens files in viewer tabs (Chat/Files).
A Rust-native design workspace (a subset of OpenDesign) lives in the Design tab:
design-system tokens from `design-tokens.json`/`tokens.css`/`DESIGN.md`, a
rect/text canvas with an inspector, HTML/JSON export, and hand-off to the agent.
See `docs/PORTING.md`, `docs/RESEARCH-INTEGRATION.md` and
`docs/DEV-ENVIRONMENT.md` for the roadmap to a full development environment.
