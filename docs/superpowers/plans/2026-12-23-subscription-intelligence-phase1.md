# Subscription Intelligence Phase 1 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use subagent-driven-development or executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** z.ai subscription as a real provider in the model picker, per-model selection for CLI mentors, and the detection/reporting skeleton every later phase builds on.

**Architecture:** Configuration-level work mostly — a registry fix, provider presets over the existing registry, an extension of the mentor detection table carrying per-harness model-selection mechanisms, and a data-only subscriptions module consumed by CLI, settings UI, and installer. No new runtime machinery.

**Tech Stack:** Rust workspace (opaline-core, opaline-providers, opaline-cli, opaline-desktop, installer), clap, serde, cpui snapshot tests.

**Spec:** `docs/SUBSCRIPTION-INTELLIGENCE-design.md` — phase 1 section plus the harness-model-selection section; both travel with this plan.

## Global Constraints

- Repo verification rules: `cargo test -p <crate>` green for every crate touched; no mocks for behavioral verification — unit tests cover pure logic (table integrity, argv construction, config migration), live verification is one manual pass with the user's real z.ai key at the end.
- cmd.exe quoting traps (AGENTS.md): argument-passed text is flattened; stdin carries bytes. Model ids are single tokens — safe as args.
- CLI surfaces drift — `--help` and vendor docs are the authority for catalog values; catalogs are advisory data, never hard requirements.
- Windows-first: `.cmd` shims spawn through `cmd /c` (existing machinery — do not reinvent).
- zcode model selection is NOT scriptable (AGENTS.md:169) — do not attempt repair; its mechanism is `Fixed`.
- Commits: conventional style matching repo history (short lowercase summary lines).

## Review Focus

Inputs and conditions the spec implies but no task test pins — the five most likely to bite:

1. **Vendor drift**: a harness update renames/removes its model flag — detection must still load, mentor works, model entries simply absent. (Test in Task 3: unknown mechanism data never panics table construction.)
2. **Invalid model id typed/selected for a harness** — the CLI exits nonzero and `consult_cli` already returns an honest error string; the regression risk is injection producing malformed argv ordering. (Test in Task 4 pins argv order exactly.)
3. **Old config files** with `Cli { cli: "claude" }` (no model key) must deserialize — serde default, pinned by the Task 4 migration test.
4. **z.ai anthropic-wire reality disagrees with docs** — the openai-compatible preset variant must exist as a one-command fallback; pinned by Task 2's two-preset test.
5. **`opaline subscriptions` on a machine with zero harnesses** — output must be a useful empty report, not blankness; pinned by Task 6's empty-fixture test.

---

### Task 1: Registry honors base_url for the anthropic kind

**Files:**
- Modify: `crates/opaline-providers/src/registry.rs`
- Test: same file's `mod tests`

**Interfaces:**
- Consumes: `Anthropic::new(impl Into<String>)` and `Anthropic::with_base_url(self, impl Into<String>)` — both exist (`anthropic.rs:27,36`).
- Produces: `build(kind, base_url, api_key)` — signature unchanged; behavior fixed so `"anthropic"` with a non-empty `base_url` constructs `Anthropic::new(key).with_base_url(base_url)`. Empty `base_url` keeps the default endpoint.

- [ ] **Step 1: Write the failing test**

In `registry.rs` tests — the struct's fields are crate-visible, so inspect directly:

```rust
#[test]
fn anthropic_kind_honors_custom_base_url() {
    let p = build("anthropic", "https://api.z.ai/api/anthropic", Some("k")).unwrap();
    // downcast is unavailable on dyn Provider — instead verify behavior
    // indirectly: construct the same shape and compare debug output,
    // OR (preferred) assert via the concrete type before wrapping.
}
```

Preferred honest shape: refactor `build` minimally so the anthropic arm constructs the concrete `Anthropic` first; the test asserts on `Anthropic`'s `base_url` field in a unit test placed in `anthropic.rs` for `with_base_url` (if absent) plus a registry test that a custom URL survives construction — exact assertion: `format!("{:?}", ...)` or field access, implementer picks what compiles, but the test MUST fail on the current code.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p opaline-providers anthropic_kind_honors_custom_base_url`
Expected: FAIL (base_url ignored today — hardcoded api.anthropic.com)

