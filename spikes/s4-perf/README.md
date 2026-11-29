# Spike S4 / S4b: Slang CPU kernel throughput

**Result: ✅ pass with the LLVM backend plus a one-pass slang-llvm patch** · 2026-11-28
Slang 2026.8 and LLVM 21.1.2, **both built from source** (`tools/build-llvm.ps1`, `tools/build-slang.ps1`) · MSVC 18.2 · Rust 1.100 · Ryzen 9 9950X3D (16C/32T, 1 MB L2/core, 128 MB L3) · DDR5-6000 dual channel

Criterion: Slang ≥ 80 % of an equivalent Rust loop on a 1M-slot integrate. With `slang-llvm` and the scalarizer patch, every batch-loop kernel shape reaches **95–106 % of AVX2 Rust when cache-resident and 99–108 % from DRAM**. That includes natural `float3` code and the engine's view and value-function shapes. Without the patch (stock slang-llvm), or with MSVC, vector-typed code stays at 19–57 %.

## Run

```powershell
powershell -File ..\..\tools\build-llvm.ps1     # once, ~30-60 min
powershell -File ..\..\tools\build-slang.ps1    # once, applies tools\patches\*.patch
cargo run --release                             # ~4 min; raw output of the last run: results.txt
```

`build.rs` uses `third_party/slang-src-2026.8/bin/slangc.exe`. It produces 7 DLLs:

| Config | How |
|---|---|
| `msvc`, `msvc_avx2` | `-target shader-sharedlib` (MSVC C++ downstream), `/arch:AVX2` |
| `llvm`, `llvm_avx2` | `-target object-code -emit-cpu-via-llvm -fvk-use-c-layout [-llvm-features +avx2,+fma]`, linked by `tools/link-kernel-dll.ps1` |
| `llvm_sc`, `llvm_sc_avx2`, `llvm_sc_avx512` | Same, with `SLANG_LLVM_SCALARIZE=1` (patched slang-llvm) |

Rust references use the same layout and the same ISA through `#[target_feature]`.

## Kernel variants (all compute `pos += vel * dt`)

| Id | Shape |
|---|---|
| A / G / D | Per-thread `numthreads(64)`, AoS buffers / pointers / SoA (spec v0.1 model) |
| B / C / E | AoS batch loop in the entry: buffers / "local" buffer copies / pointer locals |
| H | AoS batch loop in a `[noinline]` function, buffers as arguments |
| D2 / I / F | SoA scalar columns, batch loop: buffer locals / function args / pointers |
| K / K2 | Engine view: lane-split storage, `float3` view struct with get/set, per-slot user fn, generated loop |
| L / L2 | Engine value function: user fn `(inout float3 pos, float3 vel)`, generated load → call → store loop, over SoA lanes / AoS `float3` |

## Single thread, 1M slots (L3-resident): ns/slot (% of Rust, same layout and ISA)

| | msvc_avx2 | llvm_avx2 (stock) | **llvm_sc_avx2 (patched)** |
|---|---|---|---|
| Rust AoS / SoA (AVX2) | 0.163 / 0.168 | | |
| B AoS loop, buffers | 0.958 (17 %) | 0.502 (32 %) | **0.165 (99 %)** |
| H AoS loop fn | 0.683 (24 %) | 0.504 (32 %) | **0.163 (100 %)** |
| I SoA scalar loop fn | 0.199 (84 %) | 0.165 (101 %) | **0.168 (100 %)** |
| K2 engine view, lanes | 0.700 (24 %) | 0.691 (24 %) | **0.170 (99 %)** |
| L engine value fn, lanes | 0.693 (24 %) | 0.705 (24 %) | **0.177 (95 %)** |
| L2 engine value fn, AoS | 0.742 (22 %) | 0.515 (32 %) | **0.163 (100 %)** |
| A per-thread (spec v0.1) | 0.932 (17 %) | ⚠ wrong results | ⚠ wrong results |

At 32K slots (L2-resident), `llvm_sc_avx2` AoS loops run at 0.091 ns/slot vs Rust's 0.090. Engine views run at 102–106 %. At 16M (DRAM), single-threaded, all patched loop kernels reach 99–107 %.

