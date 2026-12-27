---
name: sec-triage
description: Run and interpret the static security triage — adversarial multi-vote verification of scanner findings with machine-clamped severity. Use when the user asks to audit findings, verify scanner output, or reduce false-positive noise before patching.
---

<!--
  Apache-2.0 attribution: the workflow shape (independent adversarial
  verifiers that try to disprove, never trust the confident tone of a
  model, human ownership of the final call) is adapted from
  anthropics/defending-code-reference-harness
  (https://github.com/anthropics/defending-code-reference-harness),
  Copyright Anthropic PBC, licensed under the Apache License 2.0.
  The text here is original to Opaline; see THIRD_PARTY_NOTICES.md.
-->

# Security triage operating procedure

## What this pipeline is — and is not

The triage answers one question per finding: does the accused code
actually have the defect, judged by independent adversarial
verification? It never claims exploit proof. `Statically confirmed`
means N/M independent verifiers failed to disprove it — nothing more.
The confident tone of any single model output is not evidence and never
appears in the report as one.

## Before running

1. Is there a `THREAT_MODEL.md` (not the draft)? If not, offer the
   `sec-threat-model` skill first — without the trust document every
   input is treated as attacker-controlled, which is safe but noisy.
2. Where did the findings come from? Scanner output (`sec_scan` JSON or
   equivalent) is the input. A finding is a HYPOTHESIS — scanner
   confidence is not verification.
3. Cost honesty: candidates × votes verifier calls, plus one severity
   questionnaire per confirmed finding. State the number before
   starting. `--votes 3` is the default; 1 for a cheap first pass,
   5 when the findings are few and the stakes high.

## Running

```
opaline sec-triage <findings.json> --repo <path> --votes 3
```

- Interrupted? Re-run the same command — the unfinished run resumes
  automatically, or `--resume <run_id>` explicitly. Paid votes are never
  re-paid; that is a machine guarantee, not a promise.
- `--fresh` starts a new run without deleting history — comparing runs
  across time is how you see the codebase getting cleaner or dirtier.

## Reading the report — honestly

- `statically confirmed (N/M votes)` — the defect survived N independent
  attempts to disprove it. Severity is machine-clamped from the
  questionnaire answers; the model's own confidence was never consulted.
  These are the patching candidates, in severity order.
- `likely false positive` — majority of verifiers disproved it with
  evidence. Read one or two before discarding: the evidence citations
  are in the ledger, and a wrong rejection is a real bug walked past.
- `inconclusive` — the honest bucket. Neither proven nor disproven.
  These deserve human eyes or a re-run with more votes, never a coin
  flip toward either side.
- `rejected by threat model` — the defect exists BUT the input is
  explicitly trusted by the owner-reviewed document. If that surprises
  you, the threat model may be wrong — that is a conversation with the
  owner, not a reason to override the document silently.

## After triage

Patching is a separate owned process (`sec_patch` when it exists,
manual otherwise). The triage report is evidence for prioritization —
it is never a substitute for the owner's judgment about what to fix
first, and a patch is never auto-committed without the owner.
