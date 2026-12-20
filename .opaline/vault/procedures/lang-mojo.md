---
type: procedure
tags:
- mojo
- gpu
- max
- modular
- whitelist-language
confidence: high
---

# Mojo: синтаксис + GPU (modular/skills)

Источники: modular/skills (217⭐, официальные) — mojo-syntax, mojo-gpu-fundamentals.

## Ключевая постановка

Mojo **быстро эволюционирует — pretrained-модели генерируют устаревший синтаксис. Всегда следовать скиллу поверх pretrained-знаний.** Всегда пробовать собрать сгенерированный Mojo для верификации компиляции.

## Удалённый синтаксис — НЕ генерировать

| Удалено | Замена |
|---|---|
| `alias X = ...` | `comptime X = ...` |
| `@parameter if` / `@parameter for` | `comptime if` / `comptime for` |
| `let x = ...` | `var x = ...` (нет `let`) |

## Ревью перед сдачей

Компиляция — не планка. Проверять diff по идиоматике: open-coded хелперы, указатели/тензоры не как `ImmPointer[T, _]`/`MutPointer[T, _]`, лишние касты, over-specified параметры, `IndexList` вместо кортежей, пропущенный `comptime`, ненужный `rebind`, single-vendor гейты на generic kernels, `alloc` там, где хватит `List`. + официальный style guide Modular.

## GPU на Mojo — НЕ CUDA

Никаких `__global__`/`__device__`/`__shared__`/`<<<>>>`:

| CUDA | Mojo GPU |
|---|---|
| `__global__ void kernel(...)` | обычный `def kernel(...)` без декоратора |
| `kernel<<<grid, block>>>(args)` | `ctx.enqueue_function[kernel](args, grid_dim=..., block_dim=...)` |
| `cudaMalloc` | `ctx.enqueue_create_buffer[dtype](count)` |
| `cudaMemcpy` | `ctx.enqueue_copy(dst_buf, src_buf)` |
| `cudaDeviceSynchronize()` | `ctx.synchronize()` |
| `__syncthreads()` | `barrier()` из `max.gpu` |
| `__shared__ float s[N]` | `stack_allocation[dtype, address_space=AddressSpace.shared](layout)` |
| `threadIdx.x` / `blockIdx.x*blockDim.x+threadIdx.x` | `thread_idx.x` / `global_idx.x` |

Кросс-вендорность: NVIDIA, AMD, Apple silicon. Остальные скиллы modular/skills: mojo-python-interop, migrate-max-v2-to-v3, profile/debug/eval-model.

Связано: [[procedures/lang-cuda]], [[preferences/allowed-languages]]