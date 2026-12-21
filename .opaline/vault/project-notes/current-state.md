---
type: lesson
tags:
- status
- roadmap
- handoff
confidence: high
---

# Текущее состояние opaline (handoff 2026-06-05)

## Что закоммичено и работает (свежие срезы, все live-верифицированы на бесплатной gemma4 через DMR)

- `86a840c` — автообнаружение бесплатных локальных провайдеров (DMR/Ollama/llama-server/LM Studio) в настройках GUI; cqs закалён (протухшие локи, порядок проверок)
- `154a3e5` — инструмент `container`: build/run/exec/logs/ps/images/stop/rm, структурные стражи (docker-сокет и ключевые хранилища — отказ, маунты вне workspace — destructive, порты только loopback)
- `38b547f` — `sandbox=true` в shell: kern-боксы, ~100мс тёплый цикл, egress-контур, verbatim-пути чинены в обоих инструментах (`strip_verbatim` во фреймворке)
- `5ae75c3` — семантическая память vault: fastembed multilingual-e5-small, RRF-фьюжн FTS+векторов, фоновый прогрев, поиск никогда не блокируется
- `8eaa7a3` — супервизия драйвера: catch_unwind на границе хода + супервизор-перезапуск + poison-восстановление локов + монитор в desktop. Role::System в середине транскрипта НЕ использовать — выбрасывается адаптерами Anthropic/Gemini
- `3c2398d` — хуки: pre/post-tool, turn-complete; exit 2 блокирует, stderr доезжает до модели дословно. cmd.exe редиректы БЕЗ кавычек

## Очередь (в порядке приоритета пользователя)

1. **M4 остаток**: субагенты (самый большой скачок — параллельные изолированные прогоны), очередь подтверждений GUI, todos для агента, конвейер качества, панель ревью
2. RSCode уровень 2: расширение редактора (панель флота через API opaline)
3. Браузер следующий слой: CDP serve, opaline browser install, vision
4. Мелочи M3: drag-reorder lanes, quick panel, интерактивные терминалы vt.rs, /add-dir

## Операционные факты машины

- GPU пользователя часто занята его инференс-тестами — llama-server НЕ запускать без спроса; бесплатная верификация через DMR: `http://127.0.0.1:12434/engines/v1`, модели `docker.io/ai/gemma4:latest` (быстрая) и `huggingface.co/jackrong/qwopus3.5-9b-coder-gguf:Q4_K_M`
- RSCode установлен в `%LOCALAPPDATA%\Programs\RSCode\` — детекция работает
- `.tools/rscode*` в репо — дубль ~400МБ, пользователь может удалить, сам не трогать
- Docker зоопарк libr4 пользователя — не трогать никогда

## Review panel landed (2026-12-20)

`opaline review` CLI: runtime-orchestrated multi-specialist panel — 5 specialists in parallel + optional outside voice (--outside-base-url/--outside-model), evidence gate in deterministic code, lossless quote-keyed dedup, true-line derivation from diff positions. Report in `.opaline/reviews/`. Measurement on 5-seeded-bug fixture (preregistered): panel 5/5 exact lines vs single-pass control 4/5 all lines drifted — machinery lessons in AGENTS.md "Review panel operational facts".

## MCP + vision + browser-install landed (2026-12-20 вечер)

- MCP stdio client (`opaline-tools::mcp_client`): любой MCP-сервер монтируется как namespaced тулсы `mcp_<server>_<tool>`, конфиг `.opaline/mcp.json` (workspace перекрывает user-level). Live-verified: obscura 38 тулс, stateful navigate→markdown. Агент реально браузерил и извлекал контент
- Vision-канал: `ToolOutput.images` → синтетическое user-сообщение с image-parts после tool result. **DMR gemma4 vision-capable — бесплатное локальное зрение верифицировано** (цвета с canvas, невидимые в DOM). `browser_screenshot(return_image=true)` opt-in; MCP image parts ездят всегда
- `opaline browser-install` — установка/апгрейд obscura с --version-пробой
- drive() сам обеспечивает session row (INSERT OR IGNORE) — FK silent-death закрыт структурно
- Находка: модель предпочитает native тулсы MCP-эквивалентам; ценность MCP — stateful-сессии (click/type), не дублирование

## НОВОЕ ГЛАВНОЕ НАПРАВЛЕНИЕ: opendesign и opengame — СТРОИТЬ как продукты

Решения пользователя (2026-12-20): **внутри opaline монолитом** (новые крейты в workspace), **свой нативный GUI** для каждого (заморозка касается только старого GUI opaline!), **широко сразу** (галереи, системы, публикация — не минимальные циклы). Оригиналы в research/: open-design (Electron+TS, design systems/templates/skills/studio) и nexu-io__opengame (TS, 25 шаблонов игр, ремикс-пайплайн, плейтест, публикация на 9 платформ). Легаси-семя: apps/opaline-gui/src/design.rs (egui, harvestable доменная модель — rect/text canvas, token parsing, export html/json). cpui — хаус-фреймворк для нативных GUI.

## Queue after this slice

1. Review panel GUI surface — reports list + detail view in desktop; fleet ship-path integration (review before PR)
2. Larger-fixture measurement (small dense fixture understates the panel delta — single-pass degrades with diff size)
3. RSCode level 2: editor extension (fleet panel via opaline API)
4. Browser next layer: CDP serve, opaline browser install, vision integration
5. M3 minors: drag-reorder lanes, quick panel, interactive terminals vt.rs, /add-dir

## Freehand + NOCA adoptions (2026-12-21)

Три коммита, всё верифицировано без моделей (GPU занята — дисциплина держится):

- `31f7dc4` — Freehand: метр строка каждой итерации (ctx pressure % — модель не управляет тем, чего не видит), срединное усечение cap_output 60/40 (концы несут выводы), transcript self-editing как opt-in — `.opaline/transcript-<session>.json`, sha256-детекция, структурная валидация парности tool call/result, tail-preservation, revert на last_good при 400. `--profile freehand` = shell-only + минимальный промпт для честного A/B когда GPU освободится. КЛЮЧЕВАЯ ЛОВУШКА: запись проекции — pre-call после адопта, НИКОГДА в конце итерации (затирает правку в полёте).
- `3c4d26b` — NOCA uncertain_call_id: мутирующий вызов, прерванный mid-flight, несёт «MAY OR MAY NOT have taken effect — verify»; осиротевшие вызовы батча получают честные "never executed" результаты (парность = отсутствие 400 на следующем completion). auto-compaction выключен в freehand-профиле — два садовника на одном участке.
- `4533dd0` — ModelRetry в панели ревью: parse_findings_with_reason, одна коррекция с точным именем дефекта, ретраи в отчёте как калибровочный сигнал.

НЕ перенято (причины в AGENTS.md): planner/assessor архитектура, resource-conflict scheduling, replacement-plan validation.

ПАРКОВКА до освобождения GPU: A/B замер freehand vs standard профиля; дизайн-конвейер третья подтверждающая итерация (две починки — turn-discipline и vision-судья — не подтверждены вживую!).
