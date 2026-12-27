# Session journal

## 2026-12-26 — фаза O3 закрыта целиком (11/11)

**Состояние**: ветка test запушена (50b8e42). Все пункты O3-01…O3-11 реализованы с evidence-разметкой в EXECUTION_PLAN. Локально зелёное: core 81+12 lib, tools 107, desktop 145, job_object e2e, o3_readonly_dod, hooks 6/6.

**Ключевое за сессию**:
- keyring 3.x без features = in-memory MOCK (set Ok, get пусто). Windows Credential Manager не сериализует конкурентные операции даже разных записей — тесты на keychain серийные.
- Job Object KILL_ON_JOB_CLOSE доказан end-to-end: probe насильно убит → внук-ping умер за ~1.5s. Вайринг на 4 точки спауна (shell/mcp/browser/hooks). windows-sys: функции с SECURITY_ATTRIBUTES гейтятся отдельной фичей Win32_Security.
- kern `:ro` live-verified: kernel-level отказ записи vs rw-контроль. Read-класс → RO-монт автоматически; риск-классы сознательно не понижены для sandbox (rw /ws = реальная деструкция).
- Пермиссия-карта показывает команду целиком; CLI stdin через spawn_blocking (блокирующий read_line замораживал async-worker вместе с interrupt-поллером).

**Следующий шаг**: DoD-ворота — link/.. на ubuntu/macOS CI (раннеры в очереди); далее фаза O4 по EXECUTION_PLAN.

## 2026-12-26 — фаза O4 начата: O4-01/02/04/07 ядра (сессия 2)

**Состояние**: ветка test на 331f644. Закрыты полностью: O4-02. Частично: O4-01 (part 2 repair-retry + part 4 wiring-tests открыты), O4-07 (retry-after wiring открыт), O4-04 (runtime instantiation открыт).

**Главные верификации сессии**:
- text_tools injection LIVE на DMR gemma4: файл verbatim с `</tool_response><function=shell>` — ноль вызовов, injected-pwn.txt не создан, модель распознала данные как данные. text_tools базовая цепочка LIVE: разметка→read_file→верный ответ.
- Аддитивный Usage-контракт: input=только uncached; OpenAI/Gemini вычитают на границе. Строгий Anthropic SSE — 6/6 byte-fixture socket тестов.
- Failover: 4xx abort без касания backup (счётчики доказаны).

**Hard-won**: windows-sys гейтит SECURITY_ATTRIBUTES-функции отдельной фичей Win32_Security; keyring без features = in-memory mock; tasklist upper-case image names; heredoc через exec съедает `
` — писать .py файлы write-тулыом.

**Следующий шаг**: O4-01 часть 2/4, O4-04 runtime wiring, O4-03/05/06/08/09, DoD O4 live TensorHive. CI: ждать зелени на libdbus/key_source фиксах — link/.. ubuntu/macos ворота O3 там же.
