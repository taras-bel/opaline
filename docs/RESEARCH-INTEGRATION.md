# Что из скачанных репозиториев внедрять в Opaline

Corpus: 31 репозиторий из присланных ссылок, shallow-клоны в `research/`
(git-ignored, ничего из них не запускалось). Ниже триаж: что относится к
нативному GUI-клиенту агентов, что взято как идея и что к делу не относится.

## Статус внедрения

| Внедрено | Источник идеи | Что сделано |
|---|---|---|
| Сессии в git worktree | Helmor | `+ Worktree` создаёт worktree через API сервера и открывает сессию в нём; live-тест create/list/remove |
| Индикатор контекста сессии | context-mode, TokenEconomizer | полоса `used / limit` из `session.contextUsage` (fallback на оценку), обновление при открытии сессии |
| Дерево сессий (паренты/субагенты) | PiBot, awesome-codex-subagents, dsh-superagent | сайдбар строит иерархию по `parentID`, сироты и циклы безопасно рендерятся корнями |
| Поиск по сессиям | Trilium, memos (поиск в списках) | фильтр по заголовку в сайдбаре |
| Мультимодальный ввод | VisionPsy2 (QVAC), как «видеть» | drag&drop файлов и изображений в окно, inline `data:` URL вложений в prompt, чипы в composer и в user-сообщениях, live-тест через inbox без запуска агента |
| Дизайн-воркспейс | OpenDesign (nexu-io) | Rust-версия как вкладка Design внутри Opaline: парсинг design-tokens.json / tokens.css / DESIGN.md, canvas с rect/text (перемещение, инспектор, цвета), палитра токенов, экспорт HTML/JSON, «Send to agent» и сохранение design.html/json в workspace через fs.write |

### VisionPsy2: что это и где она реально работает

Из блога на Hugging Face: `qvac/VisionPsy2-850M` и `-490M` — это
image-text-to-text VLM на Qwen3.5-0.8B, Apache 2.0, веса в safetensors и **GGUF для
llama.cpp**. То есть модель запускается в llama.cpp/vLLM/Transformers, а не
внутри GUI-клиента. Opaline внедряет свою половину: передаёт изображения и
файлы агенту через `PromptInput.FileAttachment` (`data:` URL до 20 MB),
показывает вложения и поддерживает inbox-очередь.

Чтобы модель действительно «видела» локально:

1. Скачать GGUF (`qvac/VisionPsy2-850M-GGUF`) и запустить в llama.cpp
   (`llama-server --mmproj ...` для мультимодального проектора).
2. В OpenCode-сервере подключить провайдера с OpenAI-совместимым endpoint
   этого сервера (config `providers`), выбрать модель у сессии.
3. Opaline отправляет изображение вместе с промптом — модель получает его
   на сервере.

Этот путь не проверен нами вживую (веса не скачивались), поэтому не считается
измеренным результатом; кодовая часть (вложение → сервер → inbox) проверена. 

## Релевантные: стоит развивать

| Репозиторий | Стек | Идея для Opaline | Вердикт |
|---|---|---|---|
| DeadWaveWave/opencove | TS/React | бесконечный 2D-холст: агенты, терминалы, задачи и заметки как карточки | **Следующий UI-крупный пункт**: canvas-режим в egui (pan/zoom, drag карточек, persisted layout). Концепт переносим, код нет |
| dohooo/helmor | TS + Rust | локальная мастерская оркестрации агентов: изолированные worktree, сравнение, публикация | Уже внедрено worktree-сессии. Дальше: сравнение сессий и one-click commit/push из UI (через серверные tools) |
| Hmbown/CodeWhale | Rust + TS | нативный coding agent с desktop и terminal UI | Изучать UX терминала/лейаута; собственный агент у нас не нужен — у Opaline сервер OpenCode |
| mksglu/context-mode | TS/mjs | вынесение тяжёлого tool-output из контекста, локальное хранение | Уже видим context usage. Дальше: сворачивание длинных tool-output с «показать полностью» из локального источника |
| microsoft/TokenEconomizer | Python | экономия контекста на основе прошлых сессий | Концепция отображения стоимости/контекста. Внедрять сам алгоритм не в клиенте |
| DEEIX-AI/cpui | Rust | CPU-рендер нативных GUI без GPU | Мы на egui: сравнить подход полезно для low-end режима, но переезд не оправдан |
| AtomicBot-ai/atomic-agent | TS/React | local-first agent с браузером, памятью между сессиями | Концепт «память между сессиями»: у нас сервер хранит сессии; можно UI для памяти/настроек |
| w01fb0ss/PiBot | TS/React | команда агентов с ролями, группами и approvals | Идеи: роль-бейджи у сессий, approvals; approvals у сервера уже есть (forms/permissions) |
| inferstep/ATLAS | Python | локальный агент с verify-loop | Идея отображения цикла plan→verify в таймлайне; реализация не переносится |
| deepseek-ai/dsh-superagent-prototype | TS | координатор множества агентов по Issues/PR | Идея множественных сессий к одному проекту; у нас это worktree-сессии |
| kunchenguid/gnhf | TS | ralph-style автономный цикл с логом итераций | Идея: панель «итерации агента» с логом; низкий приоритет |
| Graphify-Labs/graphify | Python | граф знаний по кодовой базе | Возможно позже как панель навигации по коду; тяжёлый Python-рантайм, не сейчас |
| FullFileStudio | Kotlin/C++ | изоляция парсинга тяжёлых файлов в отдельном процессе + SharedMemory | Архитектурная идея для будущего просмотрщика файлов: тяжёлый парсинг вне GUI-потока |
| samtools/agent handover | Python/Rust/Swift | превращение рабочих процессов в переносимые навыки | Идея экспорта «навыка» из сессии; вне ядра |
| t8y2/dbx | TS/Rust/Go | GUI для 100+ баз данных | Не наша область; разве что как референс таблиц/виртуальных списков |
| usememos/memos, TriliumNext/Trilium, dorylab/dory | Go/TS | заметки и data-workspace | Только идеи поиска/списков; сам функционал не внедряем |

