---
type: lesson
tags:
- refactoring
- code-complete
- construction
- quality
confidence: high
---

# Книжные bias-правила: Refactoring (Fowler) + Code Complete (McConnell)

Источник: ciembor/agent-rules-books nano-дистилляции.

## Refactoring (Fowler)

Bias: cleanup должен сохранять поведение и идти мелкими проверенными шагами, а не превращаться в rewrite.

- Сохранять наблюдаемое поведение; ИЗОЛИРОВАТЬ feature changes / миграции / редизайн / cleanup друг от друга
- Мелкие buildable/testable/reviewable шаги; слишком большое для локального рассуждения — сплитить
- Safety net (тесты) ДО рискованных структурных правок — или зафиксировать verification gap явно
- Рефакторить ТОЛЬКО smell, блокирующий текущее изменение, не все smells рядом
- Простые именованные движения: rename, extract, inline, move, split phases, encapsulate mutation, decompose conditionals, remove duplication
- Поведение/состояние/валидация — с концептом-владельцем; избегать vague utilities, pass-through layers, just-in-case абстракций
- Контракты мутации: нет boolean-флагам, reassignment параметров, публичным мутируемым данным, лишним сеттерам, скрытым сайд-эффектам
- Стоп, когда изменение стало лёгким и код яснее — дальнейший cleanup спекулятивен
- Третья одинаковая правка → централизовать ownership
- Тянет rewrite → следующий малый behavior-preserving шаг ([[procedures/legacy-code-loop]])

## Code Complete (McConnell)

Bias: работающего кода мало — конструирование должно снижать риск дефектов, контролировать сложность, делать инспекцию человеком дешёвой.

- Прояснить требования/риски/конвенции ДО кодинга от идеи решения
- Ясность, локальность, явность, простой control flow > умная компактность и модные идиомы
- Рутины/классы/модули: cohesive, точные имена, маленький интерфейс, инкапсуляция, трудно использовать неправильно
- Смысл данных видимым: имена, константы, сильные типы, закрытые состояния, явная инициализация, единицы, ownership
- Валидация на trust boundaries; assertions/инварианты/контракты для предположений программиста; явная диагностируемая обработка ошибок
- Малые evidence-based циклы: root cause до фиксов, защита поведения до рефакторинга, измерение до оптимизации
- Тесты не только happy path: boundary, invalid-input, defensive, contract, data-driven случаи
- Комментарий повторяет механику → переписать код или удалить комментарий; комментарии — для намерения и констрейнтов

Связано: [[lessons/engineering-bias]], [[lessons/book-bias-data-design-ops]]