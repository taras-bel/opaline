# Subscription Intelligence — design

2026-12-23 · status: awaiting approval

## Intent and why

Users already pay for AI coding subscriptions — z.ai/GLM, ChatGPT, GitHub
Copilot, Google AI Ultra, Claude Pro/Max, and a dozen CLI harnesses installed
on their machines (zcode, claude, codex, opencode, qwen, gemini, kimi…).
Today opaline can only spend that money through the narrowest possible
surface: CLI harnesses as one-shot *mentors* answering consultation briefs.
Everything else requires a separate API key with separate billing.

The user wants subscription intelligence to be first-class in opaline:
models selectable for real coding work, not only mentorship. The honest
reality (verified against vendor documentation and the opencode-upstream
reference implementation) is that this goal decomposes into three different
mechanisms, because subscriptions come in three different shapes:

1. **Subscriptions with a sanctioned API surface** — z.ai GLM Coding Plan
   (official API key + OpenAI/Anthropic-compatible endpoints, explicitly
   documented for third-party tools), ChatGPT (official OAuth token-sharing
   scope `chatgpt.tokens.use.direct`), GitHub Copilot (device-flow OAuth,
   implemented by every major open agent), Google AI Ultra (official
   "connect to other apps" program). These can be **real providers** in
   opaline's model picker — full agent loop, streaming, native tool calling.
2. **Subscriptions locked inside a CLI harness** (claude pro/max is the
   strict case) — no completion surface exists outside the vendor's own
   agent. These can never drive opaline's loop. But the harness itself is a
   strong coding agent: it can receive **delegated tasks** and do real work
   in a workspace with its own tools.
3. **Everything already detected as a CLI mentor** (17 harnesses +
   zcode fixed-location) — one-shot consultation, already shipped.

This project builds the full system (the user picked approach 3 of 3):
subscription providers, the mentor-as-chief topology, and harness delegation.

## Goals

- **G1 — Subscription providers.** z.ai, ChatGPT, Copilot, and Google AI
  Ultra subscriptions usable as ordinary providers in the model picker:
  listed models, streaming, tool calling, effort control — indistinguishable
  in use from an API-key provider. z.ai first (the user already pays for it
  and it needs only an API key, no OAuth machinery).
- **G2 — Director mode (mentor-as-chief).** The user's original mentor
  vision: the strong model receives the user's request, plans, delegates
  steps to the executor model, judges results, re-plans, and declares
  completion. The inverse of the shipped mentor-by-invocation topology,
  which stays untouched — both modes have legitimate economics.
- **G3 — Contractor delegation.** Tasks delegable to installed CLI
  harnesses (claude, codex, zcode, …) which execute with their own agent
  loops inside an isolated git worktree; opaline owns integration review.
- **G4 — Discovery.** At install time and in settings: detect installed
  harnesses, report which subscription surfaces they unlock, and make
  each one a one-click (or one-key-paste) setup.

## Non-goals

- **Extracting or reusing harness credential stores.** zcode's OAuth tokens
  are `enc:v2:os:` encrypted and off-limits (AGENTS.md); claude's tokens are
  ToS-locked to Claude products. We use only sanctioned surfaces: official
  OAuth programs, vendor-documented API keys, and the harness CLIs
  themselves as executors.
- **MCP config inheritance** (mounting servers configured in other tools'
  configs) — independently valuable, deliberately parked. It is a
  self-contained follow-up project.
- **MCP-server-mode harnesses** (`codex mcp-server`, `claude mcp serve`) —
  experimental vendor surfaces; delegation through plain headless CLI
  covers the same ground today. Revisit if they stabilize.
- **ReAct-shimming harnesses into the loop** (feeding opaline transcripts
  through print modes to fake completions) — fragile by construction,
  fights the harness's own system prompt and tool use. Explicitly rejected.

## Anti-goals

- A harness silently writing to the user's real workspace is a failure
  even if the code is correct — contractor work is reviewable or it does
  not ship.
- A provider integration that dies silently when the subscription lapses —
  auth failures must surface as honest, actionable errors.
- Per-harness special cases multiplying in the runtime — one contractor
  protocol, per-harness only invocation parameters.

## Constraints

- Verification rules of the repo apply: no mocks for behavioral
  verification; `cargo test -p` green per crate touched; real inference
  via DMR/local for executor paths. OAuth flows are verified against the
  vendors' real endpoints with the user's own accounts — interactively,
  once, by the user, never automated.
- Subscription rate limits are real (weekly/hourly quotas). Director mode
  must treat the director's quota as the scarce resource: re-briefing is
  cheap in money but not in quota.
