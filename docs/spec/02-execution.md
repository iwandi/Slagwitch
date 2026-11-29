# Slang-Eng — Specification 02: Execution

Status: **Draft v0.3**

Execution is the layer where game logic runs. Jobs are written in **Slang** and compiled for the **CPU** in v1. They are pure transforms over fabric data: stack-only, no allocation, no hidden state.

---

## 1. Job model

Decided by spike S5 (`spikes/s5-job-model`):

- A **job** is a plain Slang **per-slot function** with attributes. It is not an entry point and has no thread ids, buffers or views. It receives the component values of one slot and writes results through `out`/`inout` parameters.
- The engine **discovers** jobs (every function with `[Job]` in a job module), **derives** the access set from parameter directions, and **generates** the batch entry points for every access strategy (§4).
- The glue hands each worker a **batch**, a contiguous slice of one query segment (03-glue §3). On the CPU, **one generated kernel call processes the whole batch**: a loop over the slots that loads the values, calls the job function and stores the results (§2.3).
- A job never sees blocks, BlockRefs, the page table, strides or access strategies.

### 1.1 Parameters

| Parameter form | Binds | Access |
|---|---|---|
| `[Field("C.f")] T x` | Field column `C.f` (T must match the schema field type) | from direction |
| `[Component("C")] S x` | Every field of component C. Struct `S` is the generated value form of C | from direction |
| `[InstanceId] uint id` | The slot's instance id | read |
| `Lookup<C> name` | Read-only random access to component C of any instance by handle (§5, M4b); `resolve(h)` / `get_at(r)` with resolved references (08 §4.3) | read of every field of C |
| `RWLookup<C> name` | Read/write access to C of other instances (`get`, `set`, `resolve`, `get_at`, `set_at`); only in `[Colored("C.a,C.b")]` jobs, which the glue runs once per graph color (08 §4.2, P0) | read-write of every field of C |
| `[Span("C.f")] Span<T> name` / `RWSpan<T> name` | The slot's instance's elements of field `C.f`: `count()` (the `used` count of a counted LinearN, else the repeat), `capacity()`, `get(k)`, RWSpan `set(k, v)`. LinearN has `repeat` elements, LookupN the instance's list (M4f), Linear1 and Lookup1 one, so one job serves every pattern (M4e) | read / read-write (`in`, writes go through) |
| `[Handle] uint64_t me` | The slot's own handle (`generation << 32 \| id`), for commands about itself (M4d) | read |
| `[PerSlot(n)] CommandBuffer<E> name` | Records typed commands E (`hits.record(e)`), up to n per slot (default 1) (§6.2) | append to E |
| `Commands<E> name` | The keyed commands E addressed to this slot's instance, in record order (`count()`, `get(k)`). At most one per job; the job then runs only over instances that received commands (§6.2) | read of E |
| `Asset<T> name` | Read-only blobs of asset type T (schema `assets`) uploaded by the host and shared by every job: `assets()`, `has(id)`, `count(id)`, `get(id, k)`; unknown ids have no elements, indices are clamped (spec 09 §4.4, A0) | none (host data) |
| `Contributions<E> name` | A **resolver**'s contributions to an animated value (E = a channel's `Anim_C_f`): `count()`, `get(k)`. The glue runs the job twice: under its name over instances with `Animator_C_f` (one sampled contribution, no routing) and as `<name>.tracks` over instances that received track contributions (like `Commands<E>`), after the first (spec 09 §4.2, A1) | read of E |
| `[PerSlot(n)] [RecordWords(w)] WorldCommands name` | Structural commands: `despawn(h)`, `add(h, COMP_X)`, `add_value(h, value)`, `remove(h, COMP_X)`; lists: `push(h, COMP_X)`, `push_value(h, value)`, `remove_at(h, COMP_X, k)`, `clear(h, COMP_X)` (M4f); `spawn(PATTERN_x)` returns a provisional handle for later records of the slot (P1, 08 §4.5). Clocks (TQ1, 09 §3): `set_clock_scale(clock, scale)`, `pause_clock(clock, paused)`, applied at the next frame start. `[RecordWords]`: payload words per record (default: the largest component) (§6.3, M4d) | none (deferred) |
| any other `T x` | Per-batch **uniform**: frame data, job params (`params.slang`) | read (must be `in`) |

On the function, besides `[Job]`, `[Phase]`, `[With]`, `[Without]`, `[After]` and `[BatchBytes]`: **`[Changed("C.f, C2")]`** makes the job a **detector** (§6.4, M4d).

