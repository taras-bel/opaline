# Opaline

[![ci](https://github.com/taras-bel/opaline/actions/workflows/ci.yml/badge.svg)](https://github.com/taras-bel/opaline/actions/workflows/ci.yml)

**A native Rust agentic development environment — its own runtime, its own
interface, no server processes, no Electron.**

Opaline is a control tower for agentic development: a desktop application and
a headless CLI built around an in-process agent runtime written in Rust. The
model reads and edits files, runs commands, drives a browser, reviews diffs
and ships branches — under a permission engine you control, with memory that
accumulates across sessions and a fleet of parallel workspaces when one agent
is not enough.

The GUI renders on [cpui](https://crates.io/crates/cpui), a immediate-mode
Rust UI engine — the whole application is a single native binary.

```
cargo build --release
target/release/opaline-desktop.exe      # the control tower
target/release/opaline.exe --help       # the headless runtime
```

## What it does

**Agent runtime, in-process.** Streaming tool-calling loop with compaction,
steering, interruption and supervision — no external server, no plumbing.
Behavior verified against live inference; wire shapes pinned by fixtures
(see Verification discipline below for the honest split).

**Any provider, including free local ones.** OpenAI, Anthropic, Google, xAI
and any OpenAI-compatible endpoint. One-click discovery of local inference:
Docker Model Runner, Ollama, LM Studio, llama.cpp servers and TensorHive are
auto-detected on their ports — free verification and free private inference
out of the box.

**Mentor + executor mode.** The session model can consult a second,
independent model through the `consult_mentor` tool — a provider-backed model
or any of **17 auto-detected agent CLIs** (Claude Code, Codex, Cursor, Copilot,
Gemini, Grok, Kimi, Aider, Goose, …) running on their own subscriptions, no
API key needed. The mentor never sees the transcript: the executor writes a
self-contained brief, the answer comes back as advice. When the executor
fails three tool calls in a row, the runtime nudges it toward the mentor.

**Fleet: parallel agents in isolated workspaces.** One task = one git
worktree = one branch, orchestrated from a single window. Agents cannot
physically touch each other's files. Ship actions (commit, push, PR, merge)
with ahead/behind state, CI checks, stacked PRs, lifecycle scripts and
per-workspace port allocation. `opaline serve` exposes the fleet as HTTP+JSON;
`opaline mcp` exposes it to external agents.

**Memory that accumulates.** An Obsidian-compatible markdown vault per
project plus a personal one. FTS5 full-text search fused with embedding-based
semantic search (fastembed, local). `opaline reflect` distills finished
sessions into episodes and lessons; `opaline promote` turns proven procedures
into executable skills (`.opaline/skills/*/SKILL.md`) that future sessions
activate.

**MCP client.** Every MCP server in the ecosystem mounts as namespaced tools
(`mcp_<server>_<tool>`) with zero per-server code — workspace-level config in
`.opaline/mcp.json`, claude-desktop-compatible.

**Eyes: browser automation + vision.** The obscura headless browser driven as
an external binary — navigate, extract markdown, evaluate JS, screenshot.
Screenshots enter the context as user-role images through a wire shape that
works across providers.

**A review panel, not a review prompt.** Specialist subagents review diffs in
parallel with an evidence gate enforced in deterministic code — findings
without file:line evidence die in validation, not in the report.

**Sandboxed execution.** The shell tool can run commands inside kern, a
minimal WSL2 isolation layer with an egress allowlist enforced through a
filtering proxy — the agent works, the network perimeter holds. Sandbox
network policy is user-owned in `~/.opaline/config.json`; the model can only
narrow it, never widen it:

```json
{
  "sandbox": {
    "egress_policy": "user-allowlist",
    "egress_allow": ["pypi.org", "files.pythonhosted.org"]
  }
}
```

`egress_policy` is `deny-by-default` (the safe default), `user-allowlist`,
or `unrestricted` for users who explicitly accept open outbound network.
Agent-selected custom sandbox images must already be cached locally: registry
pulls are network egress too, so only the fixed default image may pull itself.

**Authorized security testing.** Opaline supports defensive security work
against infrastructure you own or have written consent for. The engagement
boundary is user-owned in `~/.opaline/security-scope.json` — the model can
name the scope id but can never widen the perimeter, and the file itself is
write-protected from agent tools in every mode:

```json
{
  "version": 1,
  "scope_id": "my-lab",
  "engagement_note": "authorized test of my own lab, ticket-123",
  "expires_at_unix": 1735689600,
  "targets": [{"host_or_cidr": "lab.example.com", "ports": [443]}],
  "max_rate_per_sec": 10
}
```

With a scope active, sandboxed shell egress is intersected with the
engagement targets, commands directly addressed outside the scope are
refused before launch, and optional nuclei scanning becomes available.
nuclei is off by default: the `security_scan` tool only exists after you
manually place a linux-amd64 nuclei binary at `~/.opaline/nuclei/nuclei` and
templates at `~/.opaline/nuclei/templates/` (kern boxes are Linux even on
Windows hosts). Scans always run inside kern with `-duc`/`-ni` mandatory —
no update phone-home, no interactsh third-party callbacks — and template
execution or cloud upload flags are structurally impossible in the mediated
argv. Findings land as structured evidence in `.opaline/sec-scan/`.

**Subagents, hooks, tasks.** Delegate subtasks behind a context firewall;
automate on runtime events with blocking pre-tool hooks that explain
themselves; the agent's working task list is externalized state you can see.

**Studios.** Design, game and video verticals inside the same binary —
design-system galleries, game templates, a keyframe timeline compiler with an
ffmpeg render backend.

**Editor integration.** A fleet control-tower extension for RSCode/VS Code
(`opaline editor-install`), plus a native editor mode inside the Opaline
window itself.

## Safety model

Full system access, in layers: a risk-classed permission engine (read /
write / destructive) → approval modes per session → OS-level sandboxing.
Permission cards survive navigation and queue honestly; unanswered requests
never drop into the void. Untrusted file previews parse in isolated worker
processes, never in the UI process.

## Repository layout

| Path | What it is |
|---|---|
| `apps/opaline-desktop` | The native GUI — control tower, transcript, composer, studios |
| `apps/opaline-cli` | Headless runtime driver: `run`, `verify`, `eval`, `serve`, `review`, … |
| `crates/opaline-core` | Agent runtime: driver loop, tools surface, permissions, mentor mode |
| `crates/opaline-providers` | Provider abstraction + streaming wire codecs |
| `crates/opaline-tools` | Tool implementations: shell, files, browser, MCP client, containers |
| `crates/opaline-fleet` | Workspace orchestration: worktrees, lanes, ship actions |
| `crates/opaline-vault` | Knowledge: markdown vault, FTS5 + semantic search |
| `crates/opaline-skills` | Executable skills with machine-enforced contracts |
| `crates/opaline-storage` | Session journals, sqlite state |
| `crates/opaline-studio` + `design` / `game` / `video` | Studio verticals |
| `installer/` | Standalone cpui setup wizard — embeds the binaries, never a workspace member |
| `integrations/rscode-extension` | Editor control-tower extension |
| `evals/` | Preregistered evaluation files — criteria fixed before the run |
| `docs/` | Design documents (Russian; `AGENTIC-APP.md` is the north star) |

## Installing

**Windows — the one-click wizard**: download `opaline-setup.exe` from the
[latest release](https://github.com/taras-bel/opaline/releases) and run it.
The CLI and desktop are embedded in the installer itself; the wizard places
them with the studios content, writes shortcuts, extends the user PATH, and
then downloads the managed tooling (obscura browser, ffmpeg, onyxine)
through the freshly installed CLI — a clean machine ends up with the full
battery in one pass. Headless mode for scripted setups:
`opaline-setup --install-to <dir> [--no-shortcuts] [--no-path] [--tools]`.

**Linux / macOS — the bootstrap script**:

```bash
curl -fsSL https://raw.githubusercontent.com/taras-bel/opaline/main/install.sh | bash
```

Same shape: newest release into `~/.local/share/opaline/bin`, tooling chain
behind it. `--no-tools` skips the downloads, `--tag vX` pins a release.

**Managed tooling** can be re-fetched or upgraded at any time:

```powershell
opaline browser-install      # the agent's web tools
opaline ffmpeg-install       # video-studio render backend (windows)
opaline onyxine-install   # local inference engine
```

## Building

Requires a stable Rust toolchain. Windows is the reference platform;
macOS and Linux build through the same workspace.

```powershell
cargo build --release        # everything
cargo test --workspace       # the full suite
```

The GUI renders on the CPU in debug builds — dependencies compile optimized
even in dev (configured in the workspace profile), so `cargo run -p
opaline-desktop` is usable without `--release`.

The setup wizard is a standalone crate in `installer/` (never a workspace
member — it embeds the release binaries and must build after them):
`cargo build --release --manifest-path installer/Cargo.toml`.

## The CLI

```
opaline run --workspace <dir> --mode auto --message "<task>"   # headless agentic task
opaline ping                                                   # provider smoke test
opaline verify        # scripted end-to-end scenarios against live inference
opaline eval          # preregistered evals, results published as-is
opaline review        # multi-perspective diff review over a workspace
opaline reflect       # distill a finished session into the vault
opaline promote       # promote a vault procedure into a project skill
opaline serve         # fleet state as HTTP+JSON on loopback
opaline mcp           # the fleet exposed to external agents over MCP stdio
opaline browser-install / ffmpeg-install / onyxine-install / editor-install  # managed tooling
opaline workspace / repo                                       # fleet management
```

## Verification discipline

The honest version, because the short one ("never mocks") was a lie of
omission: **unit tests pin pure logic and wire shapes** — classifiers,
serializers, journal math, codec framing — using scripted in-process
providers and socket-level fixtures where the edge under test is OUR half
of a spec-defined wire. **Product behavior and provider caprices are
verified against live inference** on real endpoints (Docker Model Runner
and Kimi are the working paths). **A skipped live test is never
verification** — live scenarios print an `OPALINE-SKIP` marker when their
key or tool is missing, CI lists exactly what went unverified, and
`OPALINE_LIVE_STRICT=1` turns any missing live environment into a loud
failure instead of a green 0.00s run. GUI rendering is pinned by snapshot
tests — real widgets rendered headlessly and compared pixel-wise against
committed references. Eval criteria are written down before the run and
never edited after. `AGENTS.md` is the operational memory of hard-won
lessons and is part of the engineering surface.

## License

MIT — see [LICENSE](LICENSE).
