# Spike S2: Job metadata from Slang reflection, with Direct / Masked / Indexed

**Result: ✅ pass (30/30 checks)** · 2026-11-28 · Slang 2026.8 (Vulkan SDK 1.4.350.0) · MSVC 18.2 · Rust 1.100

## Question

Can the glue get everything it needs about a job from Slang alone, without hand-written mirror structs? That means its attributes, its field-level access set and its parameter-block layout. And can one generic kernel run as `Direct`, `Masked` and `Indexed` specializations, chosen from how the data is stored?

## Run

```powershell
cargo run --release
```

`build.rs` runs `slangc` once per strategy, with every job specialized for it:

```
slangc kernels/jobs.slang -I kernels -target shader-sharedlib -O3 \
  -entry integrate -specialize <S> -entry drag -specialize <S> \
  -o jobs_<S>.dll -reflection-json jobs_<S>.json
```

The spike has zero crate dependencies. It includes its own small JSON reader (`src/json.rs`).

## Files

| File | Role |
|---|---|
| `kernels/fabric.slang` | Stand-in for the engine module: attributes, `IAccess` + `Direct`/`Masked`/`Indexed`, `Batch<A>`, `In<T,A>`, `InOut<T,A>` |
| `kernels/schema.slang` | Stand-in for the *generated* module: `Frame`, component views `Velocity_InOut<A>`, `Health_In<A>` |
| `kernels/jobs.slang` | Two generic user jobs: `integrate` (field-level `[Field]` params) and `drag` (component views) |
| `src/reflect.rs` | Reflection JSON → `JobInfo`: attributes, access set, binding plan (offsets only) |
| `src/main.rs` | Glue stand-in: ordering, strategy choice, param-block binding, dispatch, reference check |

## Checks

| # | Check | Result |
|---|---|---|
| 1 | All 3 strategy modules load; each has both entries | pass |
| 2 | `[Job] [Phase] [With] [Without] [After] [BatchBytes]` and `numthreads` read from reflection | pass |
| 3 | Field-level access sets: `integrate` = {Transform.pos RW, Velocity.linear R}; `drag` = {Health.hp R, Health.max R, Velocity.linear RW}. Identical across strategies | pass |
| 4 | Binding plans: mask binding only in Masked, index bindings only (and on every column) in Indexed | pass |
| 5 | Conflict on `Velocity.linear` resolved by `[After]` → order drag, integrate. Without `[After]` it is reported as ambiguity | pass |
| 6 | All linear, all present → both jobs `Direct`; bit-exact vs Rust | pass |
| 7 | All linear, holes from `Alive`/`Frozen` → both `Masked`; bit-exact | pass |
| 8 | Health in lookup format → drag `Indexed` (Health is the driver), integrate `Masked`; bit-exact | pass |
| 9 | Velocity + Health in lookup format → both `Indexed` (the sparsest stream drives); bit-exact | pass |

The param blocks are written **only** from reflection offsets, so any layout disagreement between reflection and generated code would show up as wrong results.

Binding plans as reflected (bytes):

```
Direct  integrate size  80  Velocity.linear@16  Transform.pos@40
Masked  integrate size  80  mask@8  Velocity.linear@24  Transform.pos@48
Indexed integrate size  96  Velocity.linear@16+idx@32  Transform.pos@48+idx@64
Indexed drag      size 128  Velocity.linear@16+idx@32  Health.hp@48+idx@64  Health.max@80+idx@96
```

## Findings

1. **`-reflection-json` is enough for the AOT path.** Entry and parameter `userAttribs` (string and int arguments), nested struct offsets and sizes, buffer `access: "readWrite"`, buffer `resultType`, and `threadGroupSize` are all present.
2. **The access set comes for free from view types.** RO vs RW is the `data` buffer's access, and the field comes from `[Field("C.f")]` or the component-view name `C_<Access>` plus its field names.
3. **Can't specialize the same entry twice in one call.** `-entry integrate -specialize Direct -entry integrate -specialize Masked` fails with `E38025`, and the exported symbols would collide anyway. Different entries *can* be specialized in one call. Result: **one module per strategy containing all jobs**, so 3 DLLs regardless of job count.
4. ⚠ **Empty structs break layout.** With `struct NoData {}`, reflection says `Batch` is 8 bytes and `In` is 16. The generated C++ declares a `NoData_0` member that C++ sizes at ≥ 1 byte, so the real structs are 12 and 24. Every later offset would be wrong. This was derived from the generated code, not run. Rule: no empty structs in kernel-visible types. Placeholders carry a dummy `uint`.
5. Reflection shows generic types by their **unspecialized** names (`In`, `Batch`, `Velocity_InOut`). The glue identifies the strategy by the module it loaded.
6. `[nonmutating] set` in `__subscript` and associated types in generic structs both work on the CPU target.
7. Not tested: named attribute arguments (`[Query(with: "A")]`). The spec now uses one attribute per filter.

## Not covered here

- The Slang API path (COM `IGlobalSession` / `IComponentType`), which offers reflection, specialization and **entry renaming** without the CLI. Moved to S3, which needs the API for JIT anyway.
- Multi-threading (covered by S1) and real fabric blocks (S1 / M1).
