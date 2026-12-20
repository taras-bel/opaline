---
type: procedure
tags:
- cuda
- gpu
- debugging
- profiling
- ncu
- whitelist-language
confidence: high
---

# CUDA: отладка (Compute Sanitizer) + профилирование (NCU)

Источники: NVIDIA/skills (4.5k⭐) compute-sanitizer + maxiaosong1124/ncu-cuda-profiling-skill.

## Compute Sanitizer — маршрутизация по симптому

Четыре инструмента корректности CUDA; выбрать по симптому, НЕ гадать флаги:

| Симптом | Инструмент |
|---|---|
| Illegal/OOB memory access, misaligned access, leaks | **memcheck** |
| WAW/WAR/RAW гонки, `__shared__` hazards | **racecheck** |
| Чтения неинициализированной памяти, garbage results | **initcheck** |
| Дивергентный `__syncthreads`/`__syncwarp`, barrier-bаги, hangs/deadlock, `cuda::barrier`, wgmma | **synccheck** |

- Prereq: CUDA Toolkit (`nvcc` + `compute-sanitizer` на PATH), видимый GPU, билд с `nvcc -lineinfo` для source-атрибуции
- **НЕ использовать для**: host/CPU-багов (там valgrind/ASan), чистых логических багов, global-memory гонок (iGUARD/SuperCollider)
- Это часть фазы 1 [[procedures/systematic-debugging]] — feedback loop для GPU-кода

## NCU (Nsight Compute) — автопрофилирование

```bash
# Полный сбор метрик + персистентность
ncu --set full -o <report_name> --target-processes all ./your_kernel
# → report.ncu-rep + report.csv

# Извлечение из сохранённого отчёта БЕЗ перезапуска kernel
ncu --import report.ncu-rep --print-summary per-kernel
ncu --import report.ncu-rep --page raw --csv > metrics.csv
```

Связка с [[procedures/performance-optimization]]: MEASURE → боттleneck → FIX → VERIFY повторным профилем → GUARD (бенч в CI). Для kernel-оптимизаций: occupancy, memory throughput, warp stalls — читать из отчёта, не предполагать.

## Mojo-альтернатива

Для GPU-кода на Mojo — см. [[procedures/lang-mojo]] (нет CUDA-синтаксиса, маппинг концептов там).