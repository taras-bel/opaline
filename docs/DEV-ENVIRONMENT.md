# Opaline как готовая среда разработки

Цель: Opaline — не чат с агентом, а рабочее место, где агент, файлы, терминал,
git, approvals, заметки и несколько параллельных сессий живут в одном окне.
Источник возможностей — API OpenCode V2 сервера (уже проверенный на живом
сервере) плюс локальное состояние GUI. Идеи из скачанных репозиториев
используются как UX-механизмы, а не как зависимости.

## Архитектура окна

```
┌ top bar: server · directory · password · status ─────────────────────────────┐
├ sidebar ────────────┬ center ────────────────────────────┬ files panel ──────┤
│ sessions (tree)     │ tab bar: Chat | file1 | diff1 ...  │ directory tree    │
│ + New / + Worktree  │                                    │                   │
│ search              │ Chat: transcript + composer       │                   │
│                     │ File: monospace viewer             │                   │
│                     │ Diff / Permission / Canvas ...     │                   │
└─────────────────────┴────────────────────────────────────┴───────────────────┘
```

Правила:

- Каждая панель читает/пишет через один `Worker` (поток API) и получает данные
  сообщениями. GUI-поток никогда не блокируется на HTTP.
- Долгие операции (чтение файла, prefill, shell) не держат lock на state.
- Вкладки центральной области — `View` enum (`Chat`, `File(path)`,
  `Diff(turn)`, `Permission(id)`, `Canvas`); состояние переживает перезапуск
  через локальный JSON.
- Всё, что относится к модели/агенту, делает сервер. Клиент только показывает
  и отправляет. Никакой второй LLM внутри GUI.

## Матрица: функция → API → статус → вдохновение

| Функция | API V2 | Статус в Opaline | Идея из |
|---|---|---|---|
| Список/дерево сессий, поиск | `/api/session` | есть | PiBot, Trilium |
| Чат, стриминг, стоп, переименование | `/api/session/:id/(prompt/interrupt)` + `/api/event` | есть | OpenCode desktop |
| Вложения изображений/файлов | `session.prompt` files | есть | VisionPsy2 |
| Параллельные изолированные рабочие копии | `/api/worktree` | есть | Helmor |
| Context usage | `/api/experimental/session/:id/context/usage` | есть (полоса и число) | context-mode, TokenEconomizer |
| Файловое дерево и просмотр | `/api/fs/list`, `/api/fs/read` | есть | mistral.rs files panel |
| Редактирование файлов | `/api/experimental/fs/write` | есть | Trilium-редактор |
| Живое обновление открытых файлов | `/api/experimental/fs/watch` + `filesystem.changed` | есть | конкуренты с watcher'ами |
| Git status/diff/branch | `/api/vcs`, `/api/vcs/diff`, `/api/vcs/branch` | статус, branch и diff есть; stage/commit через `/api/shell` — в работе | Helmor, gstack review |
| Approvals/permissions | `/api/session/:id/permission` + reply | модалка + once/always/reject есть | PiBot, OpenCode forms |
| Inbox-очередь | `/api/session/:id/inbox` | чипы над composer с отменой | OpenCode |
| Формы агента | `/api/session/:id/form` | динамические поля всех типов | OpenCode |
| Модели/агенты | `/api/model`, `/api/agent` | выбор есть | OpenCode desktop |
| Slash-команды | `/api/command`, `session.command` | есть: palette (Ctrl+Shift+P) и запуск в сессии | OpenCode desktop |
| Терминал | `/api/pty` и `/api/experimental/persistent-pty/*` + WebSocket | VT-сетка с SGR-цветами, resize, перезапуск; в сессии — persistent terminal с replay | CodeWhale, Helmor |
| MCP-серверы | `/api/mcp` | список, статус, connect/disconnect | OpenCode |
| Навыки | `/api/skill`, `/experimental/skill/:id/file/*`, `session.skill` | список, просмотр/правка, активация, создание | home-memory |
| Память сессии | instruction entries | добавление/удаление, synthetic-сообщение | atomic-agent |
| Личное workspace памяти | `/api/reference` + fs | кнопка Memory в файлах | home-memory |
| Провайдеры/ключи | `/api/integration`, `/api/credential`, `/api/provider` | браузер всех интеграций сервера с поиском, подключение по ключу, OAuth-поток, login-команда, external-источник, активация и удаление ключей | OpenCode |
| Инспектор контекста | `context/raw`, `context/usage?includeText` | таблица частей контекста с токенами | context-mode |
| Diff-ревью | `/api/session/:id/diff`, `/api/vcs/diff` | working-tree review: per-hunk accept/reject, применение через fs.write с бэкапом, комментарии агенту | gstack, OpenCode |
| Needs-attention центр | события | глобальный список + toast | Exegol, Alethe |
| Fork / Handoff сессии | `/api/session/:id/fork`, export | fork + handoff с готовым промптом в composer | Alethe, Helmor |
| Дизайн-воркспейс (токены, canvas, экспорт) | локально + `fs.write` | есть | OpenDesign |
| Сравнение сессий | (свои данные) | две колонки есть; арена нескольких моделей нет | Helmor |
| Canvas-воркспейс | локальный layout | pan/zoom/drag, layout переживает перезапуск | OpenCove |
| Заметки/задачи | локальный JSON | заметки к сессии есть (локально, не в репозитории) | Trilium, memos |
| Итерации автономного цикла | metadata сессий | позже (Goal.State через rpc) | gnhf |
| Доска сессий | локальный JSON | Kanban с drag&drop и live-статусами | Kanban Code, Agetor |
| Откат сессии | `session.revert.*` | stage → Apply/Cancel из таймлайна | OpenCode |
| Импорт транскрипта | `experimental/session/import` | восстановление из экспортированного JSON | OpenCode |
| Граф знаний | локальный индекс | первый слой: сессии, проекты, навыки, память, needs-attention; force-layout, поиск, соседи | Graphify |
| Инспектор процессов/портов | ОС API | опционально | witr, NtWarden |
| Экспорт «навыка» из сессии | `/api/session/:id/export` | есть (JSON и skill, локально в `%APPDATA%`) | AgentHandover |
| Память/навыки/инструкции | `/api/skill`, instruction entries, `/api/reference` | панели в работе | home-memory, atomic-agent |

