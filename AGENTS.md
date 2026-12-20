# AGENTS.md

Guidance for agents working in this repository. Project definition and the full roadmap live in `docs/AGENTIC-APP.md` — read it before architectural decisions.

## What this is

Opaline — a native Rust/cpui agentic development application. The workspace holds the agent runtime crates plus the GUI. `opencode-upstream/` is a read-only reference checkout (excluded from the workspace); `research/` holds study clones of other projects — never modify them, never copy their code (licenses: ELv2/GPL/Apache — ideas only).

## Verification rules (non-negotiable)

- **No mocks for verification.** Behavior is verified against real inference on a local llama.cpp server and real tool execution. Unit tests cover pure logic (classifiers, serializers, journal math); end-to-end behavior is verified live.
- Verification loop, in order:
  1. `cargo test -p <crate>` for the crates you touched — always green before you finish
  2. `opaline ping` — provider smoke test against the live server
  3. `opaline run --workspace <tmp> --mode auto --message "<task>"` — real agentic task
  4. `opaline verify` — scripted steering/interruption scenarios

## Local inference infrastructure

- Models live in `/d/models` (`Qwen3-30B-A3B-Q4_K_M.gguf` is the default verification model).
- llama-server CUDA build (RTX 5090 requires CUDA 12.8+/13.x — the winget Vulkan build runs 25x too slowly): `/d/llama-cuda/bin/llama-server.exe`
- Launch: `llama-server.exe -m /d/models/Qwen3-30B-A3B-Q4_K_M.gguf --jinja -ngl 99 -c 16384 --port 8080 --host 127.0.0.1` — `--jinja` is required for tool calling.
- The endpoint is OpenAI-compatible at `http://127.0.0.1:8080/v1` with streaming usage accounting (wire order: deltas → finish chunk → usage chunk → `[DONE]`).
- **Known instability (2025-12-19)**: the b13506 CUDA build loaded Qwen3-30B cleanly once, then reproducibly stalls mid-load on subsequent starts, and crashed mid-session twice. Zombie VRAM was ruled out (820MiB baseline). Unresolved — if the local server is needed, investigate newer builds or the compute cache. Cloud verification (Kimi) is the working path meanwhile.
- gemma-3 does not reliably tool-call; Qwen4-9B-Preview emits malformed tool JSON. Qwen3/Qwen3.5 families are the reliable local tool-callers.
- Moonshot/Kimi notes: international endpoint is `https://api.moonshot.ai/v1` (the .cn endpoint rejects international keys). kimi-k3 does clean tool calling with reasoning split into reasoning tokens; prompt caching is automatic and reported in `prompt_tokens_details`.

## GUI verification

- Live GUI tests: `OPALINE_API_KEY=sk-... cargo test -p opaline-desktop --test live` — they drive the real interface (type, click Send/Steer/Queue/Allow) against production Kimi inference. **Without the env var they skip silently and report green in 0.00s — a fast green run is meaningless.**
- Snapshot tests (`ui_tests`) pin rendering; mismatches write `.new.png` next to references — inspect visually, then copy over or `CPUI_UPDATE_SNAPSHOTS=1`. One theme (`opaline_theme()`) is shared by the binary and the tests, so snapshots pin what the user sees.
- Attachment previews parse in isolated worker processes: the same binary re-invoked with `--preview-one <path>`, one JSON document on stdout, killed at a 15s deadline. Never parse untrusted files in the UI process. In tests `app.preview_exe` must point at the real built binary (`target/debug/opaline-desktop.exe`) because the test-runner exe does not implement the worker mode.
- cpui 0.4 decodes only PNG (`Bitmap::from_png`/`from_rgba`); the wire format for images is JPEG (several times smaller) — decode thumbs with the `image` crate (`preview::bitmap_from_jpeg`).

## Fleet (M3) operational lessons

