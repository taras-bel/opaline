---
type: episode
tags:
- audit
- permissions
- config
- pair-work
---

# Эпизод: закрытие простейших пунктов аудита O4/O3 (2026-12-29)

## Контекст
qoder провёл свежий аудит и дописал ~28 пунктов (O3-17..O5-11, O8-29..O9-17) в EXECUTION_PLAN.md (незакоммичен). Пользователь попросил закрыть простейшие.

## Что закрыто в этом эпизоде
- **O4-13** windsurf `encode_tool_spec`: byte-slice паниковал на multibyte → boundary-walk.
- **O4-14** wire.rs `iter_fields`: `pos+len` overflow на битом варинте → `checked_add`.
- **O4-18** edit_file порча non-UTF-8 через `from_utf8_lossy` + rewrite → честный отказ + regression-тест (latin-1 0xE9 байт-экзактен).
- **O4-19** read_file пустого файла → ошибка «beyond end» → пустой контент + тест.
- **O4-22** evidence_fetch: `offset+len` overflow + безлимитный limit → saturating + cap 256KB.
- **O4-16** consecutive_panics: time-decay reset (5 мин здоровой работы = сброс счётчика).
- **O4-17** overflow-elision: структурное распознавание `[output elided` префиксом вместо подстроки `evidence_fetch`.
- **O4-21** close_turn: два UPDATE в одной транзакции.
- **O4-24** config: `#[serde(flatten)] extra: BTreeMap` — неизвестные ключи round-trip, не стираются при save + тест.
- **O3-17** permission operator-tails: совместная работа с напарницей — она написала тесты и зрелый `shell_scan` (subshell grouping, `>&` fd-dup), я добавил substitution detection внутри double quotes (`"$(cmd)"` выполняется в POSIX!). 5/5 тестов зелёные.

## Ключевые уроки
1. **Single quotes — единственный инертный контекст в POSIX**: `$(…)` и backticks ВНУТРИ double quotes всё ещё выполняются. Проверки substitution вне строк — дыра.
2. **Парная работа над одним файлом**: напарница и я одновременно реализовали `shell_scan` → дубль-дефиниций. Правило: сравнить версии, взять зрелую, портировать уникальные улучшения, удалить свою.
3. TDD red-тесты уже были в дереве — фикс реализовывался под готовый контракт.

## Верификация
200/200 core lib, 127/127 tools lib, 78/78 providers lib. Единственная ошибка workspace build — запущенный opaline-desktop.exe держит файл (окружение, не код).

## Что осталось открытым (следующие по простоте)
O3-18 (plan-mode path equality — частично уже есть), O3-19 (hook drain timeout), O4-12 (Gemini SSE CRLF), O4-15 (summarizer interruptible), O4-20 (browser drain), O4-23 (migrations), затем O5-11/O8/O9 серии.