Direction is the access mode: **`in`** (default) = read, **`inout`** = read/write, **`out`** = write-only (no read dependency, 03 §4.1).

Planned parameter forms: flat per-element iteration over LKN, spatial regions, structural commands (`Commands`) and a deterministic `Rng`.

### 1.2 Rules for jobs (validated at reflect/codegen time)

| Rule | Enforcement |
|---|---|
| Returns `void`; stack-only locals; no dynamic allocation | Reflection; Slang has no heap; unbounded recursion rejected |
| No mutable globals | Only the job's own parameters exist in the generated entry |
| Data writes only through `out`/`inout` column parameters, `CommandBuffer<E>` records and `WorldCommands` | Codegen stores only those |
| Uniform parameters are `in` | Reflection (S5: error otherwise) |
| A column is bound at most once per job | Reflection (S5: error otherwise) |
| Random reads only through `Lookup` on components not written in the same stage | Glue validation (03-glue §4) |
| Deterministic given its inputs (same machine and build, D7) | Randomness only via the seeded `Rng` form |

## 2. Slang on the CPU

### 2.1 Compilation paths

Kernel compiler (D12, spike S4b): **slang-llvm built from source** with LLVM 21.1.2 and the Slang-Eng scalarizer patch (`tools/build-llvm.ps1`, `tools/build-slang.ps1`, `tools/patches/`). Kernels are always compiled with `-emit-cpu-via-llvm -fvk-use-c-layout` and `SLANG_LLVM_SCALARIZE=1`.

| Path | Use | How |
|---|---|---|
| **JIT** | Development, hot reload | `host-callable` through the Slang API (spike S3) |
| **AOT** | Shipping builds | `-target object-code -emit-cpu-via-llvm`, then link into one `.dll/.so` per job set (`tools/link-kernel-dll.ps1`). Note: `-target shader-sharedlib` always uses the MSVC C++ downstream and is not used |

Both paths produce the same entry ABI, so the glue does not care which was used. The MSVC C++ path (S1/S2) stays only as an ABI reference.

### 2.2 Entry ABI (confirmed in spike S1, Slang 2026.8, see `spikes/s1-slang-cpu/README.md`)

Slang's CPU compute target exports three C functions per entry point `name`:

```c
void name       (ComputeVaryingInput* v,       void* entryPointParams, void* globalParams); // groups [start, end)
void name_Group (ComputeVaryingInput* v,       void* entryPointParams, void* globalParams); // one group: v->startGroupID
void name_Thread(ComputeThreadVaryingInput* v, void* entryPointParams, void* globalParams); // one thread
// ComputeVaryingInput       = { uint3 startGroupID; uint3 endGroupID; }   (end exclusive, 24 B)
// ComputeThreadVaryingInput = { uint3 groupID;      uint3 groupThreadID; }
```

Confirmed layout rules:

| Item | CPU layout |
|---|---|
| `StructuredBuffer<T>` / `RWStructuredBuffer<T>` | `{ T* data; size_t count; }`, 16 B. `GetDimensions` returns `count` and `sizeof(T)` |
| Entry-point `uniform` params | One C struct, fields in declaration order, natural C alignment |
| Global uniforms | A separate C struct, passed through `globalParams` |
| `float3` / `float4` | 12 B / 16 B, both 4-byte aligned (tightly packed, **no** vec4 padding) |
| Struct of `{float3, float4}` | 28 B, so AoS stride = C `sizeof` |
| `SV_DispatchThreadID` | `groupID * numthreads + groupThreadID`, absolute from `startGroupID` |

Consequence: **fabric columns can be bound zero-copy.** The glue writes `{ column_base, slot_count }` pairs straight into the parameter block. No staging copy is needed. S1 verified this against a 2^24-aligned block with the column at header offset 64. It also verified concurrent calls from 32 threads on disjoint batches (the entries keep no hidden state).

