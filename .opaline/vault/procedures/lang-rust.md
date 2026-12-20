---
type: procedure
tags:
- rust
- cargo
- clippy
- testing
- whitelist-language
confidence: high
---

# Rust: идиоматичный код + тестирование (BeautifulRust)

Источник: morganlinton/BeautifulRust (2.4k⭐) — дистилляция Google Rust Style Guide, Rust API Guidelines, Effective Rust, Rust Design Patterns, Microsoft Pragmatic Rust Guidelines.

## Мышление

- **Писать Rust-shaped код**: не портить конструкции C++/Java/C#/Python 1:1. Ошибки → `Result`, ресурсы → ownership+`Drop`, полиморфизм → traits/enums, nullability → `Option`. Inheritance-приёмы (`Deref` к «базе», `Manager`/`Factory`, `throw_if_null`) — smells
- **Невалидные состояния — нерепрезентируемы**: инварианты в типы (enums вместо bool-флагов, newtypes для единиц/ID, fallible конструкторы с однократной валидацией). Компилятор enforced то, что комментарий лишь просит
- **Application ≠ library**: библиотеки — строго по API-правилам; приложения — простота: конкретные типы, `String`/`&str` вместо `impl Into<String>`, `anyhow`-ошибки, `Vec` в возвратах, никакой спекулятивной generic-общности
- **Инструменты делают работу**: rustfmt владеет форматированием, clippy — идиомами, компилятор — memory safety. Внимание тратить на дизайн

## Перед сдачей кода

```bash
cargo fmt
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo doc --no-deps   # библиотеки: битые doc-линки и missing docs
```

- Линт чинить, не глушить. Если линт ошибочен для одного item → `#[expect(clippy::name, reason = "...")]` на узчайшем item (expect варнит, когда перестанет срабатывать — протухшие подавления вычищаются). `#[allow]` — только в сгенерированном коде
- НИКОГДА `#![deny(warnings)]` в сорсах: новые тулчейны добавляют варнинги и ломают билд. Warnings-as-errors — в CI
- Линты конфигурить один раз в `Cargo.toml` (`[workspace.lints]`), не атрибутами по крейтам

## Ownership

- Уникальный ownership по умолчанию; `Rc`/`Arc`/`RefCell`/`Mutex` — когда shared ownership/interior mutability ЧАСТЬ дизайна (переносят проверки compile→runtime, использовать осознанно)
- **Не клонировать, чтобы угомонить borrow checker** — тихая копия, изменения теряются. Порядок попыток: 1) именованный let / укоротить заимствование блоком, 2) разбить выражение на типизированные промежуточные, 3) `std::mem::take`/`replace`/`Option::take` вместо клона из `&mut self`, 4) разбить большую struct (disjoint field borrows работают внутри одной функции, не через вызовы методов), 5) осознанный клон малого immutable с комментарием, 6) индексы в owning `Vec` или `Rc<RefCell>`+`Weak` как last resort; self-referential struct — избегать

## Тестирование

`cargo test` (юнит+интеграция в `tests/`), criterion для бенчей, `cargo doc --no-deps` в CI. Характеризующие тесты для портов — [[preferences/rewrite-policy]] + [[procedures/spec-and-tdd]] (seams).

Связано: [[procedures/spec-and-tdd]], [[lessons/engineering-bias]]