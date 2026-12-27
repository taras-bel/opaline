---
type: project-note
tags:
- handoff
- skills
- backlog
---

# Handoff v2: исследование скиллов — продолжение

Статус: ~40 заметок в vault. Shell мёртв (WSL relay нет /bin/bash), браузер работает и используется вместо GitHub API для поиска.

## Уже записано (источники)

- obra/superpowers (340k⭐): systematic-debugging, verification-before-completion, planning, TDD, code review, subagents
- anthropics/skills (210k⭐): skill-authoring, webapp-testing
- addyosmani/agent-skills (126k⭐): doubt/source/constraint-driven dev, spec-driven, TDD seams, performance, security, CI/CD, code review, **api-and-interface-design** (Hyrum's Law, идемпотентность, One-Version Rule), **documentation-and-adrs** (ADR lifecycle, дрифт через git log)
- ciembor/agent-rules-books: Pragmatic Programmer, Clean Code, Legacy Code, DDIA, A Philosophy of Software Design, Release It!, Refactoring, Code Complete, DDD Distilled
- Kulaxyz/self-learning-skills: память, триаж уроков
- NVIDIA/skills: CUDA (compute-sanitizer, NCU)
- modular/skills: Mojo (GPU без CUDA-синтаксиса)
- mattpocock/skills: diagnosing-bugs (10 feedback loops), TDD anti-patterns
- morganlinton/BeautifulRust: Rust best practices
- whit3rabbit/claude-zig-skill: Zig comptime, аллокаторы, C interop
- jabrena/plinth (470⭐): Java concurrency, JUnit 5/AssertJ/Mockito, profiling async-profiler/JFR, Spring/Quarkus/Micronaut
- Kotlin/kotlin-agent-skills (офиц. JetBrains): Java→Kotlin, Kotlin Multiplatform
- maxrave-dev/kotlin-footguns (3.5k⭐): 228 footguns, footgun-scan
- twostraws/SwiftUI-Agent-Skill (6.8k⭐): SwiftUI ревью, Swift 6 concurrency
- anthropics/rattle: Rattle + AnTT формальная верификация x86
- kanfu-panda/pdlc-skills: PDLC state machine, SQL N+1/EXPLAIN, миграции, дедлоки, autonomous loops

## Не начато (следующая сессия)

1. **SolidJS** — фроント, который просил пользователь (SolidJS или Rust/C++ быстрый фронт). Скиллов не искали.
2. **Git-workflow** — из бэклога addyosmani `git-workflow-and-versioning` ещё не читали.
3. DevOps/Docker (из базового бэклога).
4. Code exploration / onboarding (чужой код).

## Методика захода

- Браузер через `browser_fetch` на github.com/search и raw.githubusercontent.com (shell не работает)
- memory_search для проверки дублей перед записью
- Дистилляты короткие, с confidence, связаны через [[wiki-links]]

Updated: конец сессии. Связано: [[project-notes/skill-sources-catalog]], [[procedures/memory-hygiene]]