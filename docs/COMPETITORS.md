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

Высокая ценность, серверный API уже есть:

1. **Diff review с принятием/отклонением правок.** Сделано: вкладка Review
   с per-hunk чекбоксами, применением решений к файлу через `fs.write`
   (отклонённые хунки откатываются), комментариями и отправкой их агенту.
   Осталось: комментарии к строкам и per-file revert через git.
2. **Git-действия из UI.** Сервер отдаёт статус/diff/ветки, но не stage/commit.
   Stage/commit/push можно выполнять через `session.shell` (или наш PTY) с
   подтверждением команды и показом вывода. Плюс «AI commit message» через
   агента.
3. **Kanban-доска сессий.** Локальная доска (Backlog/Ready/Running/Waiting/
   Review/Done) поверх статусов `session.execution.*`; drag&drop, сохранение
   в `%APPDATA%\opaline\board.json`, клик открывает сессию. Даёт обзор,
   которого сейчас нет.
4. **Needs-attention / inbox центр.** Сейчас inbox только у открытой сессии;
   нужен глобальный список «ждёт ответа» (permissions, forms, inbox) по всем
   сессиям с переходом в одну.
5. **Уведомления.** События `permission.asked`/`form.created`/execution end →
   звук/тост/бейдж (Windows taskbar, macOS dock). Просто и очень заметно.
6. **Session lifecycle.** Fork, revert stage/commit, compact, archive,
   resume-after-restart (запомнить последнюю сессию и сервер в настройках).
7. **MCP-панель.** `/api/mcp`: список серверов, connect/disconnect, ресурсы.
8. **Live-обновление файлов.** `fs.watch` + событие `filesystem.changed`
   вместо ручного Refresh; перечитывать открытую вкладку.
9. **Image preview в транскрипте.** Вложения показываются как чипы, но не
   как картинки (`image` crate + текстура egui).
10. **Command palette** (Ctrl+Shift+P) с командами приложения, а не только
    поиском файлов; persistent layout/настройки в JSON.

Средняя ценность:

11. Handoff: создать новую сессию с промптом, собранным из контекста текущей
    (у нас уже есть экспорт навыка).
12. Compare mode на несколько сессий (сейчас две) и «арена»: один промпт
    нескольким моделям.
13. Задачи: локальный `tasks.md` на сессию, который агент правит через обычные
    файлы (взамен отдельного трекера).
14. Subagent-дерево с realtime статусами на canvas/доске.
15. Provider connect (модели и ключи) через `/api/provider`/`/api/credential`.

Низкая ценность или вне слоя клиента:

- удалённые агенты по SSH, мобильный компаньон, облачные background-агенты —
  это инфраструктура, не GUI;
- встроенный браузер/CEF, офисные превью, голосовая диктовка;
- плагины Psychoscript (чужой формат) — лучше свой минимальный plugin API
  позже;
- kanban с GitHub Issues/PR синхронизацией требует git-remote интеграции,
  которую сервер пока не даёт напрямую.

## 4. Рекомендуемый порядок

1. Diff review (accept/reject + комментарии) — закрывает главный цикл.
2. Kanban-доска + notifications + глобальный needs-attention.
3. Git stage/commit через shell с подтверждением.
4. MCP-панель, live-файлы, image preview.
5. Command palette, persistent settings, handoff/arena.

Каждый шаг делается против живого V2 сервера там, где это серверное, или
snapshot/юнит-тестами для чистого UI.
