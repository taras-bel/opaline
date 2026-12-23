---
type: procedure
tags:
- sql
- database
- n+1
- explain
- migrations
- pdlc
- testing
confidence: high
---

# SQL/БД и безопасные миграции (kanfu-panda/pdlc-skills)

Источник: kanfu-panda/pdlc-skills — Autonomous convergence + PDLC state machine (exit codes, не слова модели).

## Главный bias

«Сказал модель, что всё ок» не считается. Каждый этап — реальные exit codes команд, state machine на диске, проверка до перехода к следующему этапу.

## Базы данных (MySQL / PostgreSQL)

**N+1 и индексы**:
- Проверить query count на N и 2N строках: count не должен расти пропорционально (N+1 → тесты красные, состояние не продвигается)
- EXPLAIN (JSON) — полные сканы таблиц, whole-index scans, big sorts, **отсутствие индекса на колонке джойна**, несоответствие типов/кодировок (SHOW WARNINGS 1739), fan-out при SUM, функции на колонке, leading-wildcard LIKE, глубокий OFFSET
- Кварийно: медленный список/запрос — логи медленных запросов, ранжирование по суммарному времени (Top N)

**Миграции (безопасность)**:
- Движущиеся изменения: non-blocking index builds, ALGORITHM=INSTANT, CONCURRENTLY, lock timeouts
- Колонки дропать только через два релиза
- Общий принцип: Read-only, никаких соединений с БД из скиллов

**Блокировки/дедлоки**: анализ InnoDB STATUS / error log / PG лога — обе стороны дедлока с выражениями и лок- wait, длинные транзакции

**Связано с**: [[procedures/performance-optimization]] (measure first), [[procedures/systematic-debugging]] (недетерминированные баги из гонок), [[procedures/lang-java]] (JFR/async-profiler для JVM)

## PDLC / Loop methodologia (кратко)

- PRD → Design → TDD (красный тест FIRST) → Implement → Review → Ship; Release = только человеческое решение
- PRD хранит performance как числа, design — каждую	query с фильтрами/сортировкой/ожидаемым количеством строк/индексом/количеством запросов
- Качество: явная матрица core_flow → E2E тест; PRD-реконциляция (драйфт списка flows = красный свет); «не измеряется» = «не измеряется», never «passing»
- State machine на диске; undefined → «can't tell», никогда не врать о статусе

Связано: [[procedures/documentation-and-adrs]] (ADR lifecycle), [[preferences/rewrite-policy]] (тесты 1:1 поведения), [[lessons/verification-before-completion]] (exit codes, не слова)