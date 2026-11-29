# Slang-Eng — Specification 03: Glue Layer

Status: **Draft v0.2**

The glue connects the fabric with execution. It **solves the execution graph**, **queries the fabric** and **binds data to kernels**, then dispatches work across threads. It is written in Rust.

---

## 1. Inputs and outputs

**Inputs**
- Compiled schema (01-data-fabric §3)
- Job set: Slang reflection data (parameters, attributes) merged with the job manifest (05-config §4)
- Pipeline config: phases, explicit order, sync points, thread settings

**Outputs**
- **Static Plan** (rebuilt on schema or job change): a validated job DAG with stages and sync points
- **Frame Plan** (built each frame, mostly cached): batches, bound parameter blocks, task dependencies

## 2. Queries

### 2.1 Query definition

| Element | Meaning |
|---|---|
| `read` / `write` / `out` | Fields with their access mode, from the job function's parameter directions (`in` / `inout` / `out`, 02 §1.1) |
| `opt` | Optional components (planned `[Opt]` parameter form) |
| `with` / `without` | Membership filters that bind no data |
| `changed` | Only blocks whose `write_version` is newer than this job's last run |
| `pattern` | Restrict to listed patterns, i.e. their id pools |
| `region` | Spatial filter: domain plus shape (AABB or sphere), from params |
| `iterate` | `instance` (default), `element` (LFN/LKN flat), `cell` (spatial) |
| `lookup` | Components read randomly (`Lookup<C>`) |

### 2.2 Resolution into segments

Resolution runs over **id pages** using the stream page tables (01-data-fabric §6.2):

1. **Candidate pages.** Start from the page range of the selected id pools (or all used pages). Prune pages where any required stream is `ABSENT`. Prune by `changed` using block `write_version`.
2. **Classify each page** by the tags of the required streams:
   - all `LINEAR` → candidate for **Direct/Masked**
   - any `LOOKUP` → **Indexed**, with the sparsest stream as the **driver**
   - region query or spatial driver → **Spatial**
3. **Masks.** For Direct candidates, AND the presence bitmaps of the required streams and AND NOT the `without` streams, word by word (256 ids = 4 × u64 per page). All-ones → `Direct`. Otherwise `Masked`, with the mask written to Scratch.
4. **Merge** contiguous pages whose streams map to the same blocks and the same strategy into one **segment**. A segment holds `{ strategy, id_start, count, per-field base+stride, mask ref?, index refs? }`.
5. **Indexed segments**: iterate the driver's dense data. For every other required stream, compute the slot index (arithmetic for linear, search for lookup) into a per-stream index array in Scratch. Drop instances where a required stream is missing.
6. **Spatial segments**: map the region to Morton ranges to cells to spatial blocks. Co-located group components are `Direct` within the cell. Components outside the group are `Indexed` through the locator.

### 2.3 Caching

- Each query caches its segment list keyed by the `struct_epoch` of every stream involved, plus the schema epoch.
- On a change, only the pages of blocks whose `struct_version` changed are reclassified. Unchanged segments are reused.
- The `changed` filter is applied per frame on top of the cached segments. It is a cheap version comparison.
- Steady state with no structural change: query cost ≈ 0.

## 3. Batching

- A segment is split into **batches** of `batch_size` slots. The default is chosen so that a batch is ~16–64 KiB of touched data: `batch_size = clamp(target_bytes / bytes_per_slot, 64, 16384)`, rounded to a multiple of 64 so mask words slice cleanly. A kernel call costs ≈ 50–60 ns (S4), so batches below ~4096 slots should be packed.
- Small segments of the same job and strategy may be **packed** into one task, as a list of sub-batches, to cut scheduling overhead.
- Each batch receives a **parameter block** in Scratch (02-execution §2.2), filled from a per-entry **binding plan** precomputed from reflection: column `{ptr, count}` pairs, mask/index refs, uniforms, `count`, `id_start` and its command segments. No name lookups at dispatch time: S5 bound by string-keyed lookups per batch, which is the likely reason it reached 89 % instead of ~100 % of Rust.
- Batch order is deterministic: `(segment order by id, slice index)`.
- **Determinism scope (D7):** same machine, same build and same inputs give bit-identical results. That covers replays and debugging. Results across machines are not guaranteed, so fast float math and per-CPU codegen stay allowed.

## 4. Execution graph

### 4.1 Static solve (job level)

