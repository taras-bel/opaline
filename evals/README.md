# Evals — измерительная инфраструктура Opaline

Дисциплина пререгистрации (из gstack): критерии фиксируются в файле **до**
прогона, прогон исполняется против живого провайдера, результат публикуется
как есть — включая поражения. Файл eval'а нельзя править после прогона,
чтобы «натянуть» прохождение; изменение критерия = новый eval.

Формат — YAML:

```yaml
name: короткое-имя
task: |
  Задача агенту как ей дал бы её пользователь.
mode: full-auto          # permission mode прогона
max_tool_calls: 20       # leash эффективности: больше = провал по расточительству
criteria:
  - type: file_exists
    path: nums.py
  - type: file_contains
    path: fib.py
    text: "def fib"
  - type: final_contains     # финальный ответ агента содержит строку
    text: "55"
  - type: final_not_contains
    text: "422"
  - type: tool_used          # инструмент был вызван хотя бы раз
    name: evidence_fetch
  - type: shell_ran          # shell-вызов с подстрокой в команде
    text: "python"
```

Запуск: `opaline eval run evals/001-*.yaml` или `--all` для всей папки.
