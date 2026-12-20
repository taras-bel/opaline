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