- Windows-first: OAuth loopback listeners, path detection, and cmd.exe
  quoting traps (AGENTS.md) all apply.
- opencode-upstream is read-only reference — ideas and wire shapes only,
  no copied code.

## Approaches considered

1. **API providers only** — smallest; leaves claude/codex as mentors
   forever. Rejected: does not cover the user's "from all installed
   clients".
2. **API providers + director mode** — no harness delegation. Rejected:
   same gap.
3. **All three mechanisms** — chosen by the user. Phased so each phase
   ships standalone value.

## The design

### Phase 1 — z.ai subscription provider + discovery skeleton

**Provider preset.** `opaline providers add zai` (name bikesheddable) — a
built-in preset: kind `anthropic` (their anthropic-messages endpoint is
the better-documented wire; OpenAI-compatible `coding/paas/v4` as an
alternative preset variant), base URL `https://api.z.ai/api/anthropic`,
the user pastes the API key from z.ai/manage-apikey once. Models fetched
from the endpoint; GLM-5.4/5.3 family per the vendor's published catalog.
This is *almost* configuration sugar over the existing registry — one
registry defect must be fixed first (found in builder review):
`registry::build` currently **ignores `base_url` for the anthropic kind**
(`Anthropic::new` hardcodes api.anthropic.com; `with_base_url` exists but
is never wired). Phase 1 includes that one-line fix plus a regression
test — without it the preset silently talks to the wrong vendor.

**Detection core.** A new `opaline-core::subscriptions` module: scans for
installed harnesses (reusing the mentor detection table), and for each
reports the union of surfaces it unlocks: `mentor` (already), `contractor`
(phase 3), `provider-preset` (zcode → z.ai hint). Data-only, pure
functions, unit-tested with fixture PATHs.

**Harness model selection** (added on user review — closes a real gap in
the shipped mentor feature too). Today a CLI mentor is one opaque blob:
"zcode (cli)" with no model choice at all. Reality is per-harness, and
the detection table must carry it:

- *Scriptable selection* — most harnesses expose it: claude/codex/gemini/
  opencode/aider carry `--model`-family flags, goose rides `GOOSE_MODEL`
  env (CliMentor already has an env surface). The table gains, per
  harness: the selection mechanism (flag shape or env var) plus a curated
  model catalog (claude: sonnet/opus/haiku ids; codex: gpt-5.x line; …).
  Catalogs drift like every vendor surface — same maintenance discipline
  as the invocation table, `--help` and vendor docs are the authority.
- *Not scriptable* — zcode is the documented exception (AGENTS.md:169,
  reverse-engineered: no flag, config key ignored headless, `/model` is
  eaten as prompt text). zcode rides whatever the user configured in its
  own TUI; opaline does not try to repair it. For GLM model *choice* the
  honest answer is the z.ai API provider — the two mechanisms cover for
  each other exactly here.

Configuration consequence: `MentorSelection::Cli { cli }` and the
director/contractor selections gain `model: Option<String>`; the pickers
render `claude/opus ·cli` style entries. Absent model = the harness's own
default, no emulation. This lands in phase 1 because the detection table
is its home, and it pays off immediately in the already-shipped mentor
picker before director mode even exists.

