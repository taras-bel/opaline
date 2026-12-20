---
type: procedure
tags:
- testing
- playwright
- webapp
- ui
confidence: high
---

# Webapp-тестирование через Playwright (Anthropic)

Источник: anthropics/skills webapp-testing.

## Ключевые правила

- Тестируем локальные веб-приложения нативными Playwright-скриптами
- Helper-скрипты (управление жизненным циклом серверов) — **всегда сначала `--help`**, НЕ читать исходник, пока не попробовал запустить. Большие скрипты засоряют контекст — вызывать как black-box, не инжестить
- Наш стек: Rust/C++ бэкенды + SolidJS фронт ([[preferences/allowed-languages]]) — playwright харнессы ок как тулинг, целевой код — на белом стеке

## Decision tree

```
Задача → статический HTML?
├─ Да → прочитать HTML, найти селекторы
│        ├─ ок → писать Playwright-скрипт по селекторам
│        └─ неполный → трактовать как динамический
└─ Нет (динамический webapp) → сервер запущен?
    ├─ Нет → helper со server lifecycle + упрощённый скрипт
    └─ Да → reconnaissance-then-action:
        1. Navigate + wait for networkidle
        2. Скриншот или инспекция DOM
        3. Селекторы из ОТРЕНДЕРЕННОГО состояния
        4. Действия с найденными селекторами
```

Несколько серверов (бэкенд + фронт) — helper поддерживает multi-server.

## Связь с браузерными инструментами

Для быстрой разведки без написания скриптов — [[procedures/browser-tools]] (browser_fetch/screenshot/eval). Для воспроизводимых тестов — Playwright-харнессы. Headless-браузер с ассертами = способ №4 feedback loop из [[procedures/systematic-debugging]].