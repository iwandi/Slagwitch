# Spike S5: Job model end to end

**Result: ✅ pass (25/25 checks)** · 2026-11-28 · Slang 2026.8 + slang-llvm (scalarizer patch), both built from source · Rust 1.100 · Ryzen 9 9950X3D

## Question

The spec had two models that didn't fit together:
- S2 had users write generic per-thread **entry points** with view types (`In<T,A>`, `Batch<A>`).
- S4 decided that CPU kernels must be **one call per batch** with a generated loop.

Can users write a plain **per-slot function** while the engine discovers it, derives its access set, generates the batch entries for every access strategy, and runs them at native speed?

## The job model

User code (`kernels/jobs.slang`) contains no buffers, views, thread ids or strategy generics:

```slang
[Job("integrate")] [Phase("simulate")] [With("Alive")] [Without("Frozen")] [After("drag")]
void integrate([Field("Transform.pos")]   inout float3 pos,
               [Field("Velocity.linear")] float3 vel,
               Frame frame)
{
    pos += vel * frame.dt;
}

[Job("drag")] [Phase("simulate")] [With("Alive")]
void drag([Field("Velocity.linear")] inout float3 vel, [Component("Health")] Health health, float k) { ... }

[Job("age")] [Phase("simulate")] [With("Alive")]
void age([Field("Age.ticks")] out uint ticks, [InstanceId] uint id, Frame frame) { ... }
```

| Parameter | Meaning |
|---|---|
| `[Field("C.f")]` | One field column of component C |
| `[Component("C")] S x` | Whole component as a struct value; each struct field binds column `C.<field>` |
| Direction | `in` (default) = read, `inout` = read/write, `out` = write-only |
| `[InstanceId] uint` | The slot's instance id |
| Anything else | Per-batch uniform (frame data, job params), must be `in` |

## Pipeline

1. **Discovery (Slang C reflection API).** `Module::load` front-end compiles the job file with an extra *anchor* source (`void __se_anchor() {}`) in the same translation unit. The anchor's declaration parent is the module, and its children are all top-level functions. Every function with `[Job]` is a job, so no registration list is needed. Parameters, directions (`SLANG_MODIFIER_IN/OUT/INOUT`), types and user attributes come from `spReflection*` C functions exported by `slang.dll`. Reflection takes ~160 ms.
2. **Codegen** (`src/codegen.rs`). For every job and strategy (Direct / Masked / Indexed) it emits a `[noinline] <job>__<S>__batch(...)` loop and a `numthreads(1)` entry `<job>__<S>`. Arguments follow a fixed naming contract: `c<k>` columns, `mask`, `x<j>` per-component index, `ids`, `u_<param>`, `count`, `id_start`. Example output:

   ```slang
   void drag__Indexed__batch(RWStructuredBuffer<vector<float,3>> c0, StructuredBuffer<float> c1,
                             StructuredBuffer<float> c2, StructuredBuffer<uint> x0, StructuredBuffer<uint> x1,
                             float u_k, uint count, uint id_start)
   {
       for (uint i = 0; i < count; ++i)
       {
           uint s0 = x0[i];
           uint s1 = x1[i];
           vector<float,3> a_vel = c0[s0];
           Health a_health;
           a_health.hp = c1[s1];
           a_health.max = c2[s1];
           drag(a_vel, a_health, u_k);
           c0[s0] = a_vel;
       }
   }
   ```
3. **Compile** (`src/compile.rs`). The user file and the generated file are compiled as **one module** (`-module-name jobs_cpu`) through slang-llvm: `-target object-code -emit-cpu-via-llvm -fvk-use-c-layout -llvm-features +avx2,+fma`, `SLANG_LLVM_SCALARIZE=1`. The object is linked to a DLL with `tools/link-kernel-dll.ps1`. Entry-parameter offsets come from `-reflection-json`. Compile and link take ~1.8 s for 3 jobs × 3 strategies.
4. **Glue stand-in** (`src/main.rs`). It picks a strategy per job from storage formats and filters, writes parameter blocks from the reflected offsets only, and dispatches batches.

## Checks

| # | Check | Result |
|---|---|---|
| 1 | 3 jobs discovered from the module, no list anywhere | pass |
| 2 | Access sets: `drag` {Health.hp R, Health.max R, Velocity.linear RW}; `integrate` {Transform.pos RW, Velocity.linear R}; `age` {Age.ticks **W**} | pass |
| 3 | Attributes (phase, with, without, after, batch bytes) and `[InstanceId]` detected | pass |
| 4 | One module holds all 9 job × strategy entries (unique names) | pass |
| 5 | Order drag → integrate from the `Velocity.linear` conflict + `[After]` | pass |
| 6–9 | Four storage scenarios (all linear / holes / Health sparse / Velocity + Health + Age sparse): expected strategy per job, results **bit-exact** vs Rust reference | pass |
| 10 | Generated `integrate__Direct` at 1M slots: **0.199 ns/slot vs Rust AVX2 0.176 (89 %)** | pass |

## Findings

1. **Per-slot value functions are the right user model.** User code shrinks to the math itself. Access sets come from parameter directions, which is more precise than S2's view types and gives true write-only (`out`) access for free.
2. **CLI reflection can't see plain functions.** `-reflection-json` lists only entry points. The **Slang C reflection API** (`spReflection*`, exported by `slang.dll`) can, including the `in`/`out`/`inout` modifiers and user attributes on functions and parameters.
3. **Module discovery uses an anchor.** The C API has no direct "module declaration" getter, but an anchor function compiled into the same translation unit gives it via `getParent`. With the COM API (`IModule::getModuleReflection`, spike S3) the anchor becomes unnecessary.
4. **Unique entry names remove S2's one-DLL-per-strategy workaround.** Because codegen writes distinct entries (`<job>__<Strategy>`), there's no repeated `-specialize`, and one module holds everything.
5. **Per-thread entries are no longer generated**, so the slang-llvm per-thread bug (S4b, R9) can't occur.
6. **Throughput is 89 % of Rust, not the ~100 % of S4b.** Most likely the cause is the spike's dispatch path: per batch it zero-fills a 1 KB param block and looks up parameters by formatted string names in a `BTreeMap`. The engine precomputes the binding plan (03 §3), so this cost goes away. This was not measured separately.
7. The C API used here (`spCreateSession`, `spCreateCompileRequest`) lives in `slang-deprecated.h`. It works, but the engine's `se-slang` crate should move to the COM API (spike S3) for longevity.