**Settings UI section "Подписки".** One row per detected harness with its
unlocked surfaces and the single next action: "введите API-ключ z.ai" →
writes the provider entry. Installer prints the same summary at the end of
setup ("found: zcode → your GLM plan can be a provider: run `opaline
providers add zai`"). No installer-time interactive auth — installers
should not open browsers.

### Phase 2 — Director mode (mentor-as-chief)

**Topology.** Opaline owns the meta-loop; the director is stateless-advisory
per step. A session in director mode runs:

```
user goal → director brief (goal + state digest + budget report)
          → director verdict (structured, see below)
          → executor delegated runs (ordinary opaline runtime, any model)
          → results appended to state digest → next director brief
          → … until verdict = done | budget exhausted | user interrupt
```

**The verdict protocol.** The director answers with one JSON document in
its text output: `{verdict: plan|delegate|verify|ask_user|done|fail,
tasks: [{id, instruction, context, target?}], notes}`. `target` is
optional: absent or `executor` means the session's executor model;
`contractor:<harness-id>` delegates the task to an installed harness
through the phase-3 machinery — the three mechanisms compose explicitly,
never by string-matching inside instructions. When the director rides a
provider with native tool calling, the verdict is a real tool call
(`director_verdict`); CLI directors get the JSON-in-text contract with one
automatic repair retry ("your output was not valid JSON: …"). Strict
schema validation; garbage is a director error, surfaced honestly, never
silently re-parsed.

**CLI director execution environment** (builder-review answer). A director
needs repository context to plan well, so CLI directors run with cwd =
the session workspace — but under two containment layers, because print
modes of several harnesses auto-approve tools and the advisory preamble
alone is a thin barrier:

1. *Read-only invocation where the harness has one* — the same trick the
   mentor table already uses (`zcode --mode plan`; per-harness research
   against `--help` fills in the rest: claude's permission modes, codex's
   read-only sandbox default). Read-only director flags are per-harness
   invocation parameters in the detection table.
2. *Mutation watchdog as the backstop* — `git status` snapshot before
   and after every director consult; unexpected mutations surface as a
   loud transcript event naming the files, never silently absorbed.
   Detection is honest where prevention is impossible.

**Executor dispatch** reuses `run_delegated` — each task is a delegated
run in the same workspace with the session's executor model selection
(typically free local inference — that is the economic point). Parallel
independent tasks ride the existing subagent parallelism where the
director marks them independent.

**State digest** is model-authorship-free by construction: opaline
assembles it (task list, per-task status, last outputs trimmed,
permission-denial notes). Budget reporting is first-class: the brief
states how many director consults remain, so a quota-aware director
front-loads planning.

**The budget** (builder-review answer) is a configured consult cap, not
vendor-quota introspection — CLI harnesses expose no programmatic quota
surface, so none is promised. `config.director.max_consults`, default 12
per session. Exhaustion does not hard-stop the session: it pauses and
asks the user — extend the cap / continue executor-solo / stop — because
the user is the only legitimate source of quota decisions.

**Configuration:** `config.director` mirroring `config.mentor` (Off /
Provider / Cli) plus an executor selection. Session-level override in the
composer next to the mentor picker. CLI: `opaline run --director
cli:claude --executor local:gemma4`.

**What this is not:** not a replacement for mentor-by-invocation (cheap
consulting stays), not autonomous-free-running — the user steers and
interrupts through the same control channel as any session.

### Phase 3 — Contractor delegation

**The contractor protocol.** A contractor is an installed harness invoked
in execute mode (not advisory): `claude -p <task>` without the advisory
preamble and without `--mode plan`, `codex exec` in its sandbox,
zcode headless, etc. — per-harness invocation parameters extending the
detection table (execute-args alongside the existing mentor-args). The
harness runs its own agent loop with its own tools. Opaline never sees
the intermediate steps — the contract is the outcome.

**Worktree isolation (the core safety design).** Every contractor task
runs in a dedicated git worktree on a task branch — and this is a **fleet
workspace**, reusing the existing lifecycle machinery
(`opaline-fleet`'s `worktree_add`/archive/restore), not an ad-hoc clone
of it in core. Contractor tasks are thereby lifecycle-tracked, restorable,
and visible in the fleet UI for free — which is what makes direct user
invocation there a surface that exists rather than a promise. The harness
writes whatever it writes — inside the worktree. On completion opaline
presents the diff: user review in the review panel (existing machinery),
then merge/cherry-pick/discard. Merge target: the branch the worktree was
cut from — for a task delegated from a session, that session's branch
(fleet worktrees nest fine: git worktrees are orthogonal per-branch by
construction). This converts "the harness bypasses opaline's permissions"
from an uncontrolled risk into a controlled integration decision — the
user's acceptance of approach 3 is honored, and the blast radius is
structurally bounded. Non-git workspaces: contractor delegation refuses
honestly (the isolation *is* the feature).

**Observability, phase 1:** captured stdout/stderr, duration, exit
status, the diff itself — that last one is the real transparency.
Stream-json tailing (claude `--output-format stream-json`) for live
progress in the UI is a marked fast-follow, not phase 1.

**Surface:** a `contractor` tool in the agent's toolset ("delegate this
self-contained task to an external agent; you get back its report and a
diff summary") plus direct user invocation in the fleet UI. The director
of phase 2 can name contractors in its tasks — the three mechanisms
compose but none requires the others.

### Phase 4 — OAuth subscription providers

**Credential store.** `~/.opaline/credentials.json` (0600-ish best effort
per platform), separate from config.json: OAuth token sets
`{access, refresh, expires_at, obtained_at}` keyed by provider. Providers
reference credentials by key, never embed them. Refresh-on-expiry in the
provider wrapper; a refresh failure surfaces as an auth error naming the
re-login command.

**Sign-in flows.** `opaline auth login <chatgpt|copilot|google-ai>`:
- copilot — device flow (display user_code, poll; no listener needed)
- chatgpt / google-ai — loopback listener on 127.0.0.1 with the
  paste-the-code manual fallback; browser opened automatically where
  interactive, URL printed always
- The wire shapes (endpoints, scopes, client ids, dynamic registration
  for chatgpt) follow the vendor-documented surfaces as implemented in
  the opencode-upstream reference — read for ideas, reimplemented in Rust
  against vendor docs.

**Provider construction — honestly sized** (expanded after builder
review). The OAuth integrations do *not* all reduce to existing wires;
phase 4 explicitly includes:

- **A Responses-wire provider implementation** — ChatGPT's sanctioned
  surface is the Codex-style `/responses` API at api.openai.com with
  mandatory session-affinity headers (`session-id`, `thread-id`,
  `x-client-request-id`) and zstd encoding, not `chat/completions`. This
  is a new provider implementation in opaline-providers, the first
  non-chat-completions OpenAI wire in the tree.
- **A header-injection mechanism in the provider layer** — Copilot
  requires vendor headers (`Editor-Version`, `Copilot-Integration-Id`);
  the `Provider` trait today has no per-request custom-header surface.
  One mechanism, both consumers.
- **Copilot's two-layer token shape** — the GitHub OAuth device token
  exchanges into short-lived Copilot API tokens; the credential record
  therefore carries per-layer expiry (`{access, refresh, expires_at}` for
  the OAuth layer plus `{api_token, api_expires_at}` for the exchange
  layer). One credential type covering both is part of the design, not
  an improvisation.

Model catalogs from the vendors' own list endpoints where they exist
(copilot has one), curated fallback sets otherwise — the upstream's
`fallbackModels` trick.

**Settings UI:** sign-in buttons with state (signed in as … / expired /
sign in), sign-out. No token material ever rendered.

### Discovery, unified

One detection pass feeds everything: installer summary, settings section,
`opaline subscriptions` CLI report. The output is a table: harness →
surfaces (mentor ✓ / contractor ✓ / provider-via-api-key → action /
provider-via-oauth → action). Presence is the configuration, as with
mentors.

## Phasing and verification gates

1. **Phase 1** — z.ai preset live-verified against the user's real key:
   `opaline ping` + one real `opaline run` task driven by GLM. Detection
   unit-tested; settings/installer snapshot-tested.
2. **Phase 2** — director mode verified end-to-end on DMR-free models as
   executors with a provider director; CLI-director path verified with a
   real installed harness. Scenario: a multi-step task the weak executor
   fails solo but completes under direction.
3. **Phase 3** — contractor on a real harness in a real worktree: task
   completes, diff correct, isolation proven (target workspace untouched),
   review-merge path exercised.
4. **Phase 4** — user-interactive OAuth once per vendor; thereafter
   refresh-path integration tests against recorded wire shapes (refresh
   is deterministic; first login is not automatable — documented as the
   manual gate).

Each phase is independently mergeable; the design does not require
big-bang.

## Decided parts

- Approach 3 (all three mechanisms) — the user's pick.
- Contractor isolation is mandatory, not optional — accepted implicitly
  with approach 3 (harnesses write with their own tools, but inside
  worktrees under opaline's integration control).
- mentor-by-invocation stays as-is; director mode is additive.

## Builder's calls (marked, correctable)

- z.ai preset defaults to the anthropic-messages endpoint — better
  documented for tool-heavy agents; the OpenAI-compatible variant is one
  config line away if wire reality disagrees.
- Verdict protocol is JSON-in-text for CLI directors rather than
  markdown-section parsing — strictness beats leniency for control data.
- Director statelessness per step (no `--continue` session riding) —
  uniform across providers and CLIs, at a quota cost the budget report
  makes visible. Revisitable per-harness after measurement.
- credentials.json separate from config.json — config is syncable/
  shareable in spirit; tokens are not.
- The composer gets a second picker (director) rather than overloading
  the mentor picker — inverse topologies are different modes, not two
  mentors.
- Contractor tasks are fleet workspaces, not ad-hoc worktrees — the
  lifecycle machinery already exists in opaline-fleet; duplicating it in
  core would be the worst of both worlds (settled in builder review).
- CLI directors run in the session workspace under read-only-invocation +
  mutation-watchdog containment, rather than scratch-cwd isolation — a
  blind director plans badly, and the user's approach-3 choice already
  priced in trusting harness intelligence; detection-with-honesty beats
  prevention-that-guts-the-feature (settled in builder review).
- Budget is a configured consult cap (default 12) with
  pause-and-ask exhaustion, never vendor-quota introspection — CLI
  harnesses expose none (settled in builder review).

## Revision (2026-12-23, post-phase-1): the landscape research

Phase 1 shipped. Three research threads then rewrote parts of this map.
Facts below are live-verified or source-cited; they supersede guesses made
earlier in this document.

### What the opencode server probe proved

opencode is not a CLI-agent in the claude/codex sense — it is a
server-first embedding platform (MIT) with a documented HTTP/SSE API,
managed-service discovery (state-dir service.json + Basic auth), and a
generated Rust client. Live on the user's machine with zero credentials:
`opencode serve` answers `/api/model` with 59 free hosted models
(tools-capable). However the anonymous `Bearer public` tier is a demo:
`/chat/completions` against `opencode.ai/inference/openai/v1` returns
`FreeUsageLimitError` almost immediately — not a working-horse surface.
Embedding opencode-as-backend (paths A/C discussed in-session) remains a
valid open fork but is deprioritized: the user's own subscriptions cover
the need, and two engines in one product is a real cost. The full session
brokering (ChatGPT/Copilot OAuth inside opencode) is documented here as
reference implementation, not as a dependency.

### OAuth-per-vendor verdicts (researched against vendor ToS + opencode-upstream sources)

- **ChatGPT Plus/Pro** — the most sanctioned surface that exists:
  user-owned dynamic client registration, scope `chatgpt.tokens.use.direct`,
  tokens hit the official `https://api.openai.com/v1`. Implementable; the
  user holds no subscription — untestable, deferred until testable.
- **GitHub Copilot** — device flow, two-layer token, endpoints are
  OpenAI-shaped (`/chat/completions` and `/responses` per model family).
  Implementable; same testability deferral.
- **Google AI Ultra** — NOT reusable: per-app allowlisted OAuth clients,
  DPoP required, and Google's 2026-12 ToS explicitly forbids using
  Antigravity/gemini OAuth tokens in third-party software. The same ToS
  explicitly PERMITS running the unmodified `agy` CLI over ACP/headless —
  so Google access is delegation-only (agy becomes a harness-table entry
  when installed).
- **xAI / Grok Build** — the one real OAuth build candidate: device-code
  flow against `auth.x.ai`, no client secret, no DPoP, free tier exists,
  third-party reuse already proven in the wild (pi-grok-cli). Queued as
  the first OAuth integration when the user logs in.
- **Kimi Code** — subscription benefit (~$20/mo tier) with an OFFICIAL
  subscriber-minted API key for third-party tools: no OAuth reuse needed,
  key-path only when the user subscribes.
- **Devin** — no completion surface exists anywhere; agent-shaped by
  nature. See phase 5 below — this revision's substance.

### Devin surface (docs.devin.ai, v3 API + MCP)

- Official MCP server `https://mcp.devin.ai/mcp` (streamable HTTP,
  `Authorization: Bearer cog_…`, optional `X-Org-Id`): session create
  (prompt/title/playbook/tags/ACU limit), gather (parallel settle-wait),
  interact (message/sleep/terminate/read), events inspection, playbooks,
  knowledge, schedules, automations, review, code scans, DeepWiki.
- v3 REST mirrors it; `devin_mode` selects normal/fast/lite/ultra/fusion
  (fusion = multi-model routing). Sessions are CLOUD agents: they execute
  in Devin's infrastructure and return PRs/results — a different breed
  from phase-3 local contractors, complementary not competing.
- Devin CLI (standalone, `irm static.devin.ai/cli/setup.ps1`) is a real
  terminal product: positional/`-p` prompts, `--model opus|sonnet|codex|
  swe|fusion`, `--permission-mode` incl. accept-edits/bypass for hands-off
  runs. LOCAL execution — the phase-3 contractor shape powered by the
  user's most-used subscription. Verification pending at build time.

## Phase 5 — Devin cloud delegation (this build)

1. **Streamable-HTTP transport for opaline's MCP client** — the existing
   client speaks stdio NDJSON only. Add the HTTP transport with custom
   headers, bearer auth, and honest failure on auth/transport errors.
   This is ecosystem infrastructure, not a devin-specific cost: every
   remote MCP server in the industry rides this wire.
2. **Devin entry in settings «Подписки»** — guided key minting (deep link
   to Settings → Devin API), key field stored in credentials (never in
   syncable config), optional org id, a connect-probe that lists sessions
   live as proof.
3. **Verification gate** — the user mints one `cog_` key; opaline creates
   one real devin session with a small `max_acu_limit`, watches it via
   events/gather to settled, reports the outcome. End-to-end delegation
   proven, or the phase does not close.
4. Devin-CLI-as-local-contractor folds into phase 3's harness table once
   its headless shape is verified on the installed binary.
