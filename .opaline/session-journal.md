# Session journal

## 2026-12-26 — фаза O3 закрыта целиком (11/11)

**Состояние**: ветка test запушена (50b8e42). Все пункты O3-01…O3-11 реализованы с evidence-разметкой в EXECUTION_PLAN. Локально зелёное: core 81+12 lib, tools 107, desktop 145, job_object e2e, o3_readonly_dod, hooks 6/6.

**Ключевое за сессию**:
- keyring 3.x без features = in-memory MOCK (set Ok, get пусто). Windows Credential Manager не сериализует конкурентные операции даже разных записей — тесты на keychain серийные.
- Job Object KILL_ON_JOB_CLOSE доказан end-to-end: probe насильно убит → внук-ping умер за ~1.5s. Вайринг на 4 точки спауна (shell/mcp/browser/hooks). windows-sys: функции с SECURITY_ATTRIBUTES гейтятся отдельной фичей Win32_Security.
- kern `:ro` live-verified: kernel-level отказ записи vs rw-контроль. Read-класс → RO-монт автоматически; риск-классы сознательно не понижены для sandbox (rw /ws = реальная деструкция).
- Пермиссия-карта показывает команду целиком; CLI stdin через spawn_blocking (блокирующий read_line замораживал async-worker вместе с interrupt-поллером).

**Следующий шаг**: DoD-ворота — link/.. на ubuntu/macOS CI (раннеры в очереди); далее фаза O4 по EXECUTION_PLAN.
