---
type: lesson
tags:
- solidjs
- frontend
- agent-skill
- reactivity
---

# SolidJS 1.x — best practices (doeixd/solid-skill)

Источник: solid-js-1.x-best-practices-and-api. Идиоматичный Solid 1.x.

## Модель
Компонент запускается один раз (setup). Реактивный трекинг — когда сигнал/prop читается внутри JSX, createMemo, createEffect. Если чтение случилось вне tracked-области — не будет жить. Props реактивны по умолчанию — сохраняйте геттеры, не деструктурируйте.

## Примитивы по приоритету
1. createSignal — скалярное локальное состояние (count() / setCount())
2. createMemo — кэшируемое вычисляемое (только чтение, не efectos)
3. createStore — вложенное состояние, property-level реактивность (store.user.name)
4. createResource + Suspense — async данные
5. createEffect — только побочные эффекты (DOM, браузер, логирование), onCleanup
6. Show / For / Index — управление потоком UI
7. splitProps / mergeProps — переформ props без потери реактивности
8. Context — только общие скрытые значения

## Антипаттерны
- Деструктуризация props (ломает геттер) → props.name или splitProps
- createEffect для синхронизации состояния → createMemo / derived fn
- .map() в JSX для списков → For (сохраняет идентичность)
- Тернарный оператор для условий → Show
- Früher return в компоненте → Show/Switch в JSX
- className/htmlFor → class/for
- style={{color:'red'}} (camelCase) → style={{'font-size':'14px'}}
- render(<Comp/>) без стрелочной ф-ции в тестах → render(() => <Comp/>)
- Эффекты/мемо без владельца в тестах → createRoot / renderHook

## Тестирование
Vitest + Solid плагин, browser mode для веб-компонентов/Shadow DOM, MemoryRouter для роутера, свежий QueryClient на тест, очистка IndexedDB/localStorage.

Инструмент: eslint-plugin-solid.

Источник: https://github.com/doeixd/solid-skill

Теги: solidjs, frontend, agent-skill, reactivity