## Multi-thread: ms per iteration (best scheduling)

| | 1M (L3), 16 thr pinned | 1M, 32 thr | 16M (DRAM), best |
|---|---|---|---|
| Rust AoS AVX2 | 0.023 | 0.017 (static) | 7.6 |
| Rust SoA AVX2 | 0.015 | 0.017 (pinned) | 7.5 |
| Slang L2 llvm_sc_avx2 (value fn, AoS) | 0.020 | **0.016** (pinned) | **7.0** |
| Slang L llvm_sc_avx2 (value fn, lanes) | 0.017 | 0.027 (pinned) | 7.2 |
| Slang I llvm_avx2 (scalar SoA) | 0.015 | 0.017 (pinned) | 7.2 |
| Slang L msvc_avx2 (value fn, lanes) | 0.051 | 0.057 (static) | 7.3 |

A dynamic shared queue stays 5–10× slower than stable worker affinity on cache-resident data (S4 finding, unchanged).

## Findings

### From S4 (MSVC)

1. MSVC does not vectorize code that uses Slang vector types, whatever the `/arch`. Only pure scalar loops vectorize.
2. The per-thread model costs 30–75 %. Batch loops are required.
3. Slang forwards local buffer copies back to `entryPointParams->x`, which defeats alias analysis. Buffers must be passed as function arguments, and view structs must be flattened.
4. Memory-bound workloads equalize everything (≈ 75–85 GB/s). Worker affinity dominates scheduling.

### New in S4b (LLVM, built from source)

5. **`shader-sharedlib` always uses the MSVC downstream**, even with `-emit-cpu-via-llvm` (the compile log shows 1.4 s of MSVC time). The LLVM AOT path is `-target object-code -emit-cpu-via-llvm`, followed by our own link step (`tools/link-kernel-dll.ps1`). The object exports `name` and `name_Group` (no `_Thread`), and its only external is `_fltused`.
6. ⚠ **The default buffer layout differs between backends.** CPU-via-LLVM lays out `StructuredBuffer` with **std430** (`float3` stride 16), while the C++ path uses C layout (12). Without `-fvk-use-c-layout` the kernel wrote past our buffers and crashed. The flag is mandatory for the fabric ABI.
7. Slang's LLVM entry wrappers mark the param pointers `noalias`, which the C++ path cannot express. That is why plain scalar SoA loops beat MSVC even without the patch.
8. **Stock slang-llvm still doesn't vectorize vector-typed code across slots.** Slang emits native `<3 x float>` IR, and LLVM's loop vectorizer does not widen loops that already contain vector instructions. (Rust emits `[f32; 3]` as scalars, which is why it vectorizes.)
9. **The fix is one LLVM pass.** Running `ScalarizerPass` (with `ScalarizeLoadStore`) before the default O3 pipeline lets LoopVectorize/SLP re-vectorize across slots. That brings `float3` code, views and value functions to ≈ 100 % of Rust. The patch is 20 lines in `source/slang-llvm/slang-llvm-builder.cpp` (`tools/patches/slang-2026.8-llvm-scalarize.patch`), opt-in through `SLANG_LLVM_SCALARIZE=1`. A candidate for upstreaming as a proper option.
10. ⚠ **Per-thread (`numthreads(64)`) entries produce wrong results under slang-llvm 2026.8.** Almost no slots are updated (A, G, D: rel. error 6e-2). The cause was not investigated, because the engine no longer uses per-thread entries on the CPU. Candidate upstream bug report.
11. With the patch, AVX2 vs AVX-512 makes no measurable difference for this kernel (memory and L2 bandwidth bound).

## Consequences (spec decisions D11, D12)

- **D11 (was Q11):** vector fields stay **vector columns** (`f32x3` = 12 B, C layout). No lane-split layout is needed, and user code keeps natural `float3` math.
- **D12 (was Q12):** the CPU kernel compiler for both JIT and AOT is **slang-llvm built from source with the scalarizer patch**, with `-fvk-use-c-layout`. MSVC is not used for kernels.
- Execution model unchanged from S4: one call per batch, a generated `[noinline]` batch loop, flattened buffer arguments, affinity-first scheduling.