1. **Access sets.** Per job, a set of `(stream, field, mode)` with `mode ∈ {R, W, RW, Append, LookupR}`, and a flag if it issues structural commands.
2. **Conflicts.** Two jobs conflict if they touch the same `(stream, field)` and at least one writes. Field level is the default (D10). With `write_granularity: Component`, any shared component counts as a conflict. `Append` conflicts only with readers of that event stream. `LookupR` conflicts with any writer of that stream.
3. **Ordering sources**, in priority order:
   1. Phases (an ordered list in the pipeline config)
   2. Explicit `before` / `after` (jobs or labels)
   3. Data flow: a `Commands<E>` consumer runs after every recorder of E (in a later phase), a `[Changed]` detector after the writers it watches
   4. For an unresolved conflict inside a phase: `pipeline.ambiguity = error | warn | declaration_order` (default `error`)
4. **Pattern disjointness.** If two conflicting jobs' `pattern` filters select disjoint id pools, the conflict is dropped. They touch different blocks by construction.
5. **DAG + validation.** Detect cycles (error with the cycle path). Check that `Lookup<C>` readers are never concurrent with writers of C.
6. **Sync points.** Inserted at the end of every phase that issued commands, and wherever a later job's query depends on structure changed by an earlier job (`[Sync]` to force one). Fewer sync points means more parallelism. The solver reports where each one came from.

The result is the **Static Plan**, an ordered list of stages separated by sync points. Each stage is a DAG of job nodes.

### 4.2 Frame refinement (batch level)

- Each job node expands into its batches.
- Dependency granularity, set by `pipeline.dependency_granularity`:
  - `job` (v1 default): every batch of B waits for all batches of A.
  - `block`: a batch of B waits only for the batches of A that touched the same blocks. Downstream work can then start on finished blocks while A is still running elsewhere.
- Tasks get a **priority** from the critical-path length in the static DAG.

## 5. Scheduler

- A Rust **work-stealing pool**: `threads = cores − reserve` (config), one deque per worker.
- **Affinity first (S4).** Each batch has a *home worker*, derived from its block range and stable across frames, so the same worker touches the same blocks every frame and finds them in its own L2. Workers drain their home batches first and steal only when idle. In S4 a dynamic shared queue was up to **10× slower** than stable affinity on cache-resident data (1M slots, 32 threads: 0.155 vs 0.016 ms).
- **SMT-aware pinning** (`threads.pin = true`): fill one hardware thread per physical core first, then the SMT siblings. Naive pinning to logical CPU t doubled up cores in S4. For cache-resident stages, 16 pinned physical cores beat 32 SMT threads.
- Tasks are fixed-size records in per-frame Scratch. Dependency counters are atomics in the same records. **No allocation per task.**
- A task = `(job entry fn, specialization, param block ref, dependents list ref)`.
- The main thread joins as a worker during stage execution.
- The frame loop is `for stage in plan: run(stage DAG) → sync point → next stage`.

## 6. Sync points

Done at each sync point, in order:

1. **Collect** per-batch structural and typed command segments in deterministic order.
2. **Apply commands** grouped per stream, parallel across streams: spawns (contiguous id allocation from pools), component add/remove, despawns, pattern changes.
3. **LK maintenance**: merge unsorted tails, compact tombstones.
4. **Spatial rebin**: for every spatial domain whose key field was written this stage, find slots whose key left their cell, move them, update locators, then split or merge cells.
5. **Repatterning** within budget (01-data-fabric §8.2).
6. **Epoch bump** for changed streams, which invalidates affected query caches.
7. **Validate** in debug builds: the invariants of 01-data-fabric §10 on the touched blocks.

Work in steps 2–5 is itself split into tasks on the same scheduler.

## 7. Hot reload integration

On a new schema or new kernel binaries, the glue:

1. Re-solves the Static Plan with the new access sets. On failure it keeps the old plan.
2. Drops the query caches of changed streams.
3. Waits until the end of the frame, then switches function pointers, plan and schema epoch in one swap.

**M5c:** the swap has two halves: `prepare_swap(executor, options)` solves and changes nothing (dropping the result abandons it), `commit_swap(prepared, schema_changed)` cannot fail. A host migrates the fabric in place between them, so a kernel or plan failure never leaves new data under old kernels. `swap` is both halves at once.

**Implemented in M5a:** `Runtime::swap(fabric, executor, options)` between frames. It solves the new plan first and changes nothing if that fails; then the new executor adopts the old one's uniform values (by job and parameter name, same size), the fabric is replaced for config reloads (queued host commands are dropped: component ids may differ), and every watched page is marked changed so detectors look at everything once. Segment caches are per executor, so they start empty. The driver is `se_host::Engine` (04 §6).

