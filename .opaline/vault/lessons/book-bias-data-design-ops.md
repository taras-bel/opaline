---
type: lesson
tags:
- ddia
- complexity
- production
- reliability
- design
confidence: high
---

# Книжные bias-правила: DDIA + Philosophy of Software Design + Release It!

Источник: ciembor/agent-rules-books nano-дистилляции.

## DDIA (Kleppmann) — данные и распределённость

Bias: скрытые data-контракты — всё равно контракты.

- Для каждого важного изменения данных явно: source of truth, consistency expectation, durability point, visibility point, retry semantics, evolution path
- Кэши, индексы, проекции, search-копии, денормализация, materialized views = derived data: staleness, lag, repair, rebuild-пути
- Retried/replayed/queued/stream работа — идемпотентна или транзакционна; «exactly-once» без доказательства — отвергать
- Схемы/энкодинги/API/сообщения/ивенты — версионированные контракты, переживающие old code, old data, rolling upgrades, in-flight сообщения
- Распределённая неопределённость по умолчанию: краши, partial writes, таймауты, дубликаты, reordering, stale реплики, clock error, unknown success
- Локи/leases/leadership → определить fault model, quorum/семантику сессий, stale-authority, fencing

## A Philosophy of Software Design (Ousterhout) — сложность

Bias: работающий код, мелкие куски, привычные обёртки ≠ простота.

- Оптимизировать cognitive load и локальную понятность, НЕ короткие файлы/меньше строк/умную компактность
- **Глубокие модули**; отвергать wrappers/layers/helpers/facades, не скрывающие реальную сложность
- Прячем волатильные решения в один владеющий модуль
- Интерфейсы caller-centered и семантические; staged API, флаги, setup-последовательности, утечка механизма — редизайн границы
- Изменение «неудобно» или разъезжается широко → чинить ownership/абстракцию, а не тактические костыли
- Сложность (паттерны, фреймворки, exception paths) — только при evidence
- Имена и комментарии = сигналы дизайна: трудно назвать, длинные комменты, ревьюеры удивлены → дизайн-проблема

## Release It! (Nygard) — production survivability

Bias: семантика отказов, поведение под перегрузкой, изоляция, recovery, диагностика — ПРОЕКТИРУЮТСЯ, не обнаруживаются после релиза.

- Зависимости/очереди/кэши/таймауты падают медленно, частично и дольше ожидаемого
- Видимый отказ + blast-radius limits + load shedding + сохранение core-сервиса > happy-path элегантность
- БАУНДИТЬ всё: outbound-вызовы, ожидания, ретраи, очереди, пулы, кэши, логи, result sets, пейлоады
- Retry только safe + bounded + backoff/jitter; никогда permanent failures; ретраи не стекать в штормы
- Circuit breakers, bulkheads, fast failure, отдельные пулы, degraded modes, детерминированный cleanup
- Чеклист: bounded? retry дисциплинирован? отказ изолирован? нагрузка контролируема? данные валидированы? observable? recoverable? stoppable?

Связано: [[lessons/engineering-bias]], [[procedures/security-hardening]], [[procedures/legacy-code-loop]]