---
type: project-note
tags:
- skills
- sources
- github
- backlog
confidence: high
---

# Каталог источников скиллов (исследование GitHub)

Сессия обзора: изучено ~25 репо со скиллами для ИИ-агентов. Зафиксированные лучшие источники для будущих заходов:

## Топ по звёздам (методологии)
- **obra/superpowers** (340k⭐) — systematic-debugging, verification-before-completion, writing-plans, executing-plans, TDD, brainstorming, writing-skills (TDD для написания скиллов!)
- **anthropics/skills** (210k⭐) — официальные скиллы Anthropic
- **addyosmani/agent-skills** (126k⭐) — 25 production-grade: doubt-driven, source-driven, constraint-driven, spec-driven, TDD, debugging, observability, code-review, performance, security, incremental-implementation
- **hesreallyhim/awesome-claude-code** (60k⭐) — мета-каталог ресурсов
- **wshobson/agents** (44k⭐) — плагины/агенты/команды
- **davila7/claude-code-templates** (35k⭐) — реестр компонентов
- **OthmanAdi/planning-with-files** (29k⭐) — PWF-планирование с переживанием compaction
- **travisvn/awesome-claude-skills** (16k⭐) — кураторский список

## Специализированные жемчужины
- **mattpocock/skills** — tdd (seams, анти-паттерны: tautological/mock drift/horizontal slicing), diagnosing-bugs (10 способов построить feedback loop), triage, research, code-review
- **Kulaxyz/self-learning-skills** (1k⭐) — дисциплина самообучения памяти (основа нашей [[procedures/memory-hygiene]])
- **ciembor/agent-rules-books** — дистилляции книг: Pragmatic Programmer, Clean Code, Legacy Code (Feathers), есть ещё Clean Architecture, DDD, Fowler Refactoring, Release It!, DDIA
- **sickn33/agentic-awesome-skills** (1.1k⭐) — CATALOG.md с тегами/триггерами, полезен для discovery
- **hyhmrright/logic-lens** — полуформальный трейсинг поведенческих багов, logic-diff для эквивалентности версий (релевантно нашей [[preferences/rewrite-policy]]!)
- **WyattAu/memory-handoff-skill** — handoff-файл между сессиями
- **mnemoverse/agent-memory-discipline** — recall перед действием, save после решения; противоречия держать видимыми
- **Dimillian/Skills** — bug-hunt-swarm, review-and-simplify-changes, orchestrate-batch-refactor (iOS/Swift-ориентировано, но паттерны swarming переносимы)
- **ComposioHQ/awesome-claude-skills** (9k⭐) — каталог

## Не изучено до конца (backlog)
- anthropics/skills — конкретные скиллы
- obra/superpowers — brainstorming, subagent-driven-development, dispatching-parallel-agents, receiving/requesting-code-review
- addyosmani — constraint-driven (CONSTRAINTS.md как контракт качества), performance-optimization, security-and-hardening
- ciembor — DDIA, Release It!

Связано: [[procedures/memory-hygiene]]