## Нерелевантные Opaline

| Репозиторий | Почему нет |
|---|---|
| VoltAgent/awesome-codex-subagents | каталог `.toml` субагентов; данных для UI нет |
| Deborah/AgentHandover (см. выше) | не ядро клиента |
| SamuelZ12/research-sources, Thysrael/Horizon, firecrawl/firecrawl | web-поиск/скрейпинг/новости, не GUI агента |
| design-extract, GSAP | веб-дизайн и JS-анимация; наш UI — нативный egui |
| gpu-unlock, gpu-unlock-ada | взлом лимитов GPU на Linux; не наш проект и не наш платформенный путь |
| awesome-chatgpt-trading | торговые промпты/стратегии |
| NtWarden | Windows-инструментарий на ImGui+DX11 с драйвером; другая задача |
| witr | трассировка процессов/TUI; не относится к клиенту агента |
| fast-anything | переписывание медленных функций через агентов; инструмент, не компонент |
| gstack | набор скиллов агента |
| dory, dbx, memos, Trilium | отдельные приложения |
| design-extract | извлечение дизайн-токенов сайта |

## Как «внедрять по максимуму» без вреда

Правило: переносить **механизм**, а не чужой продукт. Каждый кандидат проходит:

1. Есть ли у нас уже эквивалент в OpenCode-сервере или в egui?
2. Это идея UX/алгоритма или целая зависимость? Зависимости JS/Python/Android в
   Rust-GUI не тянутся.
3. Можно ли проверить на живом V2 сервере или юнит-тестом без моков?
4. Не меняет ли перенос точность/поведение агента (только представление)?

Порядок следующих работ:

1. Canvas-режим (OpenCove): карточки сессий/терминалов на 2D-холсте.
2. Сравнение сессий и публикация из UI (Helmor).
3. Approvals/forms и очередь inbox (PiBot, OpenCode API).
4. Сворачивание tool-output + локальная панель деталей (context-mode).
5. Панель итераций автономного цикла (gnhf), граф кода (Graphify) — позже.


## OpenDesign (добавлен позже, nexu-io/open-design)

Оригинал: Apache-2.0, Electron+TS приложение с design-системами (`design-systems/<id>/`
с `DESIGN.md`, `design-tokens.json`, `tokens.css`, `components.html`), шаблонами
(`design-templates/<id>/SKILL.md` + `example.html`) и агентскими skills.
Клон для изучения: `research/open-design`.

Наша версия переписана на Rust и живёт внутри Opaline как вкладка **Design**
(без отдельного названия), в `apps/opaline-gui/src/design.rs`:

- модель документа: canvas, элементы rect/text (позиция, размер, цвет, радиус,
  текст, шрифт), z-order, hit-test, перемещение с клампингом;
- дизайн-система: разбор `design-tokens.json` (od-design-tokens/v1),
  `tokens.css` (CSS custom properties) и `DESIGN.md` (hex-цвета + Families),
  палитра с применением цвета к выбранному элементу;
- экспорт: standalone HTML-артефакт и компактный JSON;
- интеграция с агентом: «Send to agent» кладёт HTML-спецификацию в composer,
  «Save design.html/json» пишет файл в workspace через `fs.write`.

Что из оригинала пока не перенесено: их каталог из 150+ готовых design systems
(мы читаем любую локальную систему того же формата), HTML-превью артефактов
(нужен браузерный рендерер), Figma-импорт, совместная работа и skills.

## Вторая пачка (17.12.2026)

Клоны в `research/`: wprs, autopilot, awesome-gamedev-agent-skills, opengame, baguette
(плюс ранее скачанный design-extract). Polyfork - сайт, не репозиторий.

| Репозиторий | Что это | Вердикт для Opaline |
|---|---|---|
| cullenwebber/wprs | WordPress, переписанный на Rust | **Не относится**: веб-CMS, не клиент агента. Разве что общий референс Rust-веб-архитектуры |
| ramenvr/autopilot | автономный агент тестирования игр (UE5/Unity/Godot) | **Не относится**: доменный агент; идея памяти между запусками интересна, но это работа сервера/агента, не GUI |
| Polyfork | 3200 3D-моделей через MCP | **Не наш слой**: MCP-сервис, которым агент может пользоваться; встраивать в GUI нечего |
| gamedev-skills/awesome-gamedev-agent-skills | 79 скиллов для геймдева | **Не наш слой**: скиллы живут на сервере OpenCode; Opaline их только отображает при желании |
| nexu-io/opengame | студия разработки игр агентами | **Концепт**: sibling OpenDesign; идея шаблонов проекта и мультиагентной панели, реализовывать не сейчас |
| tddworks/baguette | headless-управление iOS-симуляторами и Android-эмуляторами | **Инструмент разработки**, не фича продукта: пригодится для тестирования мобильной сборки Opaline (см. BUILD.md), в GUI не встраивается |
| Manavarya09/design-extract | извлечение дизайн-системы сайта | **Внедрено частично**: импорт токенов из HTML страницы в Design-вкладку (CSS-переменные из <style> и style=, hex-цвета; без fetch связанных CSS и без Playwright-рендеринга) |

Итог: из второй пачки к Opaline прямо относится только design-extract; остальное либо не тот слой
(сервер/MCP/скиллы), либо отдельные продукты (CMS, тестировщик игр, ферма устройств).