- [ ] **Step 3: Fix the anthropic arm of `build`**

One-line logic: non-empty base_url → `.with_base_url(base_url)`; empty → plain `new`. Same treatment is NOT applied to gemini in this task unless the same defect exists there — check `Gemini::new`; if it hardcodes too, same fix, same task, note it in the commit.

- [ ] **Step 4: Run tests**

Run: `cargo test -p opaline-providers`
Expected: all PASS including the pre-existing factory tests

- [ ] **Step 5: Commit**

```bash
git add crates/opaline-providers/src/registry.rs crates/opaline-providers/src/anthropic.rs
git commit -m "fix anthropic provider ignoring configured base_url"
```

---

### Task 2: z.ai provider presets + `opaline providers add` CLI

**Files:**
- Create: `crates/opaline-core/src/subscriptions.rs`
- Modify: `crates/opaline-core/src/lib.rs` (module export)
- Modify: `apps/opaline-cli/src/main.rs`
- Test: `crates/opaline-core/src/subscriptions.rs` `mod tests` for preset data; CLI integration via the existing cli test file if one covers subcommands (check `apps/opaline-cli/tests/`)

**Interfaces:**
- Produces:
  ```rust
  // crates/opaline-core/src/subscriptions.rs
  pub struct ProviderPreset {
      pub id: &'static str,          // "zai" — the provider slug written to config
      pub label: &'static str,       // human label for reports
      pub kind: &'static str,        // registry kind string: "anthropic" / "openai-compatible"
      pub base_url: &'static str,
      pub api_key_hint: &'static str // where the user gets the key, e.g. "https://z.ai/manage-apikey"
  }
  pub fn provider_presets() -> &'static [ProviderPreset]
  pub fn find_preset(id_or_alias: &str) -> Option<&'static ProviderPreset>
  ```
  Two pinned entries:
  - `zai` — kind `anthropic`, base_url `https://api.z.ai/api/anthropic`
  - `zai-openai` — kind `openai-compatible`, base_url `https://api.z.ai/api/coding/paas/v4` (the documented fallback wire; same key)
- Consumes: `opaline_core::config::{OpalineConfig, ProviderEntry, ProviderKind}` — ProviderEntry fields: `id, kind, base_url, api_key, models, enabled`.

- [ ] **Step 1: Failing test — preset data integrity**

```rust
#[test]
fn presets_are_complete_and_findable() {
    let all = provider_presets();
    assert!(all.len() >= 2);
    let zai = find_preset("zai").unwrap();
    assert_eq!(zai.kind, "anthropic");
    assert_eq!(zai.base_url, "https://api.z.ai/api/anthropic");
    let alt = find_preset("zai-openai").unwrap();
    assert_eq!(alt.kind, "openai-compatible");
    assert!(find_preset("nonexistent").is_none());
}
```

