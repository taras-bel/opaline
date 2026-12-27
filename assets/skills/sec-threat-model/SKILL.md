---
name: sec-threat-model
description: Draft or update the project's THREAT_MODEL.md — the trust-boundary document every security triage verdict is pinned against. Use when no threat model exists, when the architecture changed materially, or before the first sec-triage run.
---

<!--
  Apache-2.0 attribution: the bootstrap-step ideas in this procedure
  (read the project's own documents first, mine the security-fix commit
  history for bug shapes, ask whether past fixes were complete) are
  adapted from anthropics/defending-code-reference-harness
  (https://github.com/anthropics/defending-code-reference-harness),
  Copyright Anthropic PBC, licensed under the Apache License 2.0.
  The text here is original to Opaline; see THIRD_PARTY_NOTICES.md.
-->

# Threat model drafting procedure

You are drafting the trust document every later security verdict is
pinned against. A wrong trust boundary here inverts verdicts later —
trusted inputs make real bugs disappear, hostile-everything wastes
verification budget on noise. Precision beats completeness.

## Hard rules — read before writing anything

1. You write ONLY `THREAT_MODEL.draft.md`, with the header line
   `draft — требует проверки владельцем проекта` / `draft — requires
   owner review` as the FIRST line. Never `THREAT_MODEL.md` itself.
2. `THREAT_MODEL.md` appears or changes only through the ordinary
   WriteFile/EditFile permission flow the owner answers, or by their
   explicit command. Never overwrite it silently in the background —
   a threat model the owner never read is worse than none, because
   verdicts quote its hash as if it were reviewed.
3. Every claim in the draft cites where you learned it: file path,
   doc section, or commit hash. An uncited trust claim is a guess,
   and guesses do not get to exempt inputs from suspicion.

## Procedure

1. **Read the project's own words first**: README, docs/ architecture
   files, SECURITY.md if present, entry points (main.rs, server
   bootstrap, CLI command table, HTTP route registration). Extract:
   - system context: what is this, who runs it, where does input enter?
   - assets worth protecting: credentials, user data, integrity of what?
   - deployment shape: library/binary/service/multi-tenant?
2. **Mine the security-fix history**: `git log --oneline` grep for
   security-shaped commits (fix, CVE, injection, escape, traversal,
   auth, sanitize, validate). For each, ask the sibling-variant
   question: was the fix complete, and was it applied EVERYWHERE the
   same shape occurs? List the bug shapes this project has already
   bled from — they are the most probable future shapes.
3. **Draft the required sections**:
   - `## System context and entry points` — every path input arrives by
   - `## Assets` — what compromise costs
   - `## Trust boundaries` — where control changes hands
   - `## Explicitly trusted inputs` — the dangerous section. Each entry
     needs a WHO and a WHY: "admin-only OS config, because writes require
     root" is a claim; "config is trusted" is a wish. When in doubt,
     leave it OUT — untrusted is the safe default.
   - `## Out of scope` — what is NOT a vulnerability for this project
     and why (e.g. "attacker already has local code execution")
   - `## Dependency security notes` — SECURITY.md facts, lockfile
     specifics, vendored-code caveats
4. **End with open questions** for the owner — the things you could not
   determine from the code. A draft with honest questions beats a draft
   with confident inventions.
5. Present the draft and stop. The owner reviews, edits, and saves it
   as `THREAT_MODEL.md` themselves (or asks you to, in the open).

## After adoption

The triage pipeline pins the SHA-256 of the adopted file into every
report. If the architecture changes materially — new entry point, new
tenant model, new credential store — offer to re-draft. Stale trust
documents are how fixed bugs come back as accepted risks.
