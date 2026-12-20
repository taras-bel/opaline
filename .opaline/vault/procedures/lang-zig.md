---
type: procedure
tags:
- zig
- comptime
- allocators
- c-interop
- whitelist-language
confidence: medium
---

# Zig: программирование + тестирование (whit3rabbit/claude-zig-skill)

Источник: whit3rabbit/claude-zig-skill — 223 протестированных рецепта, версионные референсы 0.2.0→master.

## Версионная осведомлённость

Zig меняется между версиями → определять версию проекта и грузить соответствующие референсы; миграционные гайды — в version-differences. Не смешивать идиомы разных версий.

## Progressive disclosure при работе

- **Новичковые задачи**: core-language → control-flow → functions-errors → quick-reference
- **По проблеме**: error handling → functions-errors + patterns-error-testing; память/аллокаторы → memory-management + patterns-memory-comptime; структуры данных → arrays-slices/structs-methods/enums-unions/pointers-references; C interop → c-interop + patterns-integration; build system → build-system + patterns-integration
- **Продвинутое**: comptime (compile-time execution, дженерики), patterns-memory-comptime, testing-quality

## Ключевые практики Zig

- **Аллокаторы явно**: нет скрытой глобальной кучи — allocator передаётся; кто аллоцировал, тот освобождает; `errdefer`/`defer` для cleanup путей (см. [[lessons/book-bias-data-design-ops]] про явный cleanup)
- **Ошибки — error sets**, не исключения; `try`/`catch` явны в сигнатуре
- **comptime** — главный инструмент generic-программирования вместо шаблонов C++
- **C interop нативен**: `@cImport`, трансляция C-заголовков — при переписывании C-кода ([[preferences/rewrite-policy]]) Zig может инкрементально интеропить с оригиналом
- **Тесты**: `test` блоки прямо в сорсах, `zig test`, build system как пакетный менеджер; cross-compilation из коробки

Связано: [[procedures/lang-rust]] (схожая философия explicitness), [[procedures/spec-and-tdd]]