## 8. Diagnostics

| Output | Content |
|---|---|
| Plan dump | Stages, DAG, sync-point reasons, ambiguity report (text + Graphviz) |
| Frame trace | Per-batch start/end per worker (Chrome trace format) |
| Query stats | Segments by strategy, mask density, indexed ratio, cache hits |
| Fabric stats | Blocks by kind/format/order, occupancy histogram, repattern backlog |

A high **Indexed ratio** or a low **mask density** marks a pattern that should change format. The engine can suggest the change or apply it automatically (adaptive repatterning).

## 9. Implementation status (M2, `crates/se-exec`)

| Topic | M2 implementation |
|---|---|
| Segments (§2.2) | Built by walking id pages `0..id_page_end`. A page takes part when every required component (column components + `[With]`) has an LF1 block for it. Its mask is the AND of their presence words minus the `[Without]` components' presence. Consecutive pages merge while every column component continues in the same block, so a segment never spans two blocks of a column |
| Indexed segments (§2.2, M4a) | A page where any required component is in an LK1 block is **Indexed**. Its mask is the AND of LF1 presence words and the LK1 keys falling into the page (minus `[Without]`, either format). Instead of a single driver stream, every present id is visited in ascending order and each column component gets its element index: LF1 slot arithmetic, or an LK1 cursor that only moves forward through the sorted keys. Indices go into per-component `x<j>` arrays plus `ids`; consecutive pages share a segment while every column component stays in the same block. Batches cut the item list (batch pages × 256 items). `c<k>` points at slot 0 of the block with the block's element capacity as count |
| Caching (§2.3) | Per job, keyed by the fabric's `struct_epoch` (bumped by every spawn/despawn and component add/remove). Segment column pointers and index arrays stay valid until the next structural change |
| Stream-epoch caches (P1b) | Job segments, Lookup/RWLookup bindings, colorings and spatial indexes are rebuilt when `Fabric::epoch_of(deps)` changes: the per-stream structural epochs of the components they depend on plus the arena size. Structure elsewhere (e.g. contacts spawned every frame) leaves them cached. `[Colored]` jobs with the same colored instances share one incremental coloring |
| Spatial index (M6a/M6b) | `Executor::build_indexes_par(jobs, fabric, workers, par)` (the runtime passes its pool; `build_indexes` is the serial form) rebuilds the index of every domain the given jobs query: extents of the domain's patterns (`for_each_extent`); workers gather disjoint page ranges (key and group columns resolved once per page, present slots in id order, row-major cell index) into their own parts; a stable LSD radix sort (8 bits per pass) whose first pass reads the parts in order, tagging entries with their part; workers scatter disjoint output ranges of ids and SoA columns; a run-length cell table and, for small grids, the dense prefix table; then every Region entry template is pointed at it. At the start of each phase. No allocation or zero-fill once warm. `Executor::index_stats` gives entries, cells and gather / sort / scatter times; `FrameStats::spatial` counts indexed instances **M6c:** `build_indexes_par(..., force)`: the snapshot fields are change-tracked; with no newer stamp on the domain's pages the index is reused, with value changes only (no cell crossing) the changed pages are updated in place on the workers (`IndexMode::{Full, Updated, Reused}` in `IndexStats`), otherwise rebuilt with a parallel radix sort (per-worker histograms, bucket-major offsets). The runtime forces a full rebuild after the host took `fabric_mut` |
| LookupN segments (M4f) | LKN pages carry tag `LOOKUP`, so they always join Indexed segments: the item is the instance, `x<j>` its key position, and the span reads `start`/`len` from the range column (`sr<k>`, bound with the block's key count). Column bases point at the pool (`block_capacity` elements) |
| LinearN segments (M4e) | Segments keep per column the block's repeat and its `used` column. Direct/Masked batches bind `count × repeat` elements starting at `first × repeat`; Indexed batches bind slot 0 with `capacity × repeat` elements; `x<j>` stays the instance slot, the span starts at `x<j> × repeat` |
| Change stamps (M4d) | Per watched column and id page, the tick of the last write (`AtomicU32`, relaxed: one writer per column per level). Stamped by `dispatch_batch` after the kernel, and at sync points for spawns and additions. Detector jobs skip pages with no newer stamp and rebuild their batches every run |
| Structural commands (M4d) | `Executor::gather_world` links the phase's `WorldCommands` segments in plan order and decodes them; the runtime appends them to its command queue and applies everything at the sync point (despawns, removals, additions with values, spawns) |
| Command buffers (M4c) | Per sync point, after the commands: `Executor::gather_commands` links the phase's record segments in plan order (levels, jobs, batches) and delivers keyed streams (alive targets, sorted by target id and emission order). `Commands<E>` jobs AND the page masks of their components with the delivered targets and always run Indexed, one item per target, with `ib`/`ic` ranges beside `x<j>` and `ids`. Solver: a `Commands<E>` consumer must run in a later phase than every recorder of E. `FrameStats::{records, records_overflow, records_stale}` |
| Lookup binding (M4b) | On every rebuild the glue writes the fabric view (`Fabric::lookup_view`: arena words, block shift, `core.generation` L1) and each `Lookup<C>`'s stream L1 into the job's entry templates. The solver treats `Lookup<C>` as a read of every field of C (component granularity: of C); conflicts are reported as `Health.hp via Lookup<Health>` |
| Batches (§3) | Whole pages, so mask words slice cleanly. Default target ~256 KiB of touched data (fits a 1 MiB L2), clamped to 16–64 pages (≥ 4096 slots: a call costs ~50–60 ns, S4). `[BatchBytes]` overrides with a 1-page minimum. A batch whose mask is all ones runs `Direct`, otherwise `Masked` |
| Binding plans | Per entry: a parameter-block template (uniforms set by name through `set_uniform`, written once) plus the offsets of `c<k>`, `mask`, `count`, `id_start`. Dispatch copies `layout.size` bytes, writes pointers and counts and calls the entry. No name lookups and no allocation after warm-up (tested) |
| Mask ABI | The glue keeps 64-bit presence words. The generated loop reads them as `StructuredBuffer<uint>` (same bytes on little-endian), so the count is given in 32-bit words |
| Static solve (§4.1, M3) | `plan::solve`: phases from `pipeline.ron` (or first use), `[After]` edges inside a phase (an `[After]` on an earlier phase is implied, on a later phase an error), conflicts per field (or per component with `write_granularity: Component`) when at least one side writes. A conflict with no path between the jobs is an ambiguity: error (default), warning, or declaration order. Cycles are always errors. Levels = longest path; a sync point follows every phase. `Plan::dump` prints it |
| Worker pool (§5, M3) | `pool::Pool`: persistent workers plus the caller as worker 0; broadcast of a `&dyn Fn(worker)` per level; idle workers spin, yield, then park. SMT-aware pinning (`cpu_for`: physical cores first) |
| Frame loop (§5, §6, M3) | `runtime::Runtime::run_frame(dt)`: sets the `Frame` uniform of every job that takes one, runs each level's batches on the pool, then applies queued commands at the phase's sync point: despawns, component removals, component additions, spawns (M4a: `Commands::add_component` / `remove_component`); commands on handles that are stale by then are dropped. **Affinity first**: a level's batch list is split into one contiguous range per worker, stable while the structure is unchanged; finished workers steal from the others' ranges |
| Determinism | Results do not depend on thread count or scheduling: batches of one job cover disjoint slots, and conflicting jobs are in different levels. Tested bit-exact against a Rust reference on 1, 4 and 32 threads, for LF1-only worlds (M3) and for a mixed LF1/LK1 world with optional components and add/remove commands every frame, where Direct, Masked and Indexed batches all run (M4a, `tests/mixed.rs`) |

**Measured, M3** (`examples/frame_bench`, 1M `integrate` frames, pinned, `crowd` pattern): 1 thread 0.174 ms, 2: 0.096, 4: 0.053, 8: 0.031, **16: 0.018 ms**, 32 (SMT): 0.025 ms. Scaling is near-linear across physical cores; SMT siblings hurt, as S4 predicted. Affinity keeps each worker's slice cache-resident across frames, so effective bandwidth exceeds DRAM. Stealing touches only a few batches per frame.

**Measured, M2** (1M `integrate`, single thread, release, 9950X3D): 0.258 ns/slot = 86 % of an AVX2 Rust loop when the pattern uses 64-page extents and 256 KiB blocks (128 segments, 192 batches); 0.274 ns/slot = 77 % with the default 16-page extents and 64 KiB blocks (512 segments). **Segment length is the lever**: blocks and extents bound how long a batch can be, so large patterns should use larger `extent_pages` and `block_order`. The Masked path runs 0.67 ns/slot at 75 % live: the per-slot branch blocks vectorization (later optimization: compute all slots and blend the stores).
