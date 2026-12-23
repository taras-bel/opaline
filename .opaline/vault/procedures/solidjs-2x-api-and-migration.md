---
type: lesson
tags:
- solidjs
- frontend
- agent-skill
- migration
---

# SolidJS 2.x — изменения и миграция (doeixd/solid-skill)

Источники: solid-js-2.x-api-changes-and-best-practices, solid-js-2.x-migration.

## Главные изменения 1.x → 2.x
- `solid-js/web` → `@solidjs/web`; `solid-js/store` → `solid-js`; `solid-js/h/html/universal` → `@solidjs/*`
- `Suspense` → `Loading`; `ErrorBoundary` → `Errored`
- `createResource` убран → `createMemo(async () => ...)` + `Loading`/`isPending`/`latest`/`refresh`
- `startTransition`/`useTransition` убраны → встроенные переходы, `isPending`, `Loading`, оптимистичные примитивы
- `createComputed` убран → split `createEffect` / function-form `createSignal`/`createStore` / `createMemo`
- `Index` → `For keyed={false}` (callback: `item()` accessor, `i` — число)
- `mergeProps` → `merge`; `splitProps` → `omit`; `unwrap` → `snapshot`
- `use:` диррективы → `ref` фабрики; `classList` → `class`; `onMount` → `onSettled`
- `Context.Provider` → контекст как провайдер: `<ThemeContext value="dark">`

## Модель 2.x
- Батчинг микротасковый — setter не обновляет чтения сразу, нужен `flush()` только где настоящая точка сходимости
- `createEffect` теперь split: compute (чтение) + apply (побочный эффект, cleanup из apply)
- Предупреждение на топ-уровневое реактивное чтение в теле компонента
- Запись в сигнал/сторе из отслеживаемой области (memo/compute/effect) бросает в dev — писать через action/обработчик/apply фазу

## async данные
- Читать до `await`, не после; не читать реактивное впервые после `await`
- `Loading` — начальная готовность; `isPending` — повторная загрузка; `latest` — in-flight значение
- Читаемые вычисления — `createMemo`; мутации — `action(...)` + `createOptimisticStore` + `refresh(...)`

Источник: https://github.com/doeixd/solid-skill

Теги: solidjs, frontend, agent-skill, migration