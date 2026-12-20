---
type: procedure
tags:
- scala
- jvm
- functional
- property-testing
confidence: medium
---

# Scala: практики (по малому материалу)

Источники: прямых популярных скиллов по Scala для агентов почти нет (kevin-lee/ai-skills, kubuszok/agent-skills — узкие). Дистилляция из общих JVM-практик и книжных правил.

## Ключевые принципы Scala

- **Иммутабельность по умолчанию**: `val`, case classes, иммутабельные коллекции; `var` — редкое осознанное исключение (резонирует с [[procedures/lang-rust]] «невалидные состояния нерепрезентируемы»)
- **Ошибки как значения**: `Option`/`Either`/`Try` (или `ZIO`/`cats-effect` `IO`) вместо исключений в бизнес-логике; исключения — для truly exceptional
- **Type-driven design**: алгебраические типы данных (sealed traits + case classes) для моделирования домена — аналог F# DU из [[procedures/lang-dotnet]] и Rattle-контрактов
- **Эффект-системы**: cats-effect/ZIO — явное разделение чистого и эффектного кода; ресурсы через `Resource` (bracket-паттерн = RAII)
- **JVM-наследие**: concurrency, профилирование, тестирование — как в [[procedures/lang-java]] (async-profiler, JFR применимы)

## Тестирование

- ScalaTest / MUnit / Weaver (для cats-effect)
- **ScalaCheck / Hedgehog-style property-based testing** — сильная сторона экосистемы: генераторы + shrinking, кратно усиливает edge-case покрытие (критично для портов по [[preferences/rewrite-policy]])
- Те же анти-паттерны, что в [[procedures/spec-and-tdd]]: implementation-coupled, tautological, mock drift

## Практические заметки

- Избегать `null` (есть `Option`), implicit-конверсии без необходимости (Scala 3: `given`/`using` явнее)
- Scala 3 предпочтительнее: enum, opaque types (zero-cost newtypes — как в Rust), `inline` вместо макросов где можно
- sbt: минимизировать плагины, держать build.sbt читаемым

При появлении реальных Scala-задач — углубить по kubuszok/agent-skills и type-driven-design-skill (MathisDetourbet).

Связано: [[procedures/lang-java]], [[procedures/lang-kotlin]], [[lessons/engineering-bias]]