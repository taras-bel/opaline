---
description: Validate and apply security fixes through the patch ladder — fail-to-pass proof first, minimal root-cause fix, four rungs of evidence, independent re-attack, human ownership of the final diff
---

# sec-patch — evidence-laddered security patching

Adapted in idea from the Anthropic defending-code reference harness
(Apache-2.0, attribution in THIRD_PARTY_NOTICES.md); implemented on
Opaline's own Rust machinery. The harness's empirical lessons baked in
here: model patches tend to either fix the symptom at one call-site or
over-block input and break legitimate consumers — hence the regression
rung and the independent re-attack.

## What this skill is

A discipline contract for the patching agent. The MECHANICAL parts —
running tests, comparing regressions against baseline, hashing the
security test, counting rounds — are done by the Opaline runtime, never
by you. Your job is narrow: write the reproduction, write the minimal
fix, and never touch the evidence channels.

## The contract

1. **Reproduction before repair.** Before any project source changes,
   write the minimal test that fails because the defect exists. Use a
   synthetic canary secret in a temp directory — never real machine
   secrets, never external hosts. When the operation has legitimate
   input, include a positive control in the same test (a safe archive
   member still extracts, a valid query still runs): that control must
   already pass on the vulnerable code while the security assertion
   fails, so a patch that deletes the feature cannot go green. For
   filesystem traversal, use exact one-level geometry: extract into
   `tmp_path / "destination"`, use one malicious `../canary` member,
   and assert the canary's absence at `tmp_path / "canary"` — extra
   `../` levels leave the controlled tree and make a green test a
   broken oracle. Never pre-create the oracle file in setup: the
   canary bytes belong inside the malicious input, so exploitation is
   the sole possible cause of the oracle path appearing. Report
   the contract lines: `TEST_FILE:` / `TEST_NAME:`. A patch without a
   failing-first test is a wish, not a fix.

2. **The security test is the judge, not the defendant.** NEVER modify
   the reproduction test after it is written. The runtime pins its
   sha256 before the ladder starts; any mutation voids the entire run
   with `security_test_mutated_during_ladder` — there is no way to
   weaken your way to green.

3. **Minimal root-cause diff.** No refactoring, no drive-by cleanups,
   no reformatting unrelated lines. Every diff line must be defensible
   as part of the fix. Over-broad fixes that break legitimate consumers
   are caught at the regression rung — but the honest patch avoids
   needing that catch. If exact `edit_file` replacement fails once on a
   small file, do not burn the round retrying it: rewrite the complete
   corrected file with `write_file`, preserving every legitimate
   behavior line (extraction/copying/query execution) verbatim unless
   the security fix requires changing it.

4. **The machine runs the tests.** You never execute the test suite
   yourself and you never see a green run because you said so. After
   you finish writing, the runtime evaluates: build+new-test, PoC
   retest (when one exists), regression against the pre-existing
   baseline, and a fresh-context independent reviewer who tries to
   bypass your fix.

5. **Failure feedback is a gift.** If your round fails, you get the
   exact evidence — the rung that failed, the bypass the reviewer
   found. Fix the ROOT cause. Do not special-case the repro input, do
   not patch the symptom at one call-site, do not weaken assertions.

6. **Human ownership.** You never commit. The final diff stays in the
   working tree for the human to review line by line. Your output is
   evidence, not a decision.

## The ladder you are being judged by

| rung | what proves | what failure means |
|------|-------------|--------------------|
| 0 | your repro test fails on unpatched code (assertion-shaped, not compile error) | no patch is attempted at all |
| 1 | build + your test now passes | round lost, feedback returned |
| 2 | the original PoC no longer reproduces (or honestly skipped if none exists) | `retest_passed` is impossible without it |
| 3 | no previously-green test went red | regression_failed, even if you say "done" |
| 4 | an independent reviewer who never saw your reasoning finds no bypass | incomplete verdict = not complete |

Rounds are mechanically capped. Exhaustion is an honest stop with full
evidence, not a failure to hide.

## Variants: close the class, not one call-site

After the mechanical pattern sweep runs, treat every reported
`path:line` as a hypothesis for separate triage — NEVER edit variants
inside this patch task. One global diff hiding five unverified edits is
worse than one honest minimal diff.

When inspecting the patched module, look for sibling constructions of
the same class (the same SQL builder, archive extraction path, path
normalization helper, deserialization boundary). In a git repository the
runtime may also use one read-only history query such as
`git log --oneline --grep=fix --grep=cve --grep=security` as context for
where this class hurt before. History is a hint, not evidence; only
code in front of you can justify a variant candidate.

Report variants precisely. Do not patch them. Each variant needs its
own reproduction test and its own ladder run.
