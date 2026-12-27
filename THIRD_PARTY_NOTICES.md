# Third-Party Notices

Opaline adapts ideas (never verbatim code) from the following sources.
Where prompt-structure or workflow ideas were adapted, the adaptation
is original text carrying the source's license attribution as required.

## anthropics/defending-code-reference-harness

- Source: https://github.com/anthropics/defending-code-reference-harness
- License: Apache License 2.0 — Copyright Anthropic PBC
- Used in: `assets/skills/sec-threat-model/SKILL.md`,
  `assets/skills/sec-triage/SKILL.md`, `assets/skills/sec-patch/SKILL.md`,
  and the workflow design of the security triage/patching pipeline
  (`crates/opaline-core/src/sec_*.rs`).
- What was adapted: the adversarial-verifier workflow shape (independent
  verifiers that attempt to DISPROVE findings in fresh contexts,
  isolated from finder rationale), the threat-model bootstrap step
  (read project documents, mine security-fix history for bug shapes),
  checkpointed resume of long verification runs, and the reporting
  principle that a model's confident tone is not evidence.
- What was NOT taken: no code, no prompt text verbatim, no file copies.
  The reference harness is Claude-Code-specific; Opaline's implementation
  is original Rust against its own tool and permission model.

A copy of the Apache License 2.0 is available at
https://www.apache.org/licenses/LICENSE-2.0

## elementalsouls/Claude-BugHunter

- Source: https://github.com/elementalsouls/Claude-BugHunter
- License: MIT (code) / CC-BY-4.0 (skill and template content)
- Used in: nothing directly. The CWE-class taxonomy informed which
  vulnerability categories the triage questionnaire distinguishes;
  no templates, texts, or skill content were copied, deliberately —
  the license split makes content reuse expensive, and the ideas are
  public-domain security taxonomy.
