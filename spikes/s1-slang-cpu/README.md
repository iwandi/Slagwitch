# Spike S1: Slang CPU ABI from Rust

**Result: ✅ pass (22/22 checks)** · 2026-11-28 · Slang 2026.8 (Vulkan SDK 1.4.350.0) · MSVC 18.2 · Rust 1.100 · Windows 11, 32 hardware threads

## Question

Can Rust call Slang compute kernels compiled for the CPU, with parameter blocks that point straight into fabric-style memory (zero copy)? What exactly is the ABI?

## Run

```powershell
cargo run --release
```

`build.rs` compiles `kernels/s1.slang` with `slangc` (from `SLANGC`, `VULKAN_SDK\Bin`, or `PATH`) twice:
- `-target shader-sharedlib -O3` → `s1_kernels.dll`, loaded with `LoadLibraryW` and `GetProcAddress`
- `-target cpp` → `s1_generated.cpp`, kept for ABI inspection

The spike has zero crate dependencies. The Win32 calls are declared by hand.

## Checks

| # | Check | Result |
|---|---|---|
| 1 | Rust mirror structs: `Buf<T>` 16 B, `IntegrateParams` 40 B, `AosParams` 24 B, `ComputeVaryingInput` 24 B | pass |
| 2 | Slang's own `sizeof`/`alignof`: `float3` 12/4, `float4` 16/4, `Transform{float3,float4}` 28/4, `GetDimensions` = (count, sizeof T) | pass |
| 3 | `SV_DispatchThreadID = groupID*64 + groupThreadID`, absolute, across batches split by `startGroupID` | pass |
| 4 | 1,000,003-slot integrate on SoA columns inside 2^24-aligned `VirtualAlloc` blocks (column at header offset 64). Bit-exact vs Rust; tail early-out leaves the slot past `count` untouched | pass |
| 5 | `name_Group` runs exactly one group, `name_Thread` exactly one slot | pass |
| 6 | Batches by pointer rebase (startGroup 0, batch length 4113, not a multiple of 64) | pass |
| 7 | 32 threads call the same entry concurrently on disjoint batches. Result matches | pass |
| 8 | AoS `RWStructuredBuffer<Transform>`, stride 28, fields in declaration order | pass |

## Findings

1. **ABI** (now normative in `docs/spec/02-execution.md` §2.2):
   - The exports are `name(ComputeVaryingInput*, void* entryParams, void* globalParams)`, plus `name_Group` and `name_Thread`.
   - Structured buffers are `{T* data; size_t count;}`.
   - Entry-point uniforms form one C struct in declaration order. Global uniforms form a separate struct behind `globalParams`.
2. **Vectors are tightly packed.** `float3` is 12 bytes, not padded to 16. Fabric column strides equal plain C sizes.
3. **Zero copy works.** Kernels read and write fabric memory directly. Parameter blocks are small stack structs, so there is no allocation per batch.
4. **Re-entrant.** The generated code keeps no global state, and concurrent dispatch is safe for disjoint slots.
5. **Self-contained DLL.** `s1_kernels.dll` imports only `KERNEL32.dll` (no `slang-rt`).
6. ⚠ **`-target sharedlib` is wrong for compute.** It emits wrappers that fail to compile (`_integrate` arity mismatch). Use `-target shader-sharedlib`.
7. MSVC emits warning C5051 (`[[unlikely]]` needs C++20) from the Slang prelude. This is harmless noise, and `build.rs` filters it.
8. Bounds checks are compiled out by default. The prelude offers `SLANG_ENABLE_BOUND_ZERO_INDEX` / assert macros for debug builds.

## Timing preview (informational; spike S4 owns performance)

1,000,003 slots, integrate (`pos += vel * dt`), 36 bytes touched per slot, 50 reps:

| Variant | ms / iter | ns / slot | GB/s |
|---|---|---|---|
| Slang (MSVC), 1 thread | 0.98 | 0.98 | 36.9 |
| Rust loop, 1 thread | 0.62 | 0.62 | 58.3 |
| Slang (MSVC), 32 persistent workers | 0.51 | 0.51 | 70.8 |

- Single-thread Slang runs at **~63 % of plain Rust**. Per-thread scalar codegen through MSVC is the likely cause (risk R2). Spike S4 goal: ≥ 80 %.
- The 1M integrate already meets the < 1 ms target from the overview.
- Multi-thread scaling is low (2×), most likely because 36 MB stays mostly in L3 or the job is memory-bound. S4 will look at this with larger N and per-core numbers.

## Not covered here

- **JIT** (`host-callable` through the Slang API): the Vulkan SDK ships no `slang-llvm.dll`. This needs the Slang GitHub release and moves to spike S3.
- Reflection, user attributes and generic entry specialization: spike S2.