- The host calls the entry once per batch with column pointers rebased to the batch start. CPU batch entries use `numthreads(1)` and `startGroupID.x = 0`, `endGroupID.x = 1`, and the generated loop covers `batch.count` slots (§2.3). Dispatch by `startGroupID` offset also works, but rebasing keeps `i` batch-local.
- Per-thread entries (`numthreads(G)`, `tid >= count` early-out) remain valid for the ABI, but are not used on the CPU path (S4: 30–75 % slower).
- Kernels that need the instance id receive `id_start` as a uniform and compute `id_start + i`.
- The **parameter block** for a batch is built in a Scratch block. It is stack-sized and fixed per job, so batch dispatch allocates nothing.
- ⚠ **Layout flag is mandatory:** CPU-via-LLVM lays out `StructuredBuffer` with std430 by default (`float3` stride **16**). `-fvk-use-c-layout` selects the C layout above (stride 12), the same as the C++ path. The schema compiler and the glue assume C layout everywhere.
- LLVM objects export `name` and `name_Group` only (no `name_Thread`). The glue uses `name`.
- ⚠ Per-thread entries (`numthreads(G > 1)`) give wrong results under slang-llvm 2026.8 (S4b). The engine only generates `numthreads(1)` batch entries, so this is avoided by construction.
- ⚠ `-target sharedlib` (host shared library) emits broken compute wrappers and must not be used.
- Buffer bounds checks are prelude macros (`SLANG_BOUND_CHECK`), compiled out by default. Debug builds enable them with `SLANG_ENABLE_BOUND_ZERO_INDEX` or the assert variant.

### 2.3 Batch loop and SIMD (spike S4, see `spikes/s4-perf/README.md`)

**Decided:**

1. **One call per batch.** Every CPU job entry is generated as `numthreads(1)` and calls a `[noinline]` *batch function* that loops `for i < count` over the user's per-slot body. The per-thread model cost 30–75 % (no vectorization, per-thread call overhead).
2. **Columns are separate buffer arguments.** The generated batch function takes every bound column as its own `StructuredBuffer` / `RWStructuredBuffer` argument. Those are true locals in C++. Two things must never happen:
   - Buffers accessed through the param block: Slang forwards local copies back to `entryPointParams->x`, which forces reloads after every store.
   - View structs passed into the batch function: Slang passes resource-bearing structs by pointer, which brings the aliasing back.

   Component values are assembled *inside* the batch function from the flattened arguments (§4.3).
3. **Dispatch overhead** is ≈ 50–60 ns per call. Target batches of ≥ 4096 slots (03-glue §3).

**Measured (1M slots, cache-resident, single thread, % of equivalent AVX2 Rust):**

| Kernel style | MSVC | slang-llvm stock | **slang-llvm + scalarizer (D12)** |
|---|---|---|---|
| Scalar SoA columns, batch loop | ~84 % | ~100 % | ~100 % |
| `float3` AoS columns, batch loop / value function | 17–24 % | 32 % | **99–100 %** |
| Engine views / value functions over lane columns | 24 % | 24 % | **95–99 %** |
| Per-thread model (spec v0.1) | 17 % | wrong results | wrong results |

Neither MSVC nor stock LLVM vectorizes Slang vector types across slots. Slang emits native `<3 x float>` IR, and LLVM's loop vectorizer does not widen loops that already contain vector instructions. Running LLVM's `ScalarizerPass` before the O3 pipeline fixes this (the Slang-Eng patch). With it, natural `float3` user code matches Rust from L2 through DRAM and on 1–32 threads.

When memory-bound (working set > L3, ≥ 4 cores), every style reaches the same ≈ 75–79 GB/s.

**Decided (D11, S4b):** vector fields stay **vector columns** (`f32x3` = 12 B, C layout) inside the SoA-per-field block layout. No lane-split storage is needed, and user code keeps natural `float3` math.

## 3. Slang modules

The schema compiler (04-host §3) generates Slang source from config. **Config is the source of truth.** User jobs import the generated types, and the job codegen (§4) generates the entry points.

| Module | Written by | Contents |
|---|---|---|
| `fabric.slang` | engine (handwritten) | Job and parameter attributes, `Lookup`, `CommandBuffer`, `Commands`, `WorldCommands`, page-table resolve; later `Rng` |
| `schema.slang` | schema compiler | One `struct` per component (value form, used by `[Component]` params), field ids, `InstanceRef` |
| `params.slang` | schema compiler | Per-job parameter structs from config (`Jobs({...: (params: {...})})`), hot-tunable |
| (in `schema.slang`) | schema compiler | Command type structs (schema `commands`) and `COMP_*` component ids |
| user job modules | user | `[Job]` per-slot functions |
| `<module>_generated.slang` | job codegen | Batch functions + entry points for every job x strategy (§4) |

