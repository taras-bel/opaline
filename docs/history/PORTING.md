# Порт OpenCode Desktop → Opaline: карта и план

## 1. Источник

- Оригинал: `sst/opencode` (сейчас `anomalyco/opencode`), клон в
  `opencode-upstream/`, версия 2.5.1, лицензия MIT.
- «Графическая версия» оригинала — `packages/desktop`: отдельный Rust-воркспейс
  на UI-движке **Rune** (`anomalyco/rune`, закреплённый git-rev), нативные
  бэкенды Metal/DX12/Vulkan/WebGPU, ~2 400 `.rs` файлов и ~731 тыс. строк
  в `apps/desktop` + `features` + `crates`.
- Рядом в монорепо: `packages/ui` (SolidJS дизайн-система), `packages/tui`
  (терминальный UI на `@opentui`), `packages/server`/`packages/protocol`
  (HTTP API сервера агента).

## 2. Что значит «порт» и выбор языка

Оригинал уже на Rust, поэтому порт — это **не перевод Rust в Rust**, а
независимая реализация графического клиента на собственной UI-основе без Rune:

- **Rust** — основной язык (оболочка, UI, клиент). Причины: нативная
  GPU-отрисовка через wgpu, безопасная конкурентность (event-стрим + GUI),
  переиспользование экосистемы и наших Rust-наработок.
- **egui/eframe** на первом этапе как быстрый и переносимый UI-слой;
  при необходимости собственный рендерер на wgpu позже.
- **Ассемблер** допустим только для измеренных горячих мест (SIMD-разбор
  Markdown/диффов, копирование KV/буферов), не как основа архитектуры.
- **C/C++** только для FFI (например, conpty/pty на Windows или системные
  библиотеки), без собственной бизнес-логики.
- **C#/F#/CPython** не выбраны: они дали бы другой GUI-стек и потребовали
  переписать всё с нуля, потеряв нативный рендерер; CPython остаётся только
  для скриптов-инструментов (генерация иконок, фикстуры), если понадобится.

Имя проекта: **Opaline** (`D:\rust_projects\opaline`, бинарь `opaline`).

## 3. Карта подсистем оригинала → Opaline

| Оригинал (`packages/desktop/...`) | Назначение | В Opaline |
|---|---|---|
| `apps/desktop` (shell, `tick.rs`, `app.rs`) | окно, реестр фич, жизненный цикл | этап M1: окно egui, состояние App |
| `apps/desktop/src/session/*` | SSE/WS-события, composer, inbox | M2: event-driven transcript, очередь |
| `features/composer-input` | вложения, dropzone, slash-команды | M3 |
| `features/files`, `opencode-code-view` | дерево файлов, просмотр кода/диффов | M4 (сначала markdown/код) |
| `features/terminal-surface`, `crates/terminal` | Ghostty-VT терминал | M5 (conpty на Windows) |
| `features/history`, `find`, `switcher` | поиск по сессиям, перемотка | M6 |
| `features/settings`, `opencode-ui` темы | настройки, темы | M7 |
| `features/connect`, `mcp`, `models` | провайдеры, MCP | M8 |
| `features/annotations`, `review` | комментарии, ревью | M9 |
| `plugins/*` (Psychoscript JS) | плагины UI | позже: свой plugin API или отказ |
| `apps/browser-engine` (CEF) | встроенный браузер | вне скоупа на старте |
| `opencode-kit` (headless клиент) | HTTP/SSE/WS | заменён нашим `opaline-client` |

Переиспользование headless-крейтов оригинала возможно (описанная в
ARCHITECTURE.md граница), но они тянутся из Rune-воркспейса; поэтому M1
использует собственный тонкий клиент по документированному API, а перенос
логики из `opencode-kit`/`opencode-runtime` делается по мере необходимости
с сверкой поведения.

## 4. API, на который опирается клиент

Из `packages/protocol/src/groups/*` и `packages/schema/src/*`:

- `GET /api/session` (список, курсор), `POST /api/session` (создать),
  `GET/PATCH/DELETE /api/session/:id`.
- `GET /api/session/:id/message` (таймлайн), `POST /api/session/:id/prompt`
  (постановка сообщения), `POST /api/session/:id/interrupt`.
- `GET /api/event` (SSE, все события сервера), `GET /api/info`.
- Авторизация: HTTP Basic, пользователь `opencode`; локация:
  `?location[directory]=...` или заголовок `x-opencode-directory`.
- Порт по умолчанию 4096.

Клиент намеренно терпимый к версиям: неизвестные поля игнорируются,
неизвестные типы сообщений сохраняются.

## 5. Этапы

- **M1 (сделано)**: workspace (`apps/opaline-gui`, `crates/opaline-client`),
  блокирующий клиент (сессии/сообщения/prompt/interrupt/SSE), окно egui с
  сайдбаром сессий, таймлайном, composer, Stop/New/Delete/Connect,
  headless `--probe`, 10 юнит-тестов клиента.
- **M2 (частично сделано)**: инкрементальный рендер потока событий:
  \session.message.content.updated\ применяется к таймлайну на месте
  (fallback на refetch для неизвестных сообщений/битых payload), статусы
  busy/idle по \session.execution.*\, переименование сессии (PATCH).
  Осталось: permissions/forms диалоги, inbox-очередь.
- **M3**: markdown, подсветка кода, diff-виджет.
- **M4**: дерево файлов и открытие файлов в сессии.
- **M5**: терминал (conpty + эмуляция VT).
- **M6**: поиск/переключение сессий, история, inbox.
- **M7**: темы/настройки/локализация.
- **M8**: подключение провайдеров, MCP, модели.

## 6. Тестирование

- Юнит-тесты без сервера: парсинг wire-типов и SSE (`cargo test -p opaline-client`).
- Живой сервер: нужен **V2** сервер OpenCode. Установленный на машине CLI
  1.19.6 (V1) несовместим с V2 API; V2 поднимается из исходников
  (`bun` на машине есть): `bun install` в `opencode-upstream`, затем запуск
  сервера из `packages/cli`. Это следующий шаг интеграционного тестирования.
- GUI: визуальная проверка оператором; `--probe` для headless smoke.

## 7. Правила

1. Никакой зависимости от Rune в Opaline.
2. API-совместимость с V2 сервером; не подменять точность/поведение.
3. Каждый этап компилируется и проходит `cargo test`; не включать
   недоказанные «ускорения» и фиктивные моки.
4. Оригинал используется как референс поведения; при расхождении
   фиксируется, что именно расходится и почему.