- **The headless-send exit discipline**: after `control.send(msg)` you MUST `drop(control)` — the session driver idles for input otherwise and `handle.await` hangs forever with the work already done. The zombie processes this produces hold `target/debug/opaline.exe` locked on Windows, so the next build fails at the link step. The Helmor scenario caught this; `wait_with_output()` in tests needs a timeout wrapper or a hung child is a deadlock, not a failure.
- **Shell layers eat backslashes**: python heredocs through the exec tool collapse `\` unpredictably, and git-bash `/tmp` vs python `/tmp` are different directories on this machine (despite cygpath claims — write test files via the edit tool or verify with `cat -A`). For Rust code containing `
` escapes, use the edit tool directly.
- **API concurrency**: the live GUI suite and the Helmor scenario both hit the same Kimi account — running them concurrently produces mass inference timeouts that look exactly like product regressions. Verify them sequentially.
- **Git assumptions that bite**: `default_branch` must never trust the checked-out HEAD (origin/HEAD → main/master existence → HEAD as last resort); `git rev-list --left-right --count base...HEAD` yields `behind ahead` in that order; push updates remote-tracking refs locally, so ahead-of-origin/base comparisons work without a fetch only for refs you pushed yourself.
- **Agent-resourcefulness boundary**: agents CAN recover from hangs (the Helmor resolver diagnosed a git-editor hang and recovered with GIT_EDITOR=true) — but every such recovery is burned tokens; the shell tool's non-interactive env exists precisely so they never have to.

- **Never run concurrent cargo test invocations against the same target dir when tests execute `CARGO_BIN_EXE` subprocesses** — the binary may be mid-relink when a parallel test executes it, producing surreal failures like "unknown argument" for commands that demonstrably exist. The fleet-test "regression" in the contracts session was exactly this artifact: 0.73s failures, perfect standalone passes, clean serial workspace run (302/302).

## Skills (M4) operational lessons

- **Injection bugs are invisible from outside**: an empty skills catalog and an ignored one produce identical transcripts. `OPALINE_DEBUG_PROMPT=1` dumps the composed system prompt — probe with a FAKE key, the print happens before any inference. This separated mechanism (catalog reached the prompt byte-perfect) from model behavior (activation attention is stochastic) in one step.
- **Memory and skills are redundant doors to the same knowledge** — a promoted procedure still exists as a vault note, and agents WILL sometimes retrieve it through memory_read instead of skill_use. The PROMOTED redirect line prepended by `opaline promote` teaches the distinction at read-time. Tests of skill activation must allow retries across independent attempts and treat memory-path retrieval as a statistic, not a failure.
- **Never trim note/skill bodies by character set** — `trim_start_matches(['
','
','-'])` eats the leading dashes of markdown lists. Slice past the exact fence instead.
- FTS5 trigram search does not stem and ANDs terms: a query word absent from the note ("version" vs "releases") sinks the whole search. When an agent's memory_search misses, check term overlap before suspecting the index.

## Memory/vault (M4) operational lessons

- **Test harnesses that `spawn()` a child and then `wait_with_output()` capture NOTHING unless stdio is explicitly piped** — spawn inherits the test's own stdout by default, which makes the child's output visible in `--nocapture` yet empty in the capture. The memory scenario's first "failure" was exactly this plumbing, while the product was already working.
- **Provenance must be machinery-injected, not model-recalled**: an agent cannot observe its own session id or today's date from inside the transcript — asking for them in a prompt without providing them is asking for hallucination. `opaline reflect` appends the facts to the prompt.
- **Rendered notes open with a blank line after the frontmatter fence** — `lines().next()` on a note body is empty, not the headline. Skip leading blank lines when extracting one-liners.
- Reflection design: resume the work session rather than starting fresh — the reflector IS the transcript's continuation, no re-narration cost.

## Browser (obscura) operational facts

- The browser is **obscura** (h4ckf0r0day/obscura, Rust, Apache-2.0) driven as an external binary — same discipline as git/gh, no linked engine. Resolution: `OPALINE_BROWSER` env → PATH → `%APPDATA%/opaline/bin/obscura.exe`. Install = download the release zip, **keep the bundled vcruntime DLLs beside both exes** (obscura + obscura-worker) or it silently won't start.
- **SSRF guard is on by default and blocks 127.0.0.1** — the tool layer passes `--allow-private-network` because dev-server verification on localhost is the browser's primary use case; the permission engine is the control plane, not the network perimeter.
- Vendor speed claims check out: ~60ms per localhost page load measured. `fetch --dump markdown` for extraction, `--screenshot` writes PNG, `--eval` executes JS in the settled page. Evidence index is TEXT-ONLY — screenshots land in `<workspace>/.opaline/shots/` and the path is the reference.
- The JS-hydration marker pattern (script-injected div text) is how you test a real browser vs an HTTP fetch — plain HTTP never sees injected content.

## Editor integration facts

- **RSCode** (rokartur/rscode — VS Code rebuilt in Rust on GPUI) is the preferred editor in the detection chain (`opaline-fleet::editor`), VS Code second, `OPALINE_EDITOR` env overrides outright. RSCode's layout mirrors upstream exactly: `rscode.exe` at root + `bin/rscode.cmd` shim; CLI contract is upstream-compatible — positional paths open folders, `--diff a b`, `-g file:line` exist for future deep-linking.
- Snapshots in ui_tests must pin `app.editors` — detection probes the real machine otherwise and rendering becomes host-dependent.
- **cpui ≠ GPUI**: opaline's immediate-mode CPU framework and the GPUI family (Zed/RSCode) are different paradigms — embedding GPUI components inside cpui windows is not component reuse. Integration happens at the process boundary (open-in-editor, future extension API), never by framework mixing.

## Unicode + panic hard-won lessons

- **`String::truncate`/`str` byte-indexing panics mid-character — Cyrillic sessions make this deterministic, not rare.** The compaction tombstone truncating at byte 2048 panicked on a tokio worker, the driver task died SILENTLY (nobody awaits the JoinHandle), and the session bricked with zombie 'running' turns while the GUI showed nothing. Correct idiom: `floor_char_boundary` or the walk-back loop in `opaline-tools::framework::cap_output`. Any byte cap on user/model text must be boundary-checked, and the regression test must use multibyte fixtures — ASCII test data is exactly what lets this class ship.
- Zombie 'running' turns are corpses by definition when a driver (re)starts — `interrupt_stale_turns` sweeps them at drive start; never trust the status column across process boundaries.

## Conventions

- Module-level doc comments (`//!`) explain the why; compact Rust, edition 2024, resolver 3.
- Tool outputs are capped (read 16KB, search/shell 8KB) with spillover into the evidence index — this is a hard invariant of the context discipline, not a tunable.
- The destructive-command classifier (`opaline-tools::shell::classify_command`) must stay conservative: when in doubt, classify higher.
- rusqlite `Connection` is not `Sync`: storage access goes through `Arc<Mutex<Connection>>` and locks are never held across `.await`.
- File writes on Windows: Python scripts must use `open(..., encoding='utf-8', newline='\n')` — the default cp1252 corrupts Unicode punctuation. Prefer the edit tool over nested heredocs for Rust code with escape sequences.