## Приоритеты

1. **M4 Files+Editor**: дерево (есть), вкладки (есть), edit+save через
   `fs.write` с подтверждением, подсветка через `shiki`-эквивалент (свой
   токенайзер или egui widget), бинарные файлы не текстом.
2. **M5 Git review**: status-панель, diff по turn'ам, stage/unstage через
   shell-сессию или vcs API, «review перед PR» по gstack-идее.
3. **M6 Approvals и формы**: модальные запросы прав, очередь inbox,
   авто-approve с явным списком правил.
4. **M7 Модели/провайдеры**: выбор модели и агента, подключение провайдера,
   стоимость шага (TokenEconomizer-идея).
5. **M8 Терминал**: PTY WebSocket, эмуляция VT (свой минимальный парсер
   или crate), вкладки.
6. **M9 Workspace**: canvas (OpenCove), заметки (Trilium), сравнение сессий
   (Helmor), экспорт навыка (AgentHandover).
7. **M10 MCP/инструменты**: статус серверов, ресурсы, вызов tools.

## Хранение состояния

`%APPDATA%\opaline\`:

- `layout.json` — размеры панелей, открытые вкладки, последний selected;
- `notes/<session>.md` — заметки к сессии;
- `settings.json` — сервер, тема, ключи не хранить (только ссылка на env).

Никаких секретов в файлах: пароль берётся из `OPENCODE_PASSWORD` или вводится
руками на сессию.

## Тестирование

- Юнит-тесты клиента без сервера (serde-фикстуры, SSE-парсер, percent-encoding).
- Live-тесты против V2 сервера через `OPENCODE_SERVER`/`OPENCODE_PASSWORD`:
  создание/удаление сессии, inbox-вложения, list/read файлов, worktree.
- GUI-логика, извлечённая в чистые функции (дерево сессий, parent paths,
  running state), тестируется отдельно.
- Визуальная проверка оператором; никаких мок-скриншотов как доказательства.
