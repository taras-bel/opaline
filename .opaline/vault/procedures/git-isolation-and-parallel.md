---
type: procedure
tags:
- git
- worktrees
- parallel
- safety
confidence: high
---

# Git-изоляция: worktrees + параллельные агенты + завершение ветки (superpowers)

Источник: obra/superpowers (using-git-worktrees, dispatching-parallel-agents, finishing-a-development-branch).

## Worktrees (изоляция workspace)

Принцип: **сначала detect существующую изоляцию → потом native-инструменты → потом ручной git worktree. Никогда не воевать с harness'ом.**

- Шаг 0: проверить `GIT_DIR != GIT_COMMON` → уже в worktree, НЕ создавать ещё один
- Guard от сабмодулей: `git rev-parse --show-superproject-working-tree` → если путь, это сабмодуль, не worktree
- Запомнить `START_HEAD` до любых манипуляций

## Параллельные агенты

Диспатчить одного агента на независимый домен проблемы, пусть работают конкурентно:
- 3+ тест-файла падают с разными причинами → параллельно
- Несколько подсистем сломаны независимо → параллельно
- Shared state / зависимости между задачами → последовательно
- Контекст агента — собранный вручную, никогда наследование истории сессии

## Завершение ветки

Verify tests → detect environment → предложить опции → исполнить выбор → cleanup.

**Некоммиченные файлы — НЕ твои, чтобы их удалять.** Файл из `git status --porcelain` не существует нигде больше: ни в ветке, ни в истории, не восстановить. Никаких `rm`, `git clean`, `git stash`, `git worktree remove --force` по своей инициативе. «Почисти worktree» ≠ разрешение удалять эти файлы. Спросил и нет ответа (неинтерактив) → **оставить файлы**, завершить остальное, закончить ход списком файлов и вопросом.

Тесты падают → репорт и СТОП; меню завершения только после зелёного suite.

Связано: [[procedures/planning-and-execution]], [[procedures/subagent-execution]]