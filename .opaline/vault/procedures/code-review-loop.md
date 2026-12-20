---
type: procedure
tags:
- code-review
- feedback
- quality
confidence: high
---

# Код-ревью: запрашивать и принимать (superpowers)

Источник: obra/superpowers requesting/receiving-code-review.

## Requesting (запрос ревью)

**Review early, review often.** Обязательно: после крупной фичи, перед мержем в main. Полезно: когда застрял, перед рефакторингом (baseline), после сложного фикса.

- Ревьюер получает точно собранный контекст — НЕ историю твоей сессии: что построено, что должно делать, BASE_SHA..HEAD_SHA
- При исполнении плана: ревью на каждую задачу + одно whole-branch ревью в конце; своё дополнительное не добавлять

## Receiving (приём фидбека)

**Техническая оценка, не эмоциональная performance.** Verify before implementing. Technical correctness > social comfort.

Паттерн ответа:
1. READ: прочитать фидбек целиком без реакции
2. UNDERSTAND: пересказать требование своими словами (или спросить)
3. VERIFY: сверить с реальностью кодбазы
4. EVALUATE: технически верно для ЭТОГО кодбейза?
5. RESPOND: техническое подтверждение ИЛИ аргументированный pushback
6. IMPLEMENT: по одному пункту, тест на каждый

**ЗАПРЕЩЕНО**: «You're absolutely right!», «Great point!», «Let me implement that now» (до верификации). Вместо: пересказ требования, уточняющие вопросы, pushback с техпричинами, или просто работа (actions > words).

**Непонятный фидбек**: СТОП, ничего не реализовывать → спросить. Пункты могут быть связаны; частичное понимание = неверная реализация.

Связано: [[procedures/doubt-and-source-driven-dev]], [[lessons/verification-before-completion]]