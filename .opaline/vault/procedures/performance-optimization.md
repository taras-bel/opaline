---
type: procedure
tags:
- performance
- profiling
- measurement
- optimization
confidence: high
---

# Performance Optimization: measure first

Источник: addyosmani/agent-skills performance-optimization.

## Ядро

Оптимизация без измерения = гадание = преждевременная оптимизация = сложность без выигрыша. НЕ оптимизировать без evidence проблемы.

## Workflow

```
1. MEASURE  → baseline на реальных данных
2. IDENTIFY → реальный боттleneck (не предполагаемый)
3. FIX      → конкретный боттleneck
4. VERIFY   → перемерить; keep или revert
5. GUARD    → мониторинг/тесты против регресса
```

## Измерение — оба подхода

- **Synthetic** (Lighthouse, perf-профилировщики): контролируемые условия, воспроизводимо; для CI-регрессий
- **RUM** (реальные юзеры): валидирует, что фикс реально улучшил UX

## Web-таргеты (Core Web Vitals)

| Метрика | Good | Poor |
|---|---|---|
| LCP | ≤ 2.5s | > 4.0s |
| INP | ≤ 200ms | > 500ms |
| CLS | ≤ 0.1 | > 0.25 |

## Типовые боттlenecks

N+1 запросы, ненужные ре-рендеры, неограниченные выборки, отсутствие индексов, большие пейлоады, блокирующие ресурсы. Профиль сначала — не предполагать.

Применять: бюджеты в спеке, репорты о медлительности, подозрение на регресс, большие данные/трафик. Для нашего стека ([[preferences/allowed-languages]] — Rust/C++/etc.) особенно: профилировщик (perf, tracy, criterion) → фикс → бенч до/после.

Связано: [[procedures/systematic-debugging]], [[lessons/verification-before-completion]]