---
type: procedure
tags:
- swift
- swiftui
- ios
- apple
- concurrency
confidence: high
---

# Swift/SwiftUI: ревью и лучшие практики (twostraws)

Источник: twostraws/SwiftUI-Agent-Skill (6.8k⭐, Paul Hudson) + AvdLee/SwiftUI-Agent-Skill (4k⭐) + twostraws/Swift-Agent-Skills (каталог, 3.2k⭐) + Dimillian/Skills (swift-concurrency-expert, swiftui-performance-audit и др.).

## Ревью-процесс (11 шагов, progressive disclosure)

Грузить ТОЛЬКО релевантные reference-файлы при частичном ревью:
1. Устаревшие API (references/api.md)
2. Views/modifiers/animations оптимально (views.md)
3. Data flow (data.md)
4. Навигация (navigation.md)
5. Дизайн по Apple HIG (design.md)
6. Resizability: ресайз окон, iPad multitasking (resizability.md)
7. Accessibility: Dynamic Type, VoiceOver, Reduce Motion (accessibility.md)
8. Локализация (localization.md)
9. Performance (performance.md; performance-plus.md — только для глубокого ревью по запросу)
10. Быстрая валидация Swift (swift.md)
11. Гигиена кода (hygiene.md)

## Ядро

- Репортить только настоящие проблемы — не nitpick и не выдумывать
- Устаревшие API включать в находки; при feature-работе делать запрошенное + предлагать модернизацию ОТДЕЛЬНО, не применять без спроса
- Проверять deployment target проекта до version-specific советов; новые API — только при поддержке таргетом или в `#available`
- Swift 6.4+, modern Swift concurrency (`async/await`, actors, структурированная конкурентность)
- SwiftUI-разработчик хочет избегать UIKit, если не просили
- НЕ вводить third-party фреймворки без спроса
- Разные типы — в разные файлы; структура папок по фичам

## Формат вывода

По файлам: файл+строки → нарушенное правило → before/after. Файлы без проблем скипать. Финал — приоритизированная сводка самых влиятельных изменений.

## Связанное (Dimillian/Skills)

swift-concurrency-expert, swiftui-performance-audit, swiftui-view-refactor, swiftui-liquid-glass, bug-hunt-swarm (роевой дебаг), review-and-simplify-changes, orchestrate-batch-refactor.

Связано: [[procedures/code-review-loop]], [[procedures/performance-optimization]]