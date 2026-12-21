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
- **Docker Model Runner is the free verification path** (the user's GPU is often busy with their own inference-engine testing — NEVER start llama-server or load big models locally without asking). DMR exposes an OpenAI-compatible endpoint at `http://127.0.0.1:12434/engines/v1` (no API key). Verified tool-callers among the downloaded models: `docker.io/ai/gemma4:latest` (7.5B, fast) and `huggingface.co/jackrong/qwopus3.5-9b-coder-gguf:Q4_K_M` (~15s/turn). deepseek-r1-70b and qwen3.6-35b time out on this hardware — do not probe heavy models. The GUI settings dialog auto-discovers DMR/Ollama/llama-server/LM Studio on their well-known ports, so free providers are one click away.
- **kern is the sandboxed-execution layer** (v0.63.7, `%LOCALAPPDATA%\kern\kern.exe`, own minimal WSL2 distro — independent of Docker Desktop entirely). The `shell` tool's `sandbox=true` runs commands in an ephemeral kern box with the workspace bind-mounted at /ws. Measured: warm box roundtrip ~130ms including the wsl.exe crossing; 9P bridge cost negligible at agent workloads — but host toolchain builds (cargo/npm) belong on the host regardless: inside the box is Linux sh, NOT Windows. The egress allowlist is real enforcement through kern's filtering proxy (verified live: allowlisted host passes, others refused). WSL path conversion: `D:\x` → `/mnt/d/x`; MSYS path mangling in git-bash eats `/mnt/...` unless MSYS_NO_PATHCONV=1.
- Moonshot/Kimi notes: international endpoint is `https://api.moonshot.ai/v1` (the .cn endpoint rejects international keys). kimi-k3 does clean tool calling with reasoning split into reasoning tokens; prompt caching is automatic and reported in `prompt_tokens_details`.

## GUI state-machine lessons

- **An unanswered permission card must never die on navigation** — `pending_permission = None` on a switch path used to drop the request into the void while the driver blocked on it forever. `repark_unanswered()` runs first in switch_workspace/switch_session; the FIFO drains on ANSWER (`answer_pending_permission`), not only on navigation. Regression lock: `ui_tests::unanswered_permission_survives_navigation_and_drains_on_answer`.
- Resurfacing keys off `host.active_session` — tests that bypass driver startup must set it by hand or the adopt path never fires.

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
- **An mtime short-circuit must stamp REAL file mtimes, never now()** — the vault's indexer stamped wall-clock-now, so unchanged files never compared equal (every rescan reindexed everything, silently defeating the documented design) AND fast external rewrites could land in the same millisecond as the stamp and compare FALSELY equal (the change went invisible — an intermittent CI failure on fast linux machines). Same-millisecond write+rewrite is genuinely undetectable by mtime; tests must sleep BETWEEN the original write and the rewrite, not after it.

## Vision channel operational facts

- **The wire shape that works everywhere is images in USER-role messages** — tool-result image parts are a provider-by-provider minefield, so `ToolOutput.images` is injected by the runtime as a synthetic user message right after the tool result, with a bracketed provenance note naming the tool (the compaction/supervision precedent). Regression lock: `vision_channel` tests.
- **DMR gemma4 IS vision-capable** — verified live: correct colors off a canvas-rendered checkerboard whose pixels are invisible to DOM extraction. Free local vision exists; the first empty-answer probe was just max_tokens eaten by reasoning_content — budget vision probes generously.
- **Images are opt-in expensive context**: `browser_screenshot(return_image=true)` — default off. MCP image parts ride always (a screenshot tool stripped of its image is pointless). A small screenshot costs single-digit thousands of input tokens.
- **Native tools shadow MCP equivalents in model choice**: given both `browser_screenshot` and `mcp_obscura_browser_screenshot`, the model picks the native. MCP's unique value is the stateful session surface natives lack (click/type/persist across calls), not duplication.
- **`opaline browser-install`** installs/upgrades obscura from GitHub releases: asset matrix per platform, extraction through the system bsdtar (present since Windows 10 2018 — no archive crates for a twice-a-year operation), verified by a `--version` probe of the placed binary, never by hope.
- **Session rows are ensured in `drive()` itself now** — the FK silent-death bit twice (run_delegated's caller, then the vision test), so the runtime INSERT-OR-IGNOREs at startup; first proper writer wins, nothing is overwritten.

## MCP client operational facts

- **opaline is an MCP CLIENT now** (`opaline-tools::mcp_client`) — every MCP server in the ecosystem mounts as namespaced tool proxies (`mcp_<server>_<tool>`) with zero per-server code. Config: `.opaline/mcp.json` in workspace (per-key wins) over `~/.opaline/mcp.json`, tolerates both bare shape and claude-desktop `{"mcpServers": ...}` envelope.
- **Protocol truth**: newline-delimited JSON-RPC 2.0 on stdio, server picks the protocol version (offer 2025-06-18, accept what returns). stderr MUST drain on its own task or the server deadlocks mid-handshake on a full pipe; the demux reader failing means the server died — every waiter is failed loudly, not left to time out.
- **Verified live**: obscura mcp exposes **38 browser tools** — navigate THEN read in separate calls against the same live page (the persistent-session capability one-shot tools never had). gemma4 drove navigate→markdown correctly on first run.
- **Context cost is real**: 38 extra tool specs pushed the system turn to ~23k input tokens on a small model. `obscura mcp --slim` exists; per-server tool filtering config is a parked follow-up. Mount servers deliberately, not by the dozen.
- **Risk honesty for opaque external actions**: unannotated MCP tools classify Write, readOnlyHint→Read, destructiveHint→Destructive. obscura tools are mostly UNANNOTATED — they cost Write-class permission even for reads until upstream annotates.
- **kill_on_drop + Arc-in-proxy**: servers live exactly as long as the toolset — no orphaned chromium, no premature death mid-conversation.
- The desktop wiring mirrors the CLI (wiring.rs, spawned on the wiring runtime inside the sync closure).

## Managed tooling install discipline

- The `*-install` command family (browser/ffmpeg/tensorhive/editor) shares one shape: fetch a release asset → extract with the SYSTEM bsdtar (no archive crates for a twice-a-year operation) → place into `%APPDATA%/opaline/bin` → verify by probing the binary's `--version`, never by hope.
- **The tensorhive asset matrix is a CROSS-REPO CONTRACT**: opaline's `tensorhive-install` looks for exactly `tensorhive-x86_64-windows.zip` / `tensorhive-x86_64-linux.tar.gz` / `tensorhive-aarch64-macos.tar.gz` with binaries flat at the archive root, and the release workflow in the tensorhive repo must produce exactly those names. Change one side, change both. tensorhive dlopen's CUDA at runtime (libloading), so one binary per platform serves CPU-only and CUDA machines alike — no per-accelerator variants.
- tensorhive is pre-release: while `releases/latest` 404s the installer must say so honestly and point at the repo — never pretend a partial success.
- **GitHub's `releases/latest` endpoint NEVER returns prereleases** — it is full-releases-only by API design, and a project publishing prereleases (tensorhive by design) 404s there forever. The list endpoint carries both kinds newest-first; pick the newest non-draft. This bug was invisible until the first real release existed — the 404 degradation path and the download path can never be live-verified in the same era, which is exactly what end-to-end means.
- **The managed bin dir is a cross-crate contract, not a local choice** — resolvers in opaline-tools read %APPDATA%/opaline/bin on windows and ~/.local/share/opaline/bin on unix; the CLI install commands originally wrote to $HOME/opaline/bin on unix, a path no resolver reads (installs would have landed into the void). `managed_bin_dir()` in the CLI mirrors the resolver contract exactly.
- **opaline-setup (installer/) is a standalone crate by necessity** — it embeds target/release binaries via include_bytes!, so workspace membership would compile it in parallel with its own payloads. Build order is law: cli+desktop release first, installer second (release.yml does exactly this). Its empty [workspace] table opts out of the parent workspace.
- **The setup wizard's tooling chain rides the embedded CLI** — browser/ffmpeg/tensorhive installs are child processes of the freshly placed opaline.exe, so the wizard can never drift from the manual path. Headless smoke-test mode: `opaline-setup --install-to <dir> [--no-shortcuts] [--no-path] [--tools]` — verified end-to-end: COM shortcuts written, registry PATH appended (idempotent), studios payload complete 7/7, all three tooling downloads verified by their own version probes. Clean up test artifacts afterwards: the steps mutate the real user environment by design.
- **Pipe-draining applies to ourselves** — a child process whose stdout AND stderr are both piped must have stderr drained on its own thread; sequential draining deadlocks the child on a full pipe. The installer's first version wrote the correct lesson in a comment and implemented it wrong anyway.
- **Wall-clock bounds prove machine speed, not program properties** — the review panel's 400ms concurrency bound flaked on a loaded windows CI runner with correct concurrency. Property proofs need machine-independent gauges: strict serialization can never lift an inflight high-water mark past 1 on ANY machine, fast or slow. Same family as the mtime flake: timing assumptions are environment assumptions in disguise.

## Browser (obscura) operational facts

- The browser is **obscura** (h4ckf0r0day/obscura, Rust, Apache-2.0) driven as an external binary — same discipline as git/gh, no linked engine. Resolution: `OPALINE_BROWSER` env → PATH → `%APPDATA%/opaline/bin/obscura.exe`. Install = download the release zip, **keep the bundled vcruntime DLLs beside both exes** (obscura + obscura-worker) or it silently won't start.
- **SSRF guard is on by default and blocks 127.0.0.1** — the tool layer passes `--allow-private-network` because dev-server verification on localhost is the browser's primary use case; the permission engine is the control plane, not the network perimeter.
- Vendor speed claims check out: ~60ms per localhost page load measured. `fetch --dump markdown` for extraction, `--screenshot` writes PNG, `--eval` executes JS in the settled page. Evidence index is TEXT-ONLY — screenshots land in `<workspace>/.opaline/shots/` and the path is the reference.
- The JS-hydration marker pattern (script-injected div text) is how you test a real browser vs an HTTP fetch — plain HTTP never sees injected content.

## Fleet API + RSCode extension facts

- **`opaline serve` is the integration surface**: HTTP+JSON on 127.0.0.1:4701, read-only in this slice. `/health` + `/api/fleet` (control-tower snapshot). Ownership discipline: a second spawn exits quietly when the port already answers as opaline-serve — the editor extension spawns BLINDLY and relies on exactly this.
- **Snapshot assembly lives in `opaline-fleet::snapshot`, NOT the binary** — the first version assembled in serve.rs and the test copied the logic into a harness, which is false confidence by construction; the fleet crate owns it and the HTTP shell is thin. The move immediately caught a real bug: `ahead_behind` returns **(AHEAD, BEHIND)** — reordered from raw rev-list — and the first assembly destructured them swapped, inverting the control tower's arrows.
- **open_fleet returns the WORKSPACES ROOT as its PathBuf, not the store dir** — confusing them opens a fresh empty fleet.db in the wrong place and the API goes silently empty (stray at `~/opaline/workspaces/fleet.db` was exactly this).
- **RSCode extension host is real**: Bun-based, VS Code API largely intact (652/678 parts). Empirically verified: scan → activation → commands/window APIs live. BUT the scanner cache (`~/.rscode/extensions/extensions.json`) does NOT reliably invalidate — `opaline editor install` deletes it as part of install. Webview has 9 open gaps — UI in extensions goes through TreeView, not webview.
- **opaline.exe binary resolution everywhere follows one discipline**: env override → `%APPDATA%/opaline/bin/opaline.exe` → PATH. The extension spawns serve itself when unreachable; verified cold-start end-to-end (evidence file carries the data-plane result, not just activation).
- **Extension verification discipline**: activation evidence file with data-plane contents (repos/workspaces counts) — an extension that activated but can't reach the API is indistinguishable from a dead one visually.
- **The bin-name collision is dead**: opaline-gui (legacy OpenCode client) and opaline-cli both emitted `opaline.exe` — target dir was a coin flip, build-order-dependent staleness haunted this whole session. gui binary is now opaline-gui.exe.
- **tungstenite is already in the tree** (opaline-gui dep) — the CDP client slice for obscura serve does not need dependency archaeology.

## Editor integration facts

- **RSCode** (rokartur/rscode — VS Code rebuilt in Rust on GPUI) is the preferred editor in the detection chain (`opaline-fleet::editor`), VS Code second, `OPALINE_EDITOR` env overrides outright. RSCode's layout mirrors upstream exactly: `rscode.exe` at root + `bin/rscode.cmd` shim; CLI contract is upstream-compatible — positional paths open folders, `--diff a b`, `-g file:line` exist for future deep-linking.
- Snapshots in ui_tests must pin `app.editors` — detection probes the real machine otherwise and rendering becomes host-dependent.
- **cpui ≠ GPUI**: opaline's immediate-mode CPU framework and the GPUI family (Zed/RSCode) are different paradigms — embedding GPUI components inside cpui windows is not component reuse. Integration happens at the process boundary (open-in-editor, future extension API), never by framework mixing.

## Code intelligence (cqs) operational facts

- cqs (jamie8johnson/cqs, MIT) is driven as an external binary — same discipline as git/gh/obscura. Resolution: `OPALINE_CQS` env → PATH → `%APPDATA%/opaline/bin/cqs.exe`. First-run model download is **~1.3GB** (embeddinggemma-300m ONNX into the HF cache); `CQS_DISABLE_TENSORRT=1` is set for every subprocess because gemma is on the TRT incompatibility list and the probe chain is pure cost.
- **cqs anchors its project root at `.git`, NOT `.cqs`** — outside a git repo it falls back to a slot at `$HOME` and indexes THE ENTIRE USER PROFILE (observed: 45223 files, 16GB RAM, hours of CPU on a 4-file fixture missing git init). The tools guard on `.git` presence before ever running cqs; never bypass that guard.
- **Output is the truth, not the exit code**: `cqs` exits 2 for "No results found" (a legitimate empty answer), and v1.54.0 on Windows fails the HNSW fsync (os error 5) AFTER printing "Index complete" — the index is fully written and usable. Both are upstream quirks encoded in the tools' result handling.
- Index lifecycle is free: `cqs index` is mtime-incremental (~70ms no-op), so tools reindex before every query and staleness never exists. Cold full index on THIS repo: ~7 minutes CPU (GPU EP DLLs are missing from the release zip — CUDA acceleration is a parked follow-up). Query latency ~2s cold (model load dominates), brute-force fallback because the fsync bug leaves HNSW without a manifest — fine at this scale.
- Semantic calibration honesty: queries must be conceptual but not over-abstract — "surviving flaky unreliable network communication" scored below threshold on a retry-logic fixture while "resilient fetching when remote calls fail" hit 0.52. Test queries are calibrated against the real binary, never wished.
- `.cqs/` is machine state: the tools auto-add it to the common git dir's `info/exclude` (covers all worktree lanes at once); the repo's own `.gitignore` carries it too.

## Semantic memory (embeddings) operational facts

- **fastembed + MultilingualE5Small, fully local** — no network, no key, no cost. The model (~120MB) downloads once into `%APPDATA%/opaline/fastembed` on first use; `warm()` runs on a background thread at session start (`vault_for_workspace` does it — every consumer gets it free).
- **The resilience contract is the load-bearing piece**: searches embed ONLY when the model is already warm. First-run download or an offline machine degrades to FTS-only forever — never a user-facing stall, never an error. `embed_pending` without a warm model is a no-op.
- **e5 prefixes are not optional**: documents embed as `passage: ...`, queries as `query: ...` — the family degrades measurably without them.
- Search is RRF fusion of FTS5 + cosine over the vectors. Brute-force scan is correct at vault scale (hundreds of notes = microseconds); sqlite-vec indexing pays only at evidence scale.
- **Honest calibration**: on the real 38-note vault, zero-overlap conceptual queries hit top-1 for 2/3 cases (verification, TDD); a diffuse debugging paraphrase missed its target in top-5. Small-model semantics are a ranking HINT fused with FTS, not an oracle — in production the FTS half covers exact terms, the vector half covers paraphrase. The gated quality test (`OPALINE_REAL_VAULT=... cargo test -p opaline-vault real_vault -- --nocapture`) is the regression floor, not a quality guarantee — never tune it to the test queries.
- Long notes truncate at the model's 512-token input — chunking is a parked follow-up if quality data demands it.

## Subagent operational facts

- **The child runs on the parent's tool-execution future — no spawn.** Interrupting the parent drops the whole subtree at the next poll; orphaned children are impossible by construction. This is why `run_delegated` (single-turn, no inbox) exists instead of reusing the multi-turn driver: the inbox is exactly what forces a spawn boundary.
- **Depth-1 is structural**: the wiring assembles the child toolset without `task` — absence, not a counter.
- **Everything else is shared verbatim**: permission engine (clones share mode through Arc), handler (approval asks reach the user transparently), hooks, vault-armed system prompt + subagent addendum. Delegation must not weaken the control plane nor disarm memory.
- Child transcripts are real sessions (`<parent>-sub-<millis>`), inspectable in the store; the parent receives only the final report — that asymmetry IS the context firewall.
- The scripted test distinguishes child requests by the "SUBAGENT" addendum in the system prompt — same signal the wire carries in production.
- Small-model reality (gemma4 live run): children on weak models explore shallowly — fine for verification, but delegated exploration quality tracks model strength; route real work accordingly.

## Review panel operational facts

- **The panel is runtime-orchestrated, not model-driven** — the gstack lesson (0/20 full-sequence completion when the model merely follows a skill) dissolves by construction: the runtime fans out specialist subagents in parallel, gates, dedups, assembles. `opaline review --workspace <path> [--base ref] [--outside-base-url ... --outside-model ...]`, report in `.opaline/reviews/`.
- **Measurement-driven machinery fixes, preregistered on a 5-seeded-bug fixture (gemma4, free)**:
  1. Proximity-only dedup ATE an SQL injection (merged into an inverted-validation finding 3 lines away) — small files host distinct defects numerically close. Merge key is now QUOTE overlap, and merge is LOSSLESS (both titles/details concatenated) because the asymmetry is brutal: a surviving duplicate costs one redundant paragraph, a deleted distinct defect is exactly what the panel exists to prevent.
  2. Small models CANNOT count lines — the control run drifted on every single line (3-4 off in a 37-line file). `derive_true_line` computes the real new-file line from the quote's position in the diff hunks (the gate already proved presence, so position is a fact). Result: every report line exact.
- **Published measurement numbers (both, as preregistered)**: panel 5/5 seeds with exact lines; single-pass control 4/5 seeds with every line wrong — the miss was the path-traversal write, the second-most-severe security seed. Fixture is small and dense (46 lines, 5 bugs — unrealistic density), so the delta understates: single-pass degrades with diff size, the panel's fan-out does not. Larger-fixture measurement is a parked follow-up.
- **The evidence gate's value is real but asymmetric**: it rejected 1 hallucination in run 1, 0 in later runs — its presence disciplines what we trust, not how often it fires.
- Reviewers carry a READ-ONLY toolset (ReadFile/ListDir/Grep/Grep) — the panel reports, fixing is the user's separate decision. `run_delegated` creates its own session record now (INSERT OR IGNORE inside) — the caller-creates boundary produced the FOREIGN KEY failure mode twice independently.

## Mentor (mentor+executor) operational facts

- **Topology: mentor-by-invocation** — the executor owns the loop; the mentor answers `consult_mentor` calls. Core in `crates/opaline-core/src/mentor.rs`; selection in `config.mentor` (`Off`/`Provider{id,model}`/`Cli{id}`); wiring in desktop `wiring.rs` and CLI `run()`; picker in the composer flow row. The driver rebuilds on change (same machinery as provider/model/effort).
- **Two wire-level traps proven by live fire (one paid round trip each — do NOT re-verify on paid APIs)**:
  1. Kimi pins `temperature` to exactly 1 — any hardcoded value in the consult request is a 400. Mentor requests carry NO temperature override.
  2. Reasoning mentors (kimi-k3.1-pro) spend the whole `max_tokens` budget on reasoning before one content token — a capped consult returns EMPTY with success status (the vision-probe trap verbatim). Mentor requests carry NO max_tokens cap.
- **ZCode (z.ai) headless CLI invocation, reverse-engineered and verified**: exe = `<ZCode install>/ZCode.exe` itself with `ELECTRON_RUN_AS_NODE=1` (no bundled node.exe anywhere — the Electron binary IS the runtime, node v24 inside), script = `resources/glm/zcode.cjs`, headless = `-p <prompt> --mode plan --no-color`. WITHOUT `ZCODE_BUILTIN_PROVIDER_CONFIG_FILE` pointing at the newest `<home>/.zcode/v2/runtime/provider/windows-x86_64/<ver>/endpoint-<hash>/zcode-builtin.json` the CLI aborts before inference with a Chinese "cannot locate" error. `ZCODE_PERSONAL_PROVIDER_CONFIG_FILE` overrides the personal provider config (schema needs providerConfigRules+modelConfigRules+providerOrder, strict).
- **zcode model selection is NOT scriptable** — `defaultModelSelection` in the personal config is ignored by the headless path, `/model` as a `-p` prompt is treated as prompt text, there is no `--model` flag. Selection lives in TUI/session state. Consequence: zcode-as-mentor only works if the user configured a working model in zcode itself; opaline must not try to repair it. z.ai's DIRECT path is an API key from https://z.ai/manage-apikey (anthropic-messages at `https://api.z.ai/api/anthropic`, models GLM-5.4/5.3/5.3-Flash per the builtin config) — the OAuth tokens in `~/.zcode/v2/credentials.json` are `enc:v2:os:` encrypted and off-limits.
- **Verified headless shapes on this machine**: qwen = positional trailing prompt (one-shot), opencode = `run <message>` (both npm .cmd shims needing cmd /c), claude = `-p` stdin. `.cmd` can't echo stdin except via `findstr "^"` — the test trick.
- **The CLI-mentor catalog (researched against vendor docs 2026-12; surfaces drift, `--help` is the authority)**: claude `-p`+stdin · codex `exec` (read-only sandbox default) · opencode `run` · qwen positional · gemini `-p` · cursor-agent `-p` (print denies writes without --force — structurally safe) · copilot `-s -p` · auggie `--print` · droid `exec` (read-only BY DEFAULT — safest mentor) · kiro-cli/q `chat --no-interactive` (Amazon: Q CLI became Kiro CLI nov-2025, same bedrock-backed managed models) · grok `-p` (xAI official, docs.grok.com) · kimi `--quiet -p` (print auto-approves ALL tools — advisory preamble is the only barrier) · kilo `run --auto` · goose `run --no-session -t` · aider `--message … --yes-always --no-auto-commits --no-stream --no-pretty` (yes-always mandatory or it stalls) · crush `run` · devin `-p` + `--respect-workspace-trust false` (print mode fails untrusted dirs otherwise).
- **No headless CLI exists (do not offer)**: ChatGPT desktop, Antigravity (Google's IDE), Windsurf, Trae, Cline/Roo (VS Code extensions). Their users reach the same models through provider API keys instead.
- **cmd.exe newline trap (test-locked)**: a multiline brief passed as an argument through any .cmd shim TRUNCATES at the first newline — cmd treats LF as a command separator even inside quotes, and the tail executes as shell. Argument-passed briefs are flattened to one line; stdin carries bytes verbatim. cmd's 8191-char ceiling caps long briefs as one honest spawn error.
- **CLI mentors have no system-prompt surface** — the advisory contract ("answer, don't act") prepends the brief itself (CLI_ADVISORY_PREAMBLE). Thin but the only barrier for auto-approving print modes.
- **`OPALINE_DEBUG_PROMPT` existed only in `run_headless_impl`, not `run()`** — a grep for injection evidence in the `run` path was silently meaningless until the dump was mirrored. When a probe shows nothing, first prove the probe fires at all.
- The meter's error-streak nudge (3 consecutive tool errors) is the measurable stuck-signal; it advertises consult_mentor only when the tool rides the toolset — regression lock in `tests/mentor.rs`.

## Hooks operational facts

- **Hook files**: `%APPDATA%/opaline/hooks.json` (user) + `<workspace>/.opaline/hooks.json` (project, committable). Keys: `pre-tool` / `post-tool` / `turn-complete`, entries `{matches: <tool-name regex>, command: <shell>}`. Payload is one JSON doc on stdin — never parse flags.
- **pre-tool exit 2 blocks; stderr IS the denial reason the model reads** — automation that can't explain itself can't change behavior. Any other failure shape (nonzero, timeout at 10s, missing shell) is a broken hook, not a blocked action: allow and continue.
- **cmd.exe redirect targets must go UNQUOTED** — `echo x > "path"` fails with a volume-label syntax error regardless of slash direction, verified against raw cmd.exe. Bash-layer repros of this lie (the mangling changes what cmd receives); verify shell behavior by spawning the exact target shell.
- **cmd.exe /c mangles inline quotes beyond repair** — `findstr /c:"verified" file` works interactively but exits 1 through cmd.exe /c in every tested form (plain, /s, outer-wrapped). Do NOT fight it: gates and non-trivial hooks belong in SCRIPT FILES (`python gate.py`, `gate.cmd`) referenced by a quoteless command — this is the documented pattern, verified end-to-end. An unsatisfiable inline-quoting gate is worse than no gate: it injects forever until the leash (which exists exactly for gate↔agent disagreement).
- **Quality pipeline (`inject: true` on turn-complete)**: nonzero exit injects the output back as a fix-me turn — the loop closure hooks alone lack. Leash: 2 consecutive injections without human input, then an error event instead of a third round. Inject hooks run ONLY through the injections path — wiring them through fire() too would double-fire every gate per turn.

- Writes to `.opaline/hooks.json` are destructive-classified in the write/edit tools — hooks are executable policy, and an agent that rewrites them escapes the user's automation contract.
- Hermetic tests: `HookSet::absorb` is public so tests never inherit the host's real user-level hooks.

## Unicode + panic hard-won lessons

- **`String::truncate`/`str` byte-indexing panics mid-character — Cyrillic sessions make this deterministic, not rare.** The compaction tombstone truncating at byte 2048 panicked on a tokio worker, the driver task died SILENTLY (nobody awaits the JoinHandle), and the session bricked with zombie 'running' turns while the GUI showed nothing. Correct idiom: `floor_char_boundary` or the walk-back loop in `opaline-tools::framework::cap_output`. Any byte cap on user/model text must be boundary-checked, and the regression test must use multibyte fixtures — ASCII test data is exactly what lets this class ship.
- Zombie 'running' turns are corpses by definition when a driver (re)starts — `interrupt_stale_turns` sweeps them at drive start; never trust the status column across process boundaries.
- **Supervision is three layers, each born of the cascade shape**: (1) `catch_unwind` at the turn boundary — a panicking tool/turn ends THAT turn as error, loudly, and the driver continues; (2) the supervisor loop in `run()` restarts a driver that panics outside the turn boundary — clean because drive() begins by reloading state from the store, so initialization IS recovery (the receiver is owned by the supervisor and lent per attempt, or a dead driver takes the input channel with it); (3) `Store::lock()` recovers from poisoning — sqlite connections carry no Rust-side invariants unwinding can tear, and a poisoned lock converts one panic into total death of every survivor. Tests: `opaline-core/tests/panic_supervision.rs`.
- **Panic records ride as user-role bracketed notes** (`[opaline runtime — not the user]`) — `Role::System` mid-transcript is DROPPED by the Anthropic and Gemini wire adapters, so a system-role record is invisible on those providers: the same silence bug one layer up. After a panic the in-memory history is never trusted — rebuild from the store.
- `panic = "abort"` would void the entire supervision design — never set it in workspace profiles.

## Studios (design/game) operational facts

- **axum serves chunked transfer-encoding** — naive `split("

")` response parsing in tests fails because chunk frames interleave with the body. The preview tests carry an honest HTTP/1.1 parser handling both content-length and chunked framings; never reintroduce naive splitting.
- **obscura's `browser_click` is selector/ref-addressed — canvas games need coordinate truth.** `McpBrowserDriver::click` dispatches the honest event sequence (pointerdown/mousedown/pointerup/mouseup/click) at the coordinates through `elementFromPoint` — a canvas only ever sees coordinates, so faithful synthesis IS the real input.
- **The playtest harness caught a real game bug on first contact**: meteor-shower's start state machine required phase 'loading' but input arrives at phase 'ready' — the game could never start, and `input-response` failed exactly as designed. A probe suite that never catches anything is decorative; treat first failures as the harness working, not misbehaving.
- **Palette-only skins are legal** — a skin without an assets dir is a palette/param override, not a broken one. Validators that demand asset directories per skin make the cheapest reskin class impossible.
- **logic.js simulation runs on boa_engine (pure-Rust JS, rustc >=1.91)** — deterministic `init`/`step` headlessly, no browser. Input injection is a single honest rewrite pass — clever multi-pass rewriting was simplified away after it rewrote its own output.
- Small-model live pipelines are stochastic: an agent can finish in 68s having written NOTHING. Live pipeline tests must dump the transcript on failure — debugging blind is token waste.

## Video studio (ffmpeg) operational facts

- **ffmpeg/ffprobe are external binaries** — same discipline as obscura/cqs. Resolution: `OPALINE_FFMPEG`/`OPALINE_FFPROBE` env → `%APPDATA%/opaline/bin` → PATH probe. `opaline ffmpeg-install` pulls the gyan.dev release-essentials zip (~110MB, Windows-only path; other platforms install manually + env var).
- **The timeline is a COMPILER, ffmpeg the backend** — filter_complex graphs, multi-pass with mezzanine when needed. Never link libav*.
- **ffmpeg filtergraph escaping is multi-level and verified, not guessed**: single quotes around an expression protect its commas from graph splitting; backslash-escaped commas inside quotes ALSO work (both forms proven against the real binary). But NEVER trust `-ss` seeking in measurement probes: input-seeking resets t=0 — automation curves re-evaluate identically in every window. Measure automation on RENDERED output files.
- **Keyframe semantics (adopted from libopenshot, original implementation)**: X=frame number CLIP-LOCAL (frame 0 = first frame the clip plays — moving a clip never distorts its motion), interpolation mode lives on the RIGHT point, bezier handles normalized in span fractions measured from the left endpoint (defaults yield ease-in-out), x(t) inversion by binary subdivision. Our deviation: 64-iteration cap then linear fallback — their `while(true)` can hang on pathological handles.
- **Time model is integer frames + rational fps** — the libopenshot float-seconds design smell fixed by construction. Seconds exist only at authoring/backend boundaries.
- **Layer-0 exact geometry**: hard cuts abut or gap (gaps auto-fill with background plates — the spine must be contiguous for concat/xfade compilation); crossfade overlap must EQUAL the transition duration (the overlap IS the transition). Validated with enumerable errors, compiler refuses invalid input regardless.
- **Volume automation baking**: adaptive knots — linear spans collapse to endpoints, bezier subdivide 8x, 64-knot safety valve resamples uniformly. volume='expr':eval=frame, clip-local t. Verified: rendered envelope matches authored curve within windows.
- **Overlay inputs need PTS shift** (`setpts=PTS+start/TB`) or a video overlay has already played through its opening when its window opens. Color-plate tests can't catch this — same pixels every frame; pin the graph shape.
- Synthetic fixtures are the perfect answer keys: generated colors make frame content exact assertions, testsrc2 is the motion fixture, sine the audio fixture. Render tests run in ~0.3s total at 64x64/8fps — tiny canvases lose no verdict power.

## Update checking operational facts

- **The public upstream is `taras-bel/opaline` on GitHub** — the desktop stamps each build with its git sha (build.rs) and compares against `main` once per app start through the unauthenticated compare API. The rule that survives every status string: `ahead_by` counts what upstream added — diverged dev builds still learn the news.
- **Config escape hatch**: `update_check: false` in `~/.opaline/config.json` — a startup network call is a choice, not a default silently imposed.
- **bash eats backticks inside double-quoted python -c strings** — command substitution fires before python sees the text; markdown with backticks goes through the edit tool or single-quoted heredocs only. This section's first version was written corrupted exactly that way.
- **CI runs on GitHub Actions** (windows/macos/ubuntu) — live-inference tests skip there by design; CI proves compilation and offline logic only.
- **Exe-relative content resolution is not a contract** — cargo places test binaries in `deps/` on Windows but `build/<pkg>/<hash>/out/` on linux CI, two levels deeper; the six-level walk that "worked" on the dev machine exhausted itself one directory short. Compile-time `env!("CARGO_MANIFEST_DIR")` is exact for repo checkouts; exe-walking is the packaging fallback only. First CI run ever caught design systems being invisible on linux.
- **rust-cache writes NOTHING when the job fails** (`CACHE_ON_FAILURE: false` by default) — and dependency compilation is exactly the part that succeeds even when tests fail. `cache-on-failure: true` or every burn-down iteration pays a cold ten-minute build.
- **`cargo test --workspace` aborts remaining targets at the first failing one** — use `--no-fail-fast` in CI or every iteration reveals exactly one failure.
- **Machine-assumption tests must skip where the premise is false** — "an editor exists on this machine" is true on the dev box, false on bare CI. Same discipline as live-inference tests: the skip is honest when the environment genuinely lacks the premise.
- **Snapshot pinning is per-platform and opt-in by directory** — cpui-test namespaces references under tests/snapshots/<os>/ because glyph fallback runs to machine fonts (Inter covers Cyrillic, GeistMono does NOT — mono Cyrillic is machine-dependent). A platform without a blessed directory skips honestly; inside an existing directory a missing reference still fails.
- **Path-absoluteness is a dialect question, not a host question** — a guard judging `C:/abs` by the unix definition (or `/etc` by the windows one) passes on the host OS and fails the cross matrix. Project traversal guards and container mount-risk classification judge BOTH dialects on every platform; ubuntu+mac CI caught three instances the windows-only dev loop never could.
- **CI runners carry MORE than bare metal, not less** — windows runners ship docker in windows-containers mode (alpine cannot pull: no windows/amd64 manifest) and ffmpeg in PATH. `docker version` answering does not mean linux containers run — probe `docker info` OSType. And any UI state live-resolved during render (ffmpeg presence) makes snapshots machine-dependent: inject it into state so tests pin hermetically.
- **`gh run rerun <id> --failed`** re-runs only failed/cancelled jobs on the SAME commit — a runner-queue cancellation is not a code failure; don't pay a full matrix cycle for it.

## Conventions

- Module-level doc comments (`//!`) explain the why; compact Rust, edition 2024, resolver 3.
- Tool outputs are capped (read 16KB, search/shell 8KB) with spillover into the evidence index — this is a hard invariant of the context discipline, not a tunable.
- The destructive-command classifier (`opaline-tools::shell::classify_command`) must stay conservative: when in doubt, classify higher.
- rusqlite `Connection` is not `Sync`: storage access goes through `Arc<Mutex<Connection>>` and locks are never held across `.await`.
- File writes on Windows: Python scripts must use `open(..., encoding='utf-8', newline='\n')` — the default cp1252 corrupts Unicode punctuation. Prefer the edit tool over nested heredocs for Rust code with escape sequences.

## Freehand adoption (transcript self-editing) operational facts

- **The meter rides every iteration** — one bracketed `[opaline meter]` user-role line: iteration, context pressure (last-call input tokens vs window), cumulative turn tokens, elapsed minutes. The Freehand lesson: the model cannot manage what it cannot see. Cost is omitted deliberately — local inference is free and an invented number is worse than none.
- **cap_output middle-truncates** (60/40 head/tail, both cuts on `floor_char_boundary`-equivalent manual boundary walks): beginnings carry structure, ENDINGS carry conclusions — the actionable compiler error is usually the last one. Head-only truncation threw the conclusion away exactly when output was large. Regression lock: `opaline-tools/tests/cap_output.rs` including the Cyrillic hostile-cap sweep.
- **Transcript self-editing is the crown, and it is OPT-IN** (`with_transcript_editing`, `--profile freehand` in the CLI): `.opaline/transcript-<session>.json` is written pre-call every iteration, the model rewrites it with ordinary tools, adoption happens before the next completion with sha256 change detection, structural validation (tool call/result pairing both ways — a wire-level 400 caught in-process), tail preservation (the edit command's own result survives), and API-rejection revert to last_good. Freehand's own measurement: frontier models gain from this freedom, weaker models do WORSE — default off is their finding, not our caution.
- **The write position is pre-call, after adoption — NEVER at iteration end**: the model's edit happens DURING tool execution inside the iteration; a write at iteration end overwrites it before adoption can ever see it. This was the natural first mistake and it is pinned in a comment at the write site.
- **The store is the append-only audit, the projection file is the working context**: edits never rewrite sqlite; on driver restart a valid projection file seeds history instead of the store rebuild. Corrupt file → store wins, nothing lost.
- **The teaching passage is machinery-injected in `drive()`** with the session-specific path — the provenance lesson: an agent cannot observe its own transcript path from inside the conversation.
- `--profile freehand` = shell-only toolset + ~100-word mechanism-only prompt + transcript editing — it exists for honest A/B measurement of the freedom thesis. The control plane (permissions, sandbox, evidence) stays: that is safety machinery, not scaffolding. **A/B measurement is parked until the GPU frees** — the measure-then-adopt discipline applies to ourselves.
- Verified without models: 9/9 transcript_edit tests including the live-loop integration (mid-turn edit reaches the wire with the cut honored and the tail preserved) in 0.07s.

## NOCA adoption operational facts

- **uncertain_call_id — их лучшая идея безопасности, перенята**: a mutating (Write/Destructive) tool call interrupted mid-execution gets the annotation "MAY OR MAY NOT have taken effect — verify the actual state before acting on either belief" appended to its result. The uncertainty window is measured honestly: flag clear before the call, set after — the interrupt landed inside execution. False positives cost a verification read; false negatives cost the model assuming undone what is done — the asymmetry is the point.
- **Orphaned batch calls get honest results, never silence**: when interruption hits mid-batch, the never-started calls receive "[opaline] this call was never executed" error results instead of being dropped. Two independent reasons: an assistant tool-call without its result is a wire-level 400 on the NEXT completion on strict providers, and a model reading its transcript cannot tell never-ran from ran. Regression lock: `opaline-core/tests/uncertain_calls.rs` — deterministic two-call batch, interrupt fired into the in-flight window.
- **Auto-compaction is now gated (`with_auto_compact`) and OFF in the freehand profile**: editable history INSTEAD of forced compaction is the freedom thesis; a harness rewriting the transcript under a model curating it itself is two gardeners fighting one plot. Standard profile compacts as before.
- **Not adopted, with reasons recorded**: planner/assessor typed-output loops (NOCA's plan/execute architecture — opaline's review panel already has the evidence-gate in the same spirit, a full plan loop fits no current surface); replacement-plan validation (same); resource-conflict scheduling for parallel steps (requires resource declarations opaline tasks don't carry — parked until subagent contention actually bites); approval binding to exact call_id+args (opaline's per-call permission cards already show exact args; blanket tool approval is a deliberate harness-wide UX choice, not a gap).

## GUI redesign + performance operational facts (2026-12-21)

- **Layout**: sidebar (workspaces → threads nested, status as colored dots via `widgets::dot_bitmap` inside native `sidebar_item`s) · top bar (title, workspace/branch, ship action, editor, ⋯ menu, inspector toggle) · conversation at 760px reading width · inspector right (git/ship, run scripts + terminal, context). Views live in `shell.rs` and only record `Intents`; `app.rs::ui` applies them after declarations. Tokens in `theme.rs` (dark + light, `tokens(ui)`), shared pieces in `widgets.rs`.
- **Responsive rules**: inspector auto-closes below 1240px, sidebar folds to a rail at ≤900px, explicit toggles (Ctrl+I / Ctrl+B) win. Composer controls sit in a wrapping `flow` with fixed select widths and the send/stop cluster OUTSIDE it — a long model id (`huggingface.co/...:Q4_K_M`) used to push Send off the card. `widths_never_push_actions_offscreen` locks this at 6 widths with hostile data.
- **cpui gotchas (each cost a debugging round)**: `line_height()` takes PIXELS, not a multiplier — `line_height(1.5)` collapses text to 1.5px and the container loses its padding; `.overflow_hidden()` on a container made it render NOTHING (0.4.0); `icon_only()` buttons debug-assert a tooltip; dialogs are fixed at ~512px (`DIALOG_WIDTH`) — design for it.
- **Performance**: the "5 fps" was (1) unoptimized cpui in debug builds — `[profile.dev.package."*"] opt-level = 3` in the workspace Cargo.toml fixes debug builds for good; (2) the transcript rebuilt every message every frame — it is now a virtual `ui.list(..).estimated_row_height(..).stick_to_end()`, only visible rows are built; (3) markdown re-parsed per frame — `markdown::parse_cached` keys by content hash; (4) run-script sweep (process probes + output copies) ran per frame — throttled to 10/s. Measured on a 120-item session (`perf_frame_budget`, `--ignored --nocapture`): debug 38 ms → 2.2 ms scroll frames; release 4 ms → 1.1 ms (~900 fps); live release window 0.68 ms avg.
- `OPALINE_FPS=1` shows frame timing in the top bar — the honest number for this machine and build.
- **Window runaway height**: on Windows the window was observed coming back from SetWindowPos 65535px tall (system clamp) — the composer then sits below the screen. Not reproduced with a bare cpui app; root cause unresolved. `app.rs` guards: a window larger than its monitor's work area is fitted back to 90%.
- Live screenshots of the real window for verification: PowerShell `CopyFromScreen` on the window rect (scripts in %TEMP%: shot.ps1 / wheel_shot.ps1). Don't drive the window while the user is using it.