Example: config `Transform { pos: f32x3, rot: f32x4 }` generates `struct Transform { float3 pos; float4 rot; };`. A job takes either one field (`[Field("Transform.pos")] inout float3 pos`) or the whole component (`[Component("Transform")] inout Transform xf`). The field form gives the narrowest access set (03-glue §4).

## 4. Generated batch entries and access strategies

### 4.1 Column addressing

Every dense layout (LF1, LFN, SP, LK data columns, SoA or AoS) reduces to **base + index x stride**:

| Layout | stride |
|---|---|
| SoA column | `sizeof(field)` |
| AoS | `sizeof(component)` |
| LFN slot k of instance i | base offset `k x stride`, index `i x n` |

v1 binds dense SoA columns (stride = element size) as `StructuredBuffer<T>`. Strided/AoS binding and link-time stride specialization come later (optimization O1).

### 4.2 Access strategies

| Strategy | Slot index | When |
|---|---|---|
| `Direct` | `i` | All query components are linear (or co-located spatial) over the segment |
| `Masked` | `i`, skip unless `mask[i]` | Like Direct, but some slots lack a component or fail `With`/`Without` |
| `Indexed` | `x<j>[i]` per column component j | Mixed formats: a driver stream is iterated, others are gathered |

The choice is per segment and uniform across a batch, so there is no per-slot branching on format.

### 4.3 Codegen (validated in spike S5)

For every job and strategy, codegen writes into **one module**. Names are unique, so there is no `-specialize` and no module per strategy:

```slang
[noinline]
void integrate__Masked__batch(RWStructuredBuffer<float3> c0, StructuredBuffer<float3> c1,
                              StructuredBuffer<uint> mask, Frame u_frame, uint count, uint id_start)
{
    for (uint i = 0; i < count; ++i)
    {
        if (((mask[i >> 5] >> (i & 31u)) & 1u) == 0u) continue;
        float3 a_pos = c0[i];
        float3 a_vel = c1[i];
        integrate(a_pos, a_vel, u_frame);
        c0[i] = a_pos;
    }
}

[shader("compute")]
[numthreads(1, 1, 1)]
void integrate__Masked(uniform RWStructuredBuffer<float3> c0, uniform StructuredBuffer<float3> c1,
                       uniform StructuredBuffer<uint> mask, uniform Frame u_frame,
                       uniform uint count, uniform uint id_start)
{
    integrate__Masked__batch(c0, c1, mask, u_frame, count, id_start);
}
```

- **Argument naming contract** with the glue: `c<k>` column k (RW buffer if written), `mask` (Masked), `x<j>` index per column component (Indexed), `ids` (Indexed, when `[InstanceId]` is used), `u_<param>` uniforms, `count`, `id_start`.
- `in`/`inout` columns are loaded before the call; `out` columns are not. `inout`/`out` columns are stored after the call. `[Component]` params are assembled from and scattered to their field columns.
- `[InstanceId]` is `id_start + i` (Direct, Masked) or `ids[i]` (Indexed).
- The user module and the generated module are compiled together as one module (`-module-name`), so user functions need no visibility modifiers.
- Entry-parameter offsets for the glue's binding plan come from slangc reflection of the generated entries (`binding.offset` per parameter and struct field).
- WARNING: **no empty structs in kernel-visible types.** For an empty struct, reflection reports size 0, but the generated C++ gives it >= 1 byte, which shifts every later offset (S2). The schema validator rejects empty structs in component and uniform types.

## 5. Random access from Slang

`Lookup<C>` and `Region<D>` are implemented **in Slang** in `fabric.slang`. They resolve through the stream's id-page table and the locator streams (01-data-fabric §6.2), which the glue binds read-only:

```
handle → check core.generation → page entry → LINEAR: base + (id - start)·stride
                                              LOOKUP: binary search in key column
                                              SPATIAL: locator → block/slot
```

- Constraint: C must not be writable by any batch running at the same time. The glue proves this or rejects the schedule.
- A stale handle (generation mismatch) returns `found = false`. No fault.

**Implemented in M6a: neighbor queries.** For every spatial domain `schema.slang` gets `Region_<domain>` and `Query_<domain>`:

```slang
[Job("flock")]
[Phase("steer")]
void flock([Field("Transform.pos")] float3 pos, [Field("Velocity.linear")] inout float3 vel, [InstanceId] uint id,
           Region_world near, float radius)
{
    Query_world q = near.sphere(pos, radius);
    uint k;
    while (q.next(k))                       // entries within the sphere, cell by cell
    {
        if (near.id(k) == id)
            continue;
        float3 p = near.Transform_pos(k);   // snapshot of the key and group fields
        float3 v = near.Velocity_linear(k);
        // ...
    }
}
```

