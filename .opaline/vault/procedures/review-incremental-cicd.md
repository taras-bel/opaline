---
type: procedure
tags:
- code-review
- incremental
- ci-cd
- quality
confidence: high
---

# Code Review (5 осей) + Incremental Implementation + CI/CD gates

Источник: addyosmani/agent-skills (code-review-and-quality, incremental-implementation, ci-cd-and-automation).

## Пятиосевое ревью (каждое изменение перед мержем)

1. **Correctness**: делает ли заявленное? edge cases (null/empty/boundary)? error paths, не только happy path? тесты тестируют правильное? off-by-one, race conditions, state inconsistencies?
2. **Readability**: поймёт ли через полгода? имена, структура, нет ли cleverness ради cleverness?
3. **Architecture**: вписывается в паттерны проекта? правильный ownership? новые зависимости оправданы?
4. **Security**: [[procedures/security-hardening]] — ввод валидирован, authz проверена, секреты не утекают?
5. **Performance**: очевидные N+1, unbounded выборки, лишние аллокации? (глубокое — только с измерениями, [[procedures/performance-optimization]])

**Стандарт аппрува**: аппрувить, если изменение точно улучшает здоровье кода, даже если не идеально. Идеального кода нет — цель в непрерывном улучшении. Не блокировать из-за «я бы написал иначе».

## Incremental Implementation

Тонкие вертикальные срезы: Implement → Test → Verify → Commit → Next slice. Каждый инкремент оставляет систему рабочей и тестируемой.

Применять: любое multi-file изменение, искушение написать >~100 строк до теста, задача «слишком большая для одного шага», rollout за feature flag.

## CI/CD

- **Shift Left**: баг в линте стоит минуты, в проде — часы; проверки вверх по пайплайну (static analysis → тесты → staging → prod)
- **Faster is Safer**: маленькие батчи и частые релизы СНИЖАЮТ риск; деплой с 3 изменениями дебажится легче, чем с 30
- Pipeline gates: lint → typecheck → test → build → deploy, каждый блокирует при фейле

Связано: [[procedures/code-review-loop]], [[procedures/constraint-driven-dev]], [[procedures/spec-and-tdd]]