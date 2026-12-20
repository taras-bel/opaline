---
type: procedure
tags:
- rattle
- antt
- verification
- formal-methods
- dependent-types
- whitelist-language
confidence: high
---

# Rattle: верифицированное системное программирование (Anthropic)

Источник: anthropics/rattle официальные скиллы (skills/rattle + skills/antt) + lahavi/awesome-rattle. Rattle — Rust-подобный dependently-typed язык: программы верифицируются end-to-end вплоть до байтов x86-исполняемого файла. Контракты `requires`/`ensures` пишутся на AnTT (кубическая теория типов, Agda-подобный синтаксис).

## ⚠️ Статус

Research preview (декабрь 2026, Apache 2.0): НЕ security-аудирован, НЕ поддерживается, известные дыры в Rattle и AnTT. Не для прода и не для верификации недоверенного кода. Компилятор — часть TCB → собирать только из официального репо. Тем не менее в белом списке [[preferences/allowed-languages]] — использовать для исследовательского/верифицируемого кода.

## Главный цикл (the loop)

1. Пишем spec, код, контракты; дефолтная тактика — в `proofs/Lib.antt`
2. `bazel run //PACKAGE:NAME.dev` (можно `-- --only PREFIX`) после каждой правки — секунды на маленький крейт
3. Вывод называет каждый open goal + факты, которые можно использовать. **Никогда не гадать имена — копировать.** Фильтр длинного вывода: `grep -E '^error|^    goal'`
4. Каждому циклу — инвариант СНАЧАЛА, потом смотреть, что оставила тактика
5. Для оставшихся целей: истинна из напечатанных фактов? Нет → усилить инвариант или `ensures` callee (caller не видит тела). Да → добавить лемму в ruleset тактики или ответить на цель
6. Готово, когда `bazel build` exit 0 (`.dev` не даёт вердикта!)

Open goals — норма; большинство доказательств сводится к нескольким коротким леммам по индукции. Нет библиотечной леммы — сформулировать и доказать самому. Закрывать по одной цели, ожидать 20+ прогонов.

**НИКОГДА не получать pass ослаблением контракта, усилением `requires`, или добавлением `proved = False`/`unproved`/`axioms` без явного запроса.** Не доказывается — назвать, какая цель открыта и почему. (Резонирует с [[lessons/verification-before-completion]].)

## Маппинг кода → клозы/спеки

| Код | В клозе/спеке |
|---|---|
| `u8`..`u64`, `usize` | `ℕ` (`-` насыщается в 0) |
| `i32` | `ℤ` |
| `bool` | `Bool` — не пропозиция: `b ≡ true` |
| `Vec<T>`, `[T; N]` | `List T`; `xs[i]` → `get_elem? xs i ≡ Some v`; запись → `set xs i v` |
| `x: &T` / `&mut T` | `x.now` / `x.old` + `x.new` |
| `Box<T>` | просто `T` |
| `a & b`, `x << k` (u32) | `bit_and a b`, `x * 2 ^ k % 2 ^ 32` |
| `f(a,b)`, `xs.len()` | `f a b`, `length xs.now` — пробелы вокруг операторов |

## Инварианты

- Цикл назван по `for`-переменной или первой переменной условия; метка `'scan: while` даёт поле `scan`
- По срезу/Vec: `now.x-iterator` — список оставшегося; самые лёгкие для доказательства
- Цикл держит ТОЛЬКО то, что говорит инвариант: включать границы (`now.low ≤ now.high`), сохраняющиеся длины, инвариант изменённой struct
- total `while`/`loop` требует `loop-i-measure`; `for` обычно нет

## Ответы на цели

- Отвечать только на то, что оставила тактика, по одной `f-GOAL`
- Факты: `known.STEP.FIELD` — `known.requires`, `known.loop-i.invariant`, `known.push.ensures.value`
- Модули `needs`/`given`/`goals`/`contracts`/`types` — сгенерированы, текста нет, не искать; ошибки перечисляют имена
- Тактики не делают индукцию: доказать лемму о спеке (cases + рекурсивный вызов), добавить `pub` в `default_tactic`
- `suc i` ≠ `i + 1` по `refl` — соединяет `grind` или `omega` + `ap`
- Сплит на числах: `let cases : (i < k) ⊎ (k ≤ i) = omega in elim cases [inl lt ↦ .. | inr ge ↦ ..]`
- `grind` уперся в лимит — это НЕ вердикт о цели; разбить на типизированные шаги
- Сначала ИСКАТЬ лемму (`grep -RnE '^ *((abbrev|unfoldable) )?pub [^ ]*WORD'` по `antt/lib`, `rattle/library/*/specs`), потом доказывать

## Rust-привычки, которые ломаются

- Struct/enum/type-param/closure/`dyn` не может покинуть скоуп без `Drop`/`Copy` → `#[derive(Drop)]` и т.д.
- `+`, `[i]`, `as`, float-операторы — это ГОЛЫ, рантайм не проверяет
- Iterator chains, `&mut`-захватывающие closures, `dyn`, `Cell`, match guards — тяжело доказывать → `for`-циклы, дженерики, `&mut`, простые arm'ы
- Сырые указатели — ручные доказательства (дорого): предпочесть индексы, `split_at_mut`, `Simd`, `std::slot`, коллекции библиотеки
- `impl` не может добавлять клозы — на trait через `ghost`-член
- Имя в паттерне клозы БИНДИТ переменную: `Some LIMIT ↦ ..` матчит что угодно → писать `result ≡ Some types.LIMIT`

## Проверка контракта на силу

Контракт может быть слишком слабым и всё равно доказаться → покрыть каждый случай результата и нового состояния, потом НАРОЧНО сломать тело и проверить, что билд отказывает (мутационное тестирование спек).

## AnTT-инструментарий

```
antt check --allow-holes src/Foo.antt   # цели и ошибки одного файла
antt check src                          # финал: exit 0 = ни дыр, ни ошибок
antt info src/Foo.antt:12:7             # гол дыры, тип имени
antt type / antt nf / antt fmt
```
Exit: 0 accepted, 1 refused, 2 wrong call, 3 limit. Parse/Layout-ошибка аннулирует весь файл — чинить первой. Кэш trusted: для чужого текста `--no-cache` + `antt print --standalone FILE THEOREM`. Тактик-скриптов нет: `rw`, `simp`, `omega`, `grind` — термы.

## Экосистема (awesome-rattle)

- **Редакторы**: rattlekit (LSP, proof goals как диагностика), rattle-editors (tree-sitter), antt-vscode
- **Аудит доказательств**: rattle-assure (на чём основаны proofs: unproved fn, axioms, FFI; ловит ослабленные контракты между коммитами), rattle-audit, codeql-rattle, rattle-contract-review
- **Тулинг**: hiss (cargo-подобный build/run/prove/test), rattle-workshop (контейнер), rattlings (упражнения), rattle-by-example
- **Демо**: verified compiler (exprc), verified zlib (3 декомпрессора под одну спеку, AVX-512), verified ray tracer, Mathlib+GRH в AnTT

Связано: [[procedures/lang-rust]] (Rattle выглядит как Rust), [[procedures/spec-and-tdd]] (контракты = спеки), [[lessons/tdd-iron-law]]