- The region reads the domain index (01 §5.5): instance ids plus the key and group fields snapshotted at the start of the phase, sorted by cell. Neighbors are therefore as of the last sync point, which keeps queries deterministic and conflict-free: a job may write `Transform.pos` while another reads neighbors.
- `sphere(center, radius)` and `box(lo, hi)` (M6b) visit the **rows of cells** (along x) overlapping the query, rows in z, y order; a row's cells are contiguous entries (row-major index), so each row is one entry range: two O(1) lookups in the dense prefix table, or two binary searches over the cell table for grids above 2^18 cells. Rows that cannot hold a match (distance from the center to the row, padded by 1/16 cell) are skipped. Within a row, entries come cell by cell (x ascending) and in id order inside a cell.
- `next(e)` yields the matching entries; `next_range(first, last)` (M6b) yields each row's entry range for a plain loop with the caller's own test (same entries, same order). Accessors: `count()`, `id(k)`, `<Component>_<field>(k)` for every snapshot column, `index(x, y[, z])`, `start(index)`, `cell(x, y[, z], first, count)`.
- Measured (M6b, `boids_bench`, 100k boids, 12.5 neighbors each at r = 4, 4-unit cells): 2.7 ms/frame on 32 threads (M6a: 7.0), 23 ms on 1 (M6a: 50); the parallel index build is about 1 ms of it. Spatially ordered dispatch of Region jobs was tried and dropped: 3.5 % faster at 1M boids, slower at small radii.

