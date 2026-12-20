---
type: procedure
tags:
- c
- cpp
- python
- nogil
- assembly
- whitelist-language
confidence: high
---

# C/C++ и CPython (no-GIL): практики качества

Источники: общие best practices + NVIDIA/free-threaded-python (71⭐), CrazyDubya/python-nogil-guide. Специализированных популярных скиллов по C/C++ для агентов почти нет → опора на книжные правила + санитайзеры.

## C/C++

- **Санитайзеры как feedback loop** ([[procedures/systematic-debugging]]): ASan/UBSan/TSan при билде (`-fsanitize=address,undefined,thread`), valgrind для утечек; для GPU-стороны — [[procedures/lang-cuda]] (compute-sanitizer)
- **Modern C++**: RAII везде (ресурсы = объекты), smart pointers по ownership-семантике (`unique_ptr` по умолчанию, `shared_ptr` осознанно — аналог [[procedures/lang-rust]] ownership), `std::span`/string_view вместо сырых указателей+длин, const-correctness, `[[nodiscard]]`
- **UB-дисциплина**: strict aliasing, signed overflow, uninitialized reads — компиляторные варнинги (`-Wall -Wextra -Werror` в CI, не в сорсах — аналог rust-правила)
- **Тестирование**: GoogleTest/Catch2/ doctest; статический анализ (clang-tidy, cppcheck) в CI-gates ([[procedures/review-incremental-cicd]])
- C: явные проверки возвратов, границы буферов, никаких gets/strcpy; MISRA-подобная строгость для критичного

## Assembler

- Документировать ABI/calling convention каждой функции (System V vs Windows x64 — разные регистры аргументов и shadow space!)
- Тестировать через харнессы на C/Rust (extern-вызовы + сравнение с эталонной реализацией — differential loop из [[procedures/systematic-debugging]])
- Регистры/флаги после публичных вызовов — по ABI, стек выровнен по 16 на call

## CPython free-threaded (3.13+, no-GIL)

- GIL больше не сериализует → **data races реальны**: shared mutable state требует явной синхронизации (lock'и, `threading`, иммутабельность) — как в любом native-языке
- Проверять C-расширения на free-threading совместимость (`Py_MOD_GIL_NOT_USED`); несовместимые модули включают GIL обратно
- Бенчить потоковые нагрузки отдельно от процессных ([[procedures/performance-optimization]]): free-threading выигрывает на CPU-bound параллелизме в одном процессе
- Тесты: pytest + hypothesis (property-based), стресс-тесты на гонки (повторные прогоны, высокая конкурентность — недетерминированные баги из [[procedures/systematic-debugging]])
- Источник для окружения: NVIDIA/free-threaded-python

Связано: [[lessons/engineering-bias]], [[procedures/security-hardening]] (memory safety = security)