- [ ] **Step 2: Run — fails** (`subscriptions` module doesn't exist)

Run: `cargo test -p opaline-core presets_are_complete_and_findable`
Expected: FAIL to compile / not found

- [ ] **Step 3: Implement `subscriptions.rs` with the two presets**

Data-only module for now (detection arrives in Task 6 — same file, later tasks extend).

- [ ] **Step 4: Wire `opaline providers add <preset>` in the CLI**

New clap subcommand `Providers { #[command(subcommand)] action: ProvidersAction }` with `ProvidersAction::Add { preset: String, #[arg(long)] api_key: Option<String> }`. Behavior:
1. `find_preset` — unknown preset is an honest error listing valid ids.
2. API key: `--api-key` flag, else `ZAI_API_KEY`/`{PRESET}_API_KEY` env, else prompt on stdin (`rpassword` if already in tree — check; otherwise plain stdin read_line with an echo warning).
3. Write `ProviderEntry` into `OpalineConfig::load()` (id from preset, kind parsed to `ProviderKind`, base_url, api_key, empty models, enabled) — refuse overwrite of an existing entry with the same id unless `--force`.
4. Fetch models through `opaline_providers::registry::fetch_models` with the key; on success store them into the entry and print them; on failure print the honest error and keep the entry with empty models (user can refetch) — a network failure is not a config failure.
5. `config.save()`.

- [ ] **Step 5: Tests**

Unit level: preset → ProviderEntry mapping correctness (pure fn — extract it). CLI level: `opaline providers add zai --api-key fake` against a temp config (the cli tests already have temp-config harnesses — reuse; the fetch will fail against the real z.ai with a fake key, which exercises exactly the honest-degradation path: entry written, models empty, error printed).

Run: `cargo test -p opaline-core subscriptions` and `cargo test -p opaline-cli`
Expected: PASS

- [ ] **Step 6: Commit**

```bash
git add crates/opaline-core/src/subscriptions.rs crates/opaline-core/src/lib.rs apps/opaline-cli/src/main.rs
git commit -m "z.ai subscription provider presets + opaline providers add"
```

---

### Task 3: Harness model-selection mechanisms in the detection table

**Files:**
- Modify: `crates/opaline-core/src/mentor.rs`
- Test: same file's tests

**Interfaces:**
- Produces:
  ```rust
  pub enum ModelMech {
      /// e.g. Flag("--model") — appended as `--model <id>` before other args
      Flag(&'static str),
      /// e.g. EnvVar("GOOSE_MODEL")
      EnvVar(&'static str),
      /// Not scriptable (zcode — documented) or no known mechanism
      Fixed,
  }
  ```
  `CliMentor` gains `pub model_mech: ModelMech` (must become `Clone`-compatible enum — derive Debug/Clone/PartialEq) and `pub models: Vec<&'static str>` (curated catalog; empty = free-form/none known).
  The `CLI_PATH_CANDIDATES` table migrates from bare tuples to a struct `HarnessSpec { bins, id, args, stdin_prompt, model_mech, models }` — same data plus the two new fields.
- Consumes: existing detection machinery (`detect_cli_mentors_in`).

- [ ] **Step 1: Failing test — table integrity**

```rust
#[test]
fn harness_table_model_mechanisms_are_coherent() {
    // zcode is the documented Fixed case; flag-bearing harnesses
    // name a non-empty flag; claude's catalog contains sonnet+opus.
}
```

Plus `detect` propagates the new fields into `CliMentor` (extend the existing detection fixture test — a PATH fixture with a fake `claude` binary yields a mentor whose `model_mech == Flag("--model")`).

- [ ] **Step 2: Run — fails** (fields don't exist)

- [ ] **Step 3: Migrate the table and populate mechanisms/catalogs**

Per-harness values, verified against `--help` or vendor docs AT IMPLEMENTATION TIME (this is the pinned research step — run each installed binary's `--help`; for absent harnesses use vendor docs and mark entries as unverified in a comment):

- claude: `Flag("--model")`, catalog `["sonnet", "opus", "haiku"]` (documented aliases — stable surface)
- codex: `Flag("--model")` — catalog from `codex --help`/docs
- gemini: `Flag("--model")` — catalog from docs
- opencode: `Flag("--model")` (verify the exact flag spelling — upstream uses `-m provider/model` form; catalog entries then carry the provider prefix)
- goose: `EnvVar("GOOSE_MODEL")` (verify)
- aider: `Flag("--model")` (verify)
- qwen/kimi/copilot/cursor-agent/auggie/droid/kiro/grok/kilo/crush/devin: research each `--help`; unknown → `Fixed` with empty catalog (honest absence beats a guessed flag — a wrong flag is a broken consult)
- zcode: `Fixed` — never scriptable, documented

- [ ] **Step 4: Run tests**

Run: `cargo test -p opaline-core mentor`
Expected: PASS — existing mentor tests plus the new integrity tests

- [ ] **Step 5: Commit**

```bash
git add crates/opaline-core/src/mentor.rs
git commit -m "per-harness model selection mechanisms in the mentor detection table"
```

---

### Task 4: Model-aware mentor selection and invocation injection

**Files:**
- Modify: `crates/opaline-core/src/config.rs` (`MentorSelection`)
- Modify: `crates/opaline-core/src/mentor.rs` (`build_mentor`)
- Test: both files' tests

**Interfaces:**
- Consumes: Task 3's `ModelMech`/`models` on `CliMentor`.
- Produces:
  - `MentorSelection::Cli { cli: String, model: Option<String> }` — `model` is `#[serde(default)]` so old configs load unchanged.
  - ```rust
    /// Pure: what to add to argv and env for this mentor+model.
    /// Fixed mechanism or absent model → both empty.
    pub fn model_injection(cli: &CliMentor, model: Option<&str>)
        -> (Vec<String>, Vec<(String, String)>)
    ```
  - `build_mentor` applies injection once at construction: extra args prepended BEFORE the template args (flags must precede the positional prompt), env merged into `cli.env` — `consult_cli` stays untouched.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn injection_positions_flag_before_template_args() {
    // claude-shaped mentor, model "opus" → argv additions are exactly
    // ["--model", "opus"] and env additions empty
}

#[test]
fn injection_env_mechanism_goes_to_env_not_argv() { /* goose-shaped */ }

#[test]
fn injection_fixed_mechanism_is_a_noop() { /* zcode-shaped, model Some → empty additions */ }

#[test]
fn old_config_without_model_deserializes() {
    // JSON of MentorSelection::Cli { cli } with no model key → loads, model == None
}
```

- [ ] **Step 2: Run — fails**

- [ ] **Step 3: Implement**

Config field + injection fn + `build_mentor` wiring. Check every construction site of `MentorSelection::Cli` (shell.rs picker, config migrations if any) — compilation errors will find them; all get `model: None` except the picker (Task 5).

- [ ] **Step 4: Run tests**

Run: `cargo test -p opaline-core` and `cargo build -p opaline-desktop` (compile-check the picker call sites)
Expected: PASS / clean build

- [ ] **Step 5: Commit**

```bash
git add crates/opaline-core/src/config.rs crates/opaline-core/src/mentor.rs
git commit -m "mentor selection carries a model; injection at construction"
```

---

### Task 5: Per-model entries in the desktop mentor picker

**Files:**
- Modify: `apps/opaline-desktop/src/shell.rs` (picker region ~line 973)
- Test: `apps/opaline-desktop/tests/ui_tests.rs` — snapshot updates

**Interfaces:**
- Consumes: `detect_cli_mentors()` now returning model-bearing mentors; `MentorSelection::Cli { cli, model }`.
- Produces: picker entries — one per catalog model: label `M: claude/opus ·cli` selecting `Cli { cli: "claude", model: Some("opus") }`; catalog-less harnesses keep the single existing entry with `model: None`. When the mentor IS a cli with a catalog, the bare entry disappears (model-less duplicates the default confusingly — the harness default equals choosing no model, so entry "M: claude ·cli" remains ONLY for catalog-less harnesses; implementer note: claude's own default IS one of its catalog models, so a bare entry is ambiguous).

- [ ] **Step 1: Update/extend snapshot fixture**

The ui_tests harness constructs fake `CliMentor` values — extend fixtures with `model_mech`/`models` and add a picker-open snapshot variant. Failing first: snapshot mismatch.

- [ ] **Step 2: Implement picker change** (shell.rs — keys/options construction only, mechanical)

- [ ] **Step 3: Snapshot verification**

Run: `cargo test -p opaline-desktop --test ui_tests`
Expected: mismatches write `.new.png` — INSPECT visually, then `CPUI_UPDATE_SNAPSHOTS=1` per repo discipline.

- [ ] **Step 4: Commit**

```bash
git add apps/opaline-desktop/src/shell.rs apps/opaline-desktop/tests/
git commit -m "per-model entries in the mentor picker"
```

---

### Task 6: Subscriptions detection module + `opaline subscriptions` report

**Files:**
- Modify: `crates/opaline-core/src/subscriptions.rs`
- Modify: `apps/opaline-cli/src/main.rs`
- Test: `subscriptions.rs` tests

**Interfaces:**
- Consumes: `detect_cli_mentors()`; `provider_presets()` (Task 2).
- Produces:
  ```rust
  pub struct HarnessSurfaces {
      pub cli_id: String,            // "zcode"
      pub label: String,
      pub mentor: bool,              // always true for detected harnesses today
      pub contractor: bool,          // phase-3 surface — reported false until then
      pub provider_preset: Option<&'static ProviderPreset>, // zcode → zai
      pub models: Vec<String>,       // catalog from detection
  }
  pub fn detect_subscriptions() -> Vec<HarnessSurfaces>
  pub fn detect_subscriptions_in(path_var: &str) -> Vec<HarnessSurfaces> // testable core
  ```
  The zcode → zai mapping is one explicit match arm with a comment (zcode IS z.ai's harness — owning a zcode install strongly implies a GLM plan).
- CLI: `opaline subscriptions` prints the table — per harness: id, surfaces, catalog models, and the next action for presets (`opaline providers add zai`). Zero harnesses → a useful empty report naming what was looked for (Review Focus #5).

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn zcode_detection_yields_zai_preset_hint() {
    // fixture PATH or direct construction — surfaces carry provider_preset zai
}

#[test]
fn empty_scan_is_empty_not_panicky() {
    assert!(detect_subscriptions_in("").is_empty());
}
```

- [ ] **Step 2: Run — fails**

- [ ] **Step 3: Implement detection + CLI report**

- [ ] **Step 4: Run — `cargo test -p opaline-core subscriptions` + `cargo test -p opaline-cli` PASS; manual `cargo run -p opaline-cli -- subscriptions` on this machine shows zcode + whatever else is installed**

- [ ] **Step 5: Commit**

```bash
git commit -m "subscriptions detection + opaline subscriptions report"
```

---

### Task 7: Settings UI — «Подписки» section

**Files:**
- Modify: `apps/opaline-desktop/src/` — settings dialog file (find it: the providers management UI lives near the settings flow — follow how provider entries are edited today and place the section adjacent)
- Test: ui_tests snapshot

**Interfaces:**
- Consumes: `opaline_core::subscriptions::detect_subscriptions()`.
- Produces: one row per detected harness — label, catalog models summary, and for preset-bearing harnesses an inline action «добавить провайдера z.ai» opening the existing provider-edit flow pre-filled (kind/base_url from preset; user pastes the key — reuse the existing provider editing UI, do NOT build a parallel one).

- [ ] **Step 1: Snapshot fixture failing first** — settings dialog open with the section visible

- [ ] **Step 2: Implement** — data wiring mirrors how the mentor picker lazily caches detection (`get_or_insert_with` pattern, shell.rs:973 precedent)

- [ ] **Step 3: `cargo test -p opaline-desktop --test ui_tests` — inspect `.new.png`, update snapshots**

- [ ] **Step 4: Commit**

```bash
git commit -m "subscriptions section in settings"
```

---

### Task 8: Installer subscription summary

**Files:**
- Modify: `installer/src/install.rs`
- Test: manual headless run (the installer's own verification pattern)

**Interfaces:**
- Consumes: the freshly placed `opaline.exe` in the target bin dir — same honesty-by-construction pattern as the tooling chain (installer already runs `opaline browser-install` etc.).
- Produces: final step after tooling: run `opaline.exe subscriptions`, pipe output into the wizard log + append to README.txt hint. Failure/absence → warn-and-continue, never a failed install (Review Focus adjacency: detection must never brick installation).

- [ ] **Step 1: Implement** — mirror the existing tooling-step shape exactly (checkbox default ON in options? NO — this one is zero-cost and zero-download: always run, no checkbox)

- [ ] **Step 2: Verify** — headless `--install-to <temp>` run: log shows the subscriptions table, README carries the hint. On this machine the output must show zcode.

- [ ] **Step 3: Commit**

```bash
git commit -m "installer reports discovered subscription surfaces"
```

---

### Final gate (manual, with the user)

- `opaline providers add zai` with the user's real key → `opaline ping --kind anthropic` against the entry → one real `opaline run` task driven by GLM. This is the design's phase-1 verification gate; it needs the user's key and is deliberately not automated.