- **k-nearest** (M6c): `nearest(center, k, max_radius, exclude)` returns a `Nearest_<domain>` with up to 16 entries sorted by squared distance (`count()`, `entry(i)`, `dist2(i)`); `exclude` skips one instance id (usually the caller's), equal distances keep the earlier visited entry, so the result is deterministic.
- Codegen arguments per Region parameter: `rg_` (cell table, `uint4`), `rgi_` (ids), `rgc<i>_` (columns), `rgn_` (cell count). Helpers in `fabric.slang`: `fab_morton2/3`, `fab_cell_coord`, `fab_cell_find`.

**Implemented in M4b** (LINEAR and LOOKUP pages; `Region<D>` is the domain index above, M6a):

```slang
[Job("seek")]
[Phase("steer")]
void seek([Field("Target.h")] uint64_t target, [Field("Transform.pos")] float3 pos,
          [Field("Velocity.linear")] inout float3 vel, Lookup<Transform> transforms, float gain)
{
    Transform t;
    if (transforms.get(target, t))      // false for stale, null and foreign handles
        vel = vel * 0.5 + (t.pos - pos) * gain;
}
```

- `Lookup<C>` (in `fabric.slang`) has `bool has(uint64_t h)` and `bool get(uint64_t h, out C v)`. C is any data component; its generated struct implements `IComponent` (`load` gathers one slot from the arena, lane by lane; matrices row-major, now also the compile flag).
- The glue binds the **arena as read-only 32-bit words** (`StructuredBuffer<uint>`, GPU-friendly: a storage buffer), the block shift and the L1 page-table blocks of `core.generation` and of C. The Slang code walks L1 → L2 → page entry, checks the generation in the core stream, then the LF1 presence bit or the LK1 key search. Arena use is limited to 16 GiB (32-bit word index).
- Handles are `InstanceRef` fields (`uint64_t`). `INSTANCE_NULL` (all ones) never names an instance: the fabric never hands out the last id page. Unset `InstanceRef` fields default to it.
- Rules: a job may not write a component it reads through `Lookup` (build error), and every `Lookup<C>` counts as a read of all fields of C for the solver, so an unordered writer of C in the same phase is an ambiguity (03 §4.1).
- **Resolved references** (P0, 08 §4.3): `resolve(h)` returns `uint3(block word, slot, structural epoch)` (`x = FAB_NO_REF` if stale or missing); `get_at(r, v)` / `set_at(r, v)` skip the page walks and fail on a reference from an earlier structural epoch. A job may store references in `U32x3` fields for later phases of the same frame.
- **`RWLookup<C>`** (P0, 08 §4.2): constraint jobs write the instances they connect. The job declares `[Colored("C.a,C.b")]` (InstanceRef fields); the glue colors its instances greedily in id order (23 colors + a sequential overflow color, targets counted only if they have every RWLookup component) and runs the job once per color, so no two slots of one dispatch reach the same instance. C must have only 32/64-bit fields (stores never share a word); writes stamp the targets' pages for `[Changed]` and the GPU mirror; the colored fields may not be written by jobs (solve-time error).

## 6. Outputs

### 6.1 Column writes

Writes through `out`/`inout` parameters go straight to fabric memory (stored by the generated loop). Each batch owns its slots exclusively, so there are no atomics.

### 6.2 Command buffers (typed)

In ECS terms there are no events and no callback registration: a job that **detects** something records a typed **command** into its batch's command buffer, and the **interested party** executes it in a later phase, as an ordinary job over its own data.

- Each batch gets its own **record segment** with a local counter. Single-threaded per batch, so no atomics.
- At the sync point the glue links the segments in deterministic order `(level, job, batch, record)`.
- Keyed commands are routed to their target instance and read like a component; a stream lives for one frame by default (`lifetime` configurable, only 1 implemented).

**Implemented in M4c (renamed from events in M4d):**

```slang
[Job("fire")]
[Phase("act")]
void fire([Field("Target.h")] uint64_t target, [Field("Weapon.damage")] float dmg, [PerSlot(2)] CommandBuffer<Hit> hits)
{
    Hit h;
    h.amount = dmg;
    h.target = target;              // key field: routes the command to the target
    hits.record(h);
}

[Job("apply")]
[Phase("resolve")]                  // a later phase than every recorder of Hit
void apply([Field("Health.hp")] inout float hp, Commands<Hit> hits)
{
    for (uint k = 0; k < hits.count(); ++k)
        hp -= hits.get(k).amount;
}
```

- **Command types** are declared under `commands` in the schema config (05 §4; `events` is accepted as the earlier name) and compiled into the fabric schema as entries flagged `COMP_COMMAND`; `schema.slang` gets their struct. An optional `key` names an `InstanceRef` field. They never appear in patterns, and jobs cannot bind them as columns, filters or lookups.
- **Record segments**: per job, `CommandBuffer<E>` parameter and batch, a slice of an 8-byte aligned buffer holding `[PerSlot] x slots` commands (Indexed: x items) plus a counter. `record` past the end only counts: the glue reports the excess as `records_overflow` and drops it. The buffers live in the executor (sized when the batch list is rebuilt), not yet in Scratch blocks.
- **Gather** at the sync point after each phase, after the structural commands: segments are appended to the frame's stream of E. Keyed streams are then **delivered**: commands whose key handle is not alive are dropped (`records_stale`), the rest are sorted by `(target id, record index)` with one range per target.
- **`Commands<E>` jobs** run Indexed over the delivered targets that also match the job's components and filters, with per-item `first`/`count` into the sorted stream. Their batch list is rebuilt every frame.
- **Lifetime**: one frame. Streams are cleared at the start of `run_frame`; the host reads them after the frame (`Runtime::stream(e)`: gather order, typed `read::<T>(i, "field")`).
- **Rules** (solver): every recorder of E must run in an earlier phase than a `Commands<E>` consumer, which needs at least one recorder. Recorders of the same type do not conflict with each other.
- **Not yet**: iterating a whole unkeyed stream from Slang, commands recorded by the host, `lifetime > 1`, segments in Scratch blocks.

### 6.3 Structural commands

| Command | Effect at sync point |
|---|---|
| `spawn(pattern, count, init?)` | Allocate contiguous ids from the pattern's pool and fill defaults/init |
| `despawn(handle)` | Free id, bump generation, clear presence |
| `add(handle, C, value)` / `remove(handle, C)` | Change component membership |
| `set_pattern(handle, P)` | Migrate instance to another pattern (id may change → remap table emitted) |

Commands are applied in deterministic order: `(stage, job order, batch index, record order)`.

**Implemented in M4d:** jobs record structural commands through `WorldCommands`:

```slang
[Job("watch")]
[Phase("detect")]
[Changed("Health.hp")]
void watch([Field("Health.hp")] float hp, [Handle] uint64_t me, Lookup<Shield> shields, [PerSlot(2)] WorldCommands world)
{
    if (hp <= 0.0)
        world.despawn(me);
    else if (hp < 30.0 && !shields.has(me))
    {
        Shield s;
        s.strength = hp * 2.0;
        world.add_value(me, s);           // add Shield with this value
        world.remove(me, COMP_Burning);   // COMP_* ids come from schema.slang
    }
}
```

- `despawn(h)`, `remove(h, comp)`, `add(h, comp)` (schema defaults) and `add_value<C>(h, value)`. Records are `[op | payload words << 8, component, handle lo, handle hi, payload]` in the batch's word segment; `add_value` stores the value in C layout through the generated `C.store` (`IComponent` also has `id()` and `words()`).
- Segment size per batch: slots × `[PerSlot]` × (4 + largest component in words). Records that do not fit are dropped and counted (`FrameStats::world_overflow`).
- At the phase's sync point the records join the host's command queue in order `(level, job, batch, record)`, then everything is applied as before: despawns, removals, additions (a value is written whenever the instance has the component afterwards), spawns. Stale handles are dropped.
- `[Handle] uint64_t me` resolves the slot's generation from the core stream in Slang (same fabric view as `Lookup<C>`).
- **Lists** (M4f): `push(h, comp)` (defaults), `push_value<C>(h, value)`, `remove_at(h, comp, k)` (record removals from the back) and `clear(h, comp)` are applied after the component additions, in record order, so a list added at the same sync point can be filled. Counted as `FrameStats::list_ops`; applied ones stamp the instance's page for detectors.
- **Not yet**: `spawn` and `set_pattern` from Slang.

### 6.4 Detectors: change detection (M4d)

A **detector** is a job with `[Changed("C.f, C2")]`: it visits only the id pages where one of the listed columns (or any field of a listed component) changed since the job last ran.

- **Change stamps**: per watched column and id page, the tick of the last write. Only columns some detector watches are tracked, so other writers pay nothing. The glue stamps after each batch: Direct/Masked batches stamp their pages, Indexed batches the pages of their items. Spawns (all required components) and component additions stamp at the sync point; host writes can be marked with `Runtime::mark_changed`.
- **Granularity is the id page** (256 ids): writers never pay per slot, and the detector's own logic decides what counts (`hp <= 0`). Instances on a changed page that did not change are visited too.
- **Tick**: advanced before every level and every sync point. A detector sees stamps newer than its previous run; its batch list is rebuilt on every run.
- **Rules**: `[Changed]` columns count as reads for the solver, so a writer in the same phase must be ordered before the detector (an unordered one is an ambiguity, reported as `Health.hp via [Changed]`). Stamps live in the executor, not in the fabric (not in snapshots).

## 7. Example jobs (validated in spike S5)

```slang
import fabric; import schema;

[Job("drag")] [Phase("simulate")] [With("Alive")]
void drag([Field("Velocity.linear")] inout float3 vel, [Component("Health")] Health health, float k)
{
    vel *= 1.0 - k * (1.0 - health.hp / health.max);
}

[Job("integrate")] [Phase("simulate")] [With("Alive")] [Without("Frozen")] [After("drag")] [BatchBytes(32768)]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}

[Job("age")] [Phase("simulate")] [With("Alive")]
void age([Field("Age.ticks")] out uint ticks, [InstanceId] uint id, Frame frame)
{
    ticks = id * 3 + frame.index;
}
```

Access sets: `drag` {Health.hp R, Health.max R, Velocity.linear RW}, `integrate` {Transform.pos RW, Velocity.linear R}, `age` {Age.ticks W}. The `Velocity.linear` conflict is ordered by `[After("drag")]`.

Where the glue gets its information:

| Need | Source |
|---|---|
| Which functions are jobs | Slang reflection of the job module's declarations: every function with `[Job]`. With the C API, module discovery uses an anchor function compiled into the same translation unit (S5). With the COM API, `IModule::getModuleReflection` (S3) |
| Name, phase, filters, order, batch size | Function user attributes (`[Job]`, `[Phase]`, `[With]`, `[Without]`, `[After]`, `[BatchBytes]`). List arguments are comma-separated strings |
| Column binding, access mode | Parameter user attributes (`[Field]`, `[Component]`, `[InstanceId]`) and modifiers (`in`/`out`/`inout`) |
| Element types and sizes | Parameter and struct-field type reflection (scalar, vector, matrix) |
| Param-block layout | slangc reflection of the generated entries |

A RON manifest may override attributes (D4). Attribute declarations are `[__AttributeUsage(_AttributeTargets.Function)] struct JobAttribute { string name; }`, with `_AttributeTargets.Param` for parameter attributes.

## 8. Error handling

- Jobs cannot throw. Out-of-range accesses are prevented by construction: the generated loop runs `i < count`, and Indexed slots come from glue-built index arrays.
- Debug builds: generated entries are compiled with bounds checks, the sanitizer is enabled (01-data-fabric §7), and NaN checks on float outputs are optional (`debug.nan_check`).
- A kernel that faults in JIT mode is quarantined: it is removed from the schedule, its last good version is restored, and an error is reported.

## 9. Toward GPU (non-normative)

The same per-slot job functions and segment lists can drive GPU entries (codegen emits `numthreads(64)` per-thread entries that call the job function, 07 §5), because blocks are relocatable and contain no pointers, and Slang targets both. Nothing in v1 may rule this out. In particular, no CPU-only behaviour may leak into kernel semantics.

## 10. Implementation status (M2)

`crates/se-slang` and `crates/se-exec` implement §1–§4 and §7 for LF1 data:

- **Engine `fabric.slang`** (`crates/se-slang/slang/`): job and parameter attributes plus the engine uniform `Frame { float dt; uint index; }` (mirrored in Rust as `se_exec::Frame`).
- **Generated `schema.slang`**: one `public struct` per data component, field types spelled `float`, `uint`, `vector<float,3>`, `matrix<float,4,4>`, … (`field_type_spelling`). Core and tag components get no struct. Component and field names must be Slang identifiers.
- **Validation** against the compiled fabric schema: every `[Field]` type must equal the schema field's spelling (e.g. `"Transform.pos" is vector<float,3> in the schema, but the parameter is vector<float,2>`), `[Component]` parameters must have the component's generated struct type, and `[With]`/`[Without]` names must exist and not overlap.
- **Build**: user job files + generated entries are compiled as one module through slang-llvm (`SLANG_LLVM_SCALARIZE=1`, `-fvk-use-c-layout`, host CPU features) and linked into a DLL; reflection + compile ≈ 0.16 s + 1.9 s for three jobs. The Slang C API used for discovery is the deprecated one; moving to the COM API is spike S3.
- **Indexed** (M4a): the `__Indexed` entries generated since S5 now run whenever a required component of a page lives in an LK1 block (03 §9). Optional components need no parameter form of their own: a job that names one (`[Field]`, `[Component]`, `[With]`) runs over the instances that have it, `[Without]` over those that do not.
- **Lookup** (M4b): `Lookup<C>` parameters (§5). Codegen adds the arguments `fw`, `fshift`, `fgen` and `l_<param>`, and builds each `Lookup` once per batch, outside the slot loop.
- **Regions** (M6a–M6c): `Region_<domain>` parameters (§5), sphere and box queries, row ranges, k-nearest. Job function names `count`, `id_start`, `mask`, `ids`, `fw`, `fshift`, `fgen` are reserved (generated entry arguments would shadow them); the `[Job]` name is free. Deferred: `iterate: cell` (a job run once per cell): it has no defined way to write per-instance results, and instance jobs already read their cell through `Region.cell(...)`.
- **Command buffers** (M4c, renamed in M4d): `CommandBuffer<E>` and `Commands<E>` parameters (§6.2). Codegen adds `b_`/`bn_`/`bc_<param>` (segment, counter, capacity; built once per batch) and `q_`/`qf_`/`qc_<param>` (sorted stream, per-item first and count; built per slot).
- **List spans** (M4f): span columns also take `sr<k>` (the LookupN range column); `sc<k>` = 2 selects it, and the span covers the instance's `len` elements from its `start` (writes past `len` are ignored). Empty spans read element 0 of the pool, never out of the block.
- **Spans** (M4e): `Span<T>`/`RWSpan<T>` columns take `c<k>` plus `sn<k>` (elements per instance), `su<k>` (u8 `used` column) and `sc<k>` (counted?). The span is built per slot at element `slot * sn<k>`; indices are clamped to the capacity. A `[Field]`/`[Component]` parameter or `Lookup<C>` on a component that is LinearN in any pattern is a build error (`bind it with [Span(...)]`). `WorldCommands.add_value` on a LinearN component writes the value into every element.
- **Detectors and structural commands** (M4d): `[Changed]` (§6.4), `WorldCommands` (`w_`/`wn_`/`wc_<param>`) and `[Handle]` (§6.3).
- **Not yet**: hot reload (M5), JIT (S3), the planned parameter forms (§1.1: flat LKN iteration, `Rng`); writing a counted span's `used` count from Slang (host only: `Fabric::set_count`).
