# Похожие проекты и что ещё реализовать в Opaline

Срез на 17.12.2026. Источники: поиск по GitHub (enowx, Nimbalyst, Prometeu,
Alethe, supermux, Exegol, Agent Workspace, Hangar, Code Bar, Clave, 1Code,
Agetor, dev-3.0, Parallel Code, pando, Kanban Code, agent-deck, Kvistcode,
Forest), плюс ранее скачанные Helmor / OpenCove / OpenDesign. Все они решают
одну задачу: «один человек + много параллельных CLI-агентов», и у большинства
набор возможностей совпадает.

## 1. Общий знаменатель конкурентов

| Возможность | Как часто встречается | Что это значит |
|---|---|---|
| Параллельные сессии в отдельных git worktree | почти у всех | изоляция рабочих копий агентов |
| Kanban-доска сессий/задач (Backlog → Running → Waiting → Review → Done) | Nimbalyst, Agetor, dev-3.0, Kanban Code, Helmor, OpenCove | очередь работы и статус каждого агента одним взглядом |
| Diff review: per-hunk accept/reject, комментарии в агенту | Nimbalyst, Prometeu, Parallel Code, Code Bar, Kvistcode, Forest, pando | главный цикл «агент сделал → я проверил → отправил правку» |
| Git-панель: stage, commit (AI-сообщение), merge, PR, CI | Clave, Code Bar, Kvistcode, Forest, Nimbalyst, 1Code | среда без выхода в терминал |
| Статус агента (idle / running / waiting / error) + «нужен ответ» | Exegol, Alethe, Agent Workspace, Code Bar, Hangar | не терять, кто чего ждёт |
| Notifications / dock badge / звук | Forest, Code Bar, Kanban Code, Exegol | узнать, когда агент ждёт |
| Inbox / очередь «needs attention» | Exegol, Agent Workspace, Helmor | обработать все ожидания подряд |
| Terminal (PTY) с persistent scrollback | Alethe, Exegol, Forest, Code Bar, pando | настоящая оболочка рядом |
| Compare / arena: один промпт нескольким агентам | Kvistcode, Parallel Code, Helmor | выбрать лучший ответ |
| Handoff между агентами/сессиями | Alethe, agent-deck, Kvistcode | передать контекст без копипаста |
| MCP-серверы и skills как общие ресурсы | Alethe, Hangar, supermux, Nimbalyst | инструменты агента в одном месте |
| Task tracking (агент и человек редактируют одни задачи) | Nimbalyst, Parallel Code, dev-3.0 | работа не только чат |
| Persistent layout / templates / command palette | Exegol, Hangar, Alethe | среда между запусками |

## 2. Что у Opaline уже есть

- Сессии: список, дерево по `parentID`, поиск, переименование, удаление,
  экспорт JSON и «навыка».
- Параллельные изолированные сессии в git worktree (создание через API).
- Чат с потоковым обновлением, Stop/Interrupt, вложения изображений и файлов
  (data URL), Markdown-рендер ответов, подсветка кода.
- Context usage, стоимость и токены сессии.
- Файлы: дерево, просмотр, редактор, быстрый поиск (Ctrl+P), Git-статус и diff.
- Терминал: собственный VT-экран с SGR-цветами поверх PTY WebSocket.
- Approvals (permission once/always/reject) и формы агента.
- Inbox-очередь (просмотр/отмена), выбор модели и агента.
- Сравнение двух сессий, журнал событий, canvas-воркспейс, дизайн-воркспейс,
  тема, snapshot-тесты UI.

## 3. Чего не хватает (ранжировано)

Состояние на 18.12.2026 (подробный разбор — `REVIEW-2026-12.md`):

Высокая ценность, серверный API уже есть:

1. **Diff review с принятием/отклонением правок.** Есть: вкладка Review
   с per-hunk чекбоксами, применением решений к файлу через `fs.write`
   (отклонённые хунки откатываются, перед записью делается локальный бэкап),
   комментариями и отправкой их агенту. Осталось: комментарии к строкам и
   per-file revert через git.
2. **Git-действия из UI.** Сервер отдаёт статус/diff/ветки, но не stage/commit.
   Подтверждено живым probe: `/api/shell` может выполнить команду и отдать
   вывод. Осталось: диалог stage/commit/push с подтверждением и показом вывода,
   плюс «AI commit message» через агента.
3. **Kanban-доска сессий.** Локальная доска (Backlog/Ready/Running/Waiting/
   Review/Done) поверх статусов `session.execution.*`, drag&drop, сохранение
   в `%APPDATA%\opaline`, клик открывает сессию.
4. ~~**Needs-attention / inbox центр.**~~ Есть: глобальный список из событий
   `permission.asked`/`form.created` с переходом в сессию и toast. Точнее станет
   с `GET /api/permission/request` и `GET /api/form` при старте.
5. **Уведомления ОС.** Toast есть; звука/бейджа taskbar/dock нет.
6. **Session lifecycle.** Fork и handoff есть; revert stage/commit, compact,
   archive, resume-after-restart (частично: последняя сессия восстанавливается)
   ещё нет.
7. ~~**MCP-панель.**~~ Есть: список, статус, connect/disconnect.
8. ~~**Live-обновление файлов.**~~ Есть: `fs.watch` + `filesystem.changed`,
   открытая вкладка перечитывается, кроме редактируемой.
9. ~~**Image preview в транскрипте.**~~ Есть: `data:` URL декодируется в
   egui-текстуру с кэшем.
10. **Command palette** (Ctrl+Shift+P) с командами приложения; persistent
    настройки уже есть.

Средняя ценность:

11. ~~Handoff~~ Есть (новая сессия с дистиллированным промптом).
12. Compare mode на несколько сессий (сейчас две) и «арена»: один промпт
    нескольким моделям.
13. Задачи: локальный `tasks.md` на сессию, который агент правит через обычные
    файлы (взамен отдельного трекера).
14. Subagent-дерево с realtime статусами на canvas/доске.
15. Provider connect (модели и ключи) через `/api/integration`/`/api/credential`.
16. Панели навыков и памяти (`/api/skill`, instruction entries, Reference).

Низкая ценность или вне слоя клиента:

- удалённые агенты по SSH, мобильный компаньон, облачные background-агенты —
  это инфраструктура, не GUI;
- встроенный браузер/CEF, офисные превью, голосовая диктовка;
- плагины Psychoscript (чужой формат) — лучше свой минимальный plugin API
  позже;
- kanban с GitHub Issues/PR синхронизацией требует git-remote интеграции,
  которую сервер пока не даёт напрямую.

## 4. Рекомендуемый порядок

1. ~~Diff review (accept/reject + комментарии)~~ — сделано.
2. ~~Notifications/needs-attention~~ (toast есть; ОС-уведомления позже).
3. Kanban-доска и command palette.
4. Git stage/commit через shell с подтверждением.
5. ~~MCP-панель, live-файлы, image preview~~ — сделано.
6. Skills/Memory панели, session lifecycle (compact/revert/archive).
7. Граф знаний (см. `REVIEW-2026-12.md` §6).
