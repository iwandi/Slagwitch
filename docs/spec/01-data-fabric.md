# Slang-Eng — Specification 01: Data Fabric

Status: **Draft v0.2**

The Data Fabric is the single store for all engine data. It is driven by configuration, has no code-level types, and makes no heap allocations.

---

## 1. Arena

- At startup the host reserves **one contiguous virtual address range** (`fabric.arena_reserve`, e.g. 16 GiB). It is not committed yet.
- Pages are committed when a block is allocated. They may be decommitted on free (policy `fabric.decommit = lazy | eager | never`).
- The arena is the only memory the fabric uses. No other allocator exists inside the fabric.
- Offset 0 is the **Root Block** (§9). Its position is fixed so the fabric can bootstrap from a raw memory image.

## 2. Blocks

### 2.1 Size and alignment

- The block size is `2^order` bytes, with `order ∈ [min_order, max_order]`. Defaults: `min_order = 12` (4 KiB), `max_order = 22` (4 MiB). Both come from config.
- Every block is aligned to its own size. This allows buddy allocation and lets any address inside a block find the block start by masking.
- `BlockRef = (u32)(offset >> min_order)`. With 4 KiB units, a u32 addresses 16 TiB. `BlockRef::NONE = 0xFFFF_FFFF`.

### 2.2 Allocation

- A **buddy allocator** over the arena. Buddy of a block: `ref ^ (1 << (order - min_order))`.
- Free lists are **intrusive**. A free block stores its free-list links in its own header.
- Per-order free-list heads and the split/merge bitmap live in **Allocator Blocks**, which are themselves fabric blocks reachable from the Root Block.
- Each worker thread keeps a small cache of free blocks per order (a "magazine"), refilled in batches. Allocation therefore needs no global lock in the common case.
- Allocation never calls the system heap. Commit/decommit are the only OS calls.

### 2.3 Block kinds

| Kind | Holds |
|---|---|
| `Root` | Arena descriptor, allocator roots, schema chain head, directory roots, epochs |
| `Allocator` | Buddy bitmaps and free-list heads |
| `Definition` | Compiled schema: components, fields, patterns, string table, job metadata |
| `Directory` | Id-page tables, spatial cell maps, stream descriptors |
| `Data` | Component data in one of the five formats (§5) |
| `Command` | Deferred structural commands (per worker, per stage) |
| `Scratch` | Per-frame transient data: segment lists, masks, gather indices, command segments |

### 2.4 Block header (64 bytes, one cache line)

| Offset | Field | Type | Notes |
|---|---|---|---|
| 0 | `magic_kind` | u32 | Magic number (24 bits) + kind (8 bits) |
| 4 | `order` | u8 | Block size exponent |
| 5 | `format` | u8 | Data blocks only: `LF1`, `LFN`, `LK1`, `LKN`, `SPATIAL` |
| 6 | `layout` | u8 | `SoA` or `AoS` |
| 7 | `flags` | u8 | e.g. `FULL`, `SORTED`, `DIRTY_STRUCT`, `MIGRATING` |
| 8 | `schema_epoch` | u32 | Schema version this block's layout was built from |
| 12 | `stream_id` | u32 | Owning component stream (or definition chain id) |
| 16 | `next` | BlockRef | Chain link |
| 20 | `prev` | BlockRef | Chain link |
| 24 | `inst_start` | u32 | Linear formats: first instance id covered |
| 28 | `capacity` | u32 | Slots (instances, or elements for LKN) |
| 32 | `count` | u32 | High-water mark / used slots |
| 36 | `live` | u32 | Occupied slots (for occupancy-driven repatterning) |
| 40 | `struct_version` | u32 | Bumped on any structural change inside the block |
| 44 | `columns_off` | u16 | Offset of the column descriptor table |
| 46 | `payload_off` | u16 | Offset of the first payload byte |
| 48 | `aux` | 16 bytes | Format-specific (spatial cell key, repeat count, …) |

**Column descriptor** (one per field, directly after the header): `{ field_id: u16, elem_size: u16, offset: u32, stride: u32, write_version: u32 }`.
`write_version` records the stage counter at which the column was last granted write access. It drives `Changed<T>` queries (03-glue §2).

All payload columns are 64-byte aligned.

## 3. Schema in the fabric

- Configuration is compiled by the host (04-host) into a binary **Schema** and written into a chain of `Definition` blocks. The chain is reachable from the Root Block.
- The schema holds: component definitions (fields, scalar types, vector widths, alignment, default values), pattern definitions, id-pool definitions, spatial domains, job metadata and a string table.
- Every component and field has a stable `id` (u16) and a **layout hash**. Identity uses the name or a declared alias. The layout hash detects changes during reload (§8).
- The schema is versioned by `schema_epoch`. Data blocks record the epoch they were built with, so that migration knows what is stale.

**Scalar types:** `u8 u16 u32 u64 i8 i16 i32 i64 f16 f32 f64 bool32`, vectors `Tx2 / Tx3 / Tx4`, matrices `f32x3x3 / f32x4x4`, fixed arrays `T[n]` and `InstanceRef` (a u64 external handle).
There are no pointers and no variable-length fields inside a component. Variable-size data uses `LookupN` (§5.4).

## 4. Instances and identity

### 4.1 Ids

- `InstanceId`: a u32 dense index.
- `Handle` (external, stored in `InstanceRef` fields): `(generation: u32) << 32 | index`. `Handle::NULL` = all ones: the last id page is never handed out, so it never names an instance (M4b). `InstanceRef` fields default to it.
- Two **core streams** always exist and are always stored linear across the whole used id space:
  - `core.generation : u32`, used to validate handles.
  - `core.pattern : u16`, the pattern that owns the instance (0 = dead).

### 4.2 Id pools

- The id space is divided into **id pages** of `2^p` ids. Default `p = 8`, so 256 ids per page.
- Each pattern draws ids from an **id pool**. A pool grows by claiming whole **id extents**: aligned runs of pages, sized from the pattern's block capacity.
- Spawning N instances of a pattern allocates **contiguous ids** whenever possible. Their components then land in the same linear blocks, contiguously.
- Id reuse policy per pool: `lowest` (fill holes first, default), `fifo` or `never`.
- When an id is freed its generation is bumped. Handles that still point at it become stale and are detected on lookup.

Instances of one pattern therefore cluster in id space. This clustering is what makes positional (linear) addressing work.

## 5. Block formats

Each format is a different mapping `(instance, [slot]) → data address`. In SoA layout all formats store fields as separate columns. AoS interleaves the fields per slot.

### 5.1 `LinearFixed1` (LF1): one component, one slot per instance

- Covers ids `[inst_start, inst_start + capacity)`. `inst_start` is aligned to an id page, and `capacity` is a multiple of `2^p`.
- Address: `column.offset + (id - inst_start) * column.stride`.
- A **presence bitmap** (1 bit per slot) marks which instances in range actually have the component.
- When `live == capacity` the block is flagged `FULL` and iteration can skip mask checks.
- The best format for components that most instances of a pattern have.

### 5.2 `LinearFixedN` (LFN): one component, N fixed repeats per instance

- Like LF1, but every instance owns `n` consecutive slots (`aux.repeat = n`). Examples: 4 wheels, 8 inventory slots, 64 bone matrices.
- Address: `offset + ((id - inst_start) * n + k) * stride`, with `k ∈ [0, n)`.
- Optional per-instance `used: u8` column when `counted = true`. Kernels iterate `k < used`.
- Presence bitmap per instance, as in LF1.

> Decided (D1): "n repeats" means N copies of **one** component per instance. Several different components share a block only in spatial groups (§5.5).

### 5.3 `Lookup1` (LK1): one component, sparse instances

- For components only a few instances have (`OnFire`, `Selected`, …), or for scattered ids.
- Payload: a **key column** (u32 instance ids) plus dense data columns.
- Keys are kept as a **sorted run** plus a small **unsorted tail** for inserts during the frame. The tail is merged at sync points. Lookup: branchless binary search on the sorted run, then a linear scan of the tail.
- Removal: tombstone (key = `NONE`), compacted at sync points.
- The header records `[key_min, key_max]` in `aux` so the block can be pruned without searching.
- Dense iteration covers the data columns directly. That is the main reason this format exists.

### 5.4 `LookupN` (LKN): one component, variable count per instance

- A multimap: instance → 0..m elements (buffs, child lists, contact points).
- Payload: sorted key column, a `{ start: u32, count: u16, cap: u16 }` range column per key, and an element pool (the SoA data columns).
- When one instance's elements outgrow the block, the extra elements go into a **continuation block** chained from it. The range entry points into the chain.
- Kernels choose an iteration mode: per element (flat) or per instance (span `start..start+count`).

### 5.5 `Spatial` (SP): data partitioned by space

- Belongs to a **spatial domain** declared in config: 2D or 3D, world bounds, minimum cell size (a power of two in world units), and a **key field** such as `Transform.pos`.
- A project may declare **multiple domains** (D8), for example a 3D `world` and a 2D `ui`. Each domain has its own cell directory and locator stream. A pattern stores spatially in at most one domain.
- Each block covers one **cell** of an implicit quadtree/octree, identified by a Morton key and level (in `aux`).
- A spatial block may co-locate a **component group** (several components declared in the pattern), stored as SoA. Neighbor-heavy kernels then read position, velocity and other fields from the same block.
- Payload: an instance-id column plus the group's data columns. The slots are dense and unordered (swap-remove).
- **Split**: when `count > capacity`, the cell splits into 4/8 children, each one level finer. **Merge**: when the children's combined occupancy drops below `merge_threshold`, they merge.
- **Rebin**: at sync points, instances whose key field left their cell's bounds move to the correct cell (03-glue §6).
- Because data moves with position, the id-page table cannot point to a fixed block. A per-instance **locator** core stream (`core.locator.<domain>: {block: BlockRef, slot: u32}`, stored LF1) resolves id → slot. The fabric maintains it on every move.

**Implemented in M6a (domain index):** domains are part of the schema (binary v3: a 64-byte `DomainDef` per domain after the defaults, `PatternDef::domain`, flag `PCOMP_GROUP` on the group components; v2 schemas still load). A pattern with `default: Spatial(domain, group)` is indexed in the domain; its components are stored Linear1. The **domain index** is derived data owned by the glue, not stored in fabric blocks: at the start of every phase with a job that queries the domain, it collects every live instance of the domain's patterns (page by page from the key column), computes its cell on a uniform grid of `cell_size` cells over `bounds` (coordinates clamped to the edge cells) and the cell's **row-major index** (`x + nx * (y + ny * z)`; M6a used Morton keys, M6b switched because a row of cells is then one contiguous entry range), radix-sorts by (index, id) and snapshots the key field and every group field in that order (SoA), with a cell table `(index, first entry, entries)` and, for grids of at most 2^18 cells, a **dense prefix table** `(first, count)` for every cell (M6b). The build runs in parallel on the worker pool (M6b): workers gather disjoint page ranges, the radix sort reads their parts directly, workers scatter disjoint output ranges. Jobs read it through `Region_<domain>` (02 §5), so neighbors are as of the last sync point. Not yet (M6b): co-located cell blocks, locator streams, adaptive split/merge (`split_at`, `merge_threshold` are stored but unused), incremental rebin of movers only.

**M6c: incremental rebin and the M6 decisions.** The index watches its snapshot fields with the change stamps of 02 §6.4 and rebuilds only what changed since its last build: nothing (a static world) → **reused**, zero cost; only values changed and no instance left its cell → the changed pages are **updated in place** (parallel); a cell crossing, a structural change (spawn, despawn, add/remove) or host writes through `Runtime::fabric_mut` (not change-tracked) → **full parallel rebuild** (now with a parallel radix sort). Decisions taken in M6c, after measurement: **co-located cell storage and locator streams are not part of M6**: data stays in its pattern's formats and the index is a derived snapshot. Ordering instance iteration by cell, the main locality benefit of cell blocks, gave 3.5 % at 1M boids (M6b), and neighbor reads of fields written in the same stage need the snapshot anyway; they remain a possible later optimization. **`split_at` / `merge_threshold` are reserved**: they size storage cells; a sorted-range index over the finest grid has no cell blocks to split, and query cost depends on cell size relative to the query radius, not on occupancy.

### 5.6 Format summary

| Format | id → data | Iteration | Typical use |
|---|---|---|---|
| LF1 | arithmetic | dense with mask | common components |
| LFN | arithmetic | dense, n per instance | fixed arrays |
| LK1 | binary search | dense data, no mask | rare components |
| LKN | binary search + range | flat or per instance | variable lists |
| SP | locator stream | per cell, dense | position-driven, neighborhood |

## 6. Streams, directory and chains

### 6.1 Stream

A **stream** is all storage of one component across all instances. One component is **not** required to sit in one block, and not even in one format. Different id ranges (owned by different patterns) can use different formats for the same component.

The **stream descriptor** (in a Directory block) holds: component id, page-table root, chain heads per format, spatial domain (if any), total live count and `struct_epoch`.

### 6.2 Id-page table

The core invariant:

> **Per stream, every id page maps to at most one block, or is marked spatially indirected.**

- The table is a two-level radix structure stored in Directory blocks. L1 is indexed by `id >> 20`. L2 is indexed by `(id >> 8) & 0xFFF`, which gives 4096 entries × 8 B = 32 KiB per L2 block. L2 blocks are allocated lazily.
- Page entry (u64): `{ block: BlockRef, tag: u8 (ABSENT|LINEAR|LOOKUP|SPATIAL), page_in_block: u16, … }`.
- Resolving `id → address` costs two dependent loads plus arithmetic for linear pages, plus one search for lookup pages, plus one locator load for spatial pages.
- The page table can also be bound read-only to kernels, so random access works from Slang (02-execution §5).

### 6.3 Chains

Blocks link through `next`/`prev` for:
1. **Stream iteration**: blocks of one format in a stream are chained in ascending `inst_start` / key order.
2. **Overflow**: LKN continuation blocks, and spatial cells during a split.
3. **Large definitions**: a schema bigger than one block.
4. **Per-worker sequences**: command buffers and scratch.

Chains are always made of BlockRefs, never pointers.

**Block linking for kernel outputs and asset blobs (planned, spec 15 §2.1).** Kernels already work in 64 KiB chunks from an arena of this allocator, linked through a chunk table per array; their outputs are copied into asset blobs once (`add_asset_parts`). The next step is the fabric adopting such chains as blobs: an asset index entry pointing to a chunk table instead of one contiguous run, `Asset<T>` (CPU and GPU mirror) reading element i through it (chunk `i >> shift`, slot `i & mask`, or `base + i * stride` when the chunks are consecutive), and LookupN lists growing by continuation chunks instead of rebuilding their block.

## 7. Concurrency and change tracking

- **Column writes** during a stage need no lock. Safety comes from the schedule (03-glue §4). The unit of exclusive access is `(stream, block, column)`, i.e. field level by default (D10). `Pipeline.write_granularity: Component` coarsens it to `(stream, block)`.
- **Structural changes** never happen during a stage: spawn, despawn, add/remove component, LK insert/remove, spatial move, block alloc/free for data. They are recorded as commands in per-worker `Command` blocks and applied at sync points.
  - No exceptions in v1 (D6). LK1/LKN inserts also go through commands. Exclusive mid-stage `Append` into lookup tails is a possible later optimization.
- `struct_version` (per block) and `struct_epoch` (per stream) increase on structural changes. The glue uses them to invalidate cached query results.
- `write_version` (per column) increases when write access is granted. `Changed<T>` filters use it.
- **Debug sanitizer**: each block carries a shadow atomic access word. A batch sets reader/writer bits on entry and clears them on exit. A conflict triggers an immediate fault naming both jobs.

## 8. Patterns and repatterning

### 8.1 Pattern

A pattern is config that maps a class of instances to storage:

- the components the instance class carries, with defaults
- for each component: format, block order, layout (SoA/AoS), repeat `n`, spatial group
- id pool and reuse policy
- adaptation thresholds (§8.3)

Patterns are data, not types. Two patterns may share components with different formats.

### 8.2 Repatterning engine

Repatterning means moving data for a set of id pages (or cells) from one block layout to another. It runs at sync points as parallel tasks:

1. Allocate target blocks in the new layout.
2. Copy and convert columns. Fill new fields with defaults and apply conversion rules.
3. Swap the page-table entries (and locators) atomically for the affected pages.
4. Free the source blocks and bump `struct_epoch`.

The same engine serves three triggers:

| Trigger | Example |
|---|---|
| **Config reload** | `Health` changes from LK1 to LF1 for pattern `unit` |
| **Occupancy adaptation** | An LF1 block with `live/capacity < low_water` for `k` frames → LK1. A dense LK1 key range → LF1 |
| **Compaction** | Tombstones or holes above a threshold, LKN fragmentation |

A per-frame **time budget** (`fabric.repattern_budget_us`) caps the work. Unfinished work continues at the next sync point. Pages in transit are flagged `MIGRATING` and stay readable from the source until the swap.

### 8.3 Dynamic definition reload: minimal change

When the config changes, the schema compiler builds a new schema and **diffs** it with the current one. Only streams with a different layout hash are touched.

| Change | Data action | Kernel action |
|---|---|---|
| Component added | New empty stream | Regenerate types; affected jobs recompile |
| Component removed | Free stream (or keep with `retain_removed`) | Jobs using it fail validation → error report, old schedule kept |
| Field added | Rewrite affected blocks; fill default | Recompile jobs using the component |
| Field removed | Lazy: column marked dead until compaction | Recompile |
| Field type changed | Rewrite with conversion rule (`convert = cast/default/fn`) | Recompile |
| Renamed | Zero cost if `aliases` declared, else treated as remove + add | Regenerate |
| Default changed | None (new instances only) | None |
| Pattern format/order/layout changed | Repattern only that pattern's pages | None (views hide layout, 02-execution §4) |
| Spatial domain params changed | Rebuild the domain's cells | None |

Optional `split = "field"` per component stores each field in its own stream. Adding or removing a field then never rewrites existing data, at the cost of more blocks and pointers.

The whole reload is **transactional**. If compilation, validation or migration planning fails, the running schema and schedule stay active and the error is reported.

**Implemented in M5a (copying migration):** `se_schema::plan_migration` diffs the running schema with the new one by name (component `aliases` for renames) and builds a `MigrationPlan`: per new component its source, per field `Copy` (same type), `Cast` (`migrate: Cast`, lane by lane with Rust `as` semantics, missing lanes default), or `Default` (new field or `migrate: Default`; `Keep` copies the bits of an equally sized type). A type change without a rule, `migrate: Fn`, a removed pattern with live instances or a changed `extent_pages` of a pattern with extents are errors. `Fabric::migrate` then builds a **new fabric** next to the old one: every old extent is re-created at the same id pages, the generation of every id that ever existed is copied (handles stay valid, stale ones stale), live ids are re-spawned with defaults and their data copied per plan; fixed arrays and lists element by element, as many as both sides hold. Components dropped from a pattern lose their data; new required ones get defaults. The source fabric is never modified, so a failure anywhere leaves it running. **M5b: unchanged streams move as blocks.** A component whose fields, storage format (incl. repeat, counted, optional) and block order are the same in the old and the new pattern is not re-spawned: its blocks are copied whole (one memcpy each, header re-stamped, pages re-mapped), and so are the core streams (pattern ids remapped in place when the numbering changed). Only the extents whose pattern stores a component differently go through the per-instance path. `migrate_stats` reports `blocks_copied`, `bytes_copied` and `instances_converted`. Measured (`cargo run -p se-fabric --release --example migrate_bench`, 1M instances x 5 components, 161 MiB): one field added to one component 116 ms (129 MiB copied whole), a field added to every component 460 ms, snapshot memcpy 15 ms. Still open: in-place repatterning under a per-frame time budget with `MIGRATING` pages (§8.2), and per-column copies for changed components.

**M5c: in place.** `Fabric::reload_in_place(schema, plan)` migrates the running fabric without a second one. A component whose fields and storage (format, flags, repeat, block order) are the same in every mapped pattern is **kept**: its stream descriptor (page table and blocks) moves to its new component id untouched. Changed components are rebuilt into new blocks of the same arena, reading the old values through the old page tables and self-describing old blocks; linear-to-linear changes with the same repeat convert **page by page, column by column** (memcpy for copied fields), others instance by instance. Ids, generations, pools and extents stay where they are. *Prepare* allocates the new schema, stream and pool directories and switches the root to them; every failure (allocation, conversion) frees what prepare allocated and points the root back, leaving the fabric as it was. *Commit* cannot fail: pattern ids remapped in the core stream, kept blocks re-stamped with their new component id, old directories and the old blocks of rebuilt or removed components freed. Measured (1M instances x 5 components, 161 MiB): one field added to one component **6.5 ms** in place vs 121 ms copying; a field added to every component 32 ms vs 491 ms. The full `validate` runs in debug builds only (it scans the whole world). Still open: time-budgeted repatterning with `MIGRATING` pages, reload of arena parameters in place.

## 9. Root block and snapshots

The Root Block (offset 0, `min_order` sized) contains: magic number and fabric version, arena reserve size, min/max order, allocator block refs, schema chain head, stream directory head, global epochs, id-pool table ref, and the current frame/stage counter.

The fabric has no pointers and is self-describing, so:

- **Snapshot** = write the committed blocks plus the root to disk.
- **Restore** = map or read the blocks back, validate magic, version and checksums, and continue. No serialization code per component.
- Debug tools can inspect a snapshot with the schema alone.

## 10. Invariants (testable)

1. Every allocated block is `2^order` bytes and aligned to `2^order`.
2. No fabric data contains a raw pointer.
3. Per stream, each id page maps to ≤ 1 block or is spatially indirected.
4. Linear block `inst_start` is page-aligned. `capacity` is a multiple of the page size.
5. `live ≤ count ≤ capacity`. The popcount of the presence bitmap equals `live`.
6. Structural state changes only at sync points.
7. `core.generation` and `core.pattern` exist for every allocated id.
8. The steady-state frame loop performs no heap allocation.

## 11. Implementation notes (M1, `crates/se-fabric`)

Decisions made while implementing M1. They refine the sections above.

| Topic | M1 implementation |
|---|---|
| Allocator state (§2.2) | Free-list heads and counts per order, `brk` and the allocated-block count live in the **Root Block**. No separate Allocator blocks are needed (the kind is reserved). Free lists are intrusive and doubly linked through the free blocks' headers, so a buddy can be unlinked in O(1) when merging |
| Growth | `[0, brk)` is carved into blocks; above `brk` the reservation is untouched. Carving a block of order k aligns `brk` up to 2^k and turns the gap into correctly aligned free blocks, so buddy arithmetic holds everywhere. Merging stops at `max_order` and at `brk` |
| Commit | A block is committed when it is handed out. A free block keeps its **first page committed** (its header must stay readable for merging); its tail may be uncommitted (carve gaps, later decommit) |
| Directory geometry (§6.2) | L1 = 4096 × u32 (`page >> 12`), L2 = 4096 × u64 (`page & 0xFFF`). The 64-byte header pushes each table into the next order: **L1 = order 15, L2 = order 16**. The spare half of an L2 block is reserved for per-page metadata (e.g. GPU-mirror dirty bits, 07 §4.4). Page entry: `block (32) | tag (8) | page_in_block (16)`. `BlockRef(0)` (the root) doubles as "no directory" |
| Id pages | `PAGE_BITS` fixed at 8 (256 ids per page) in M1 |
| Id pools (§4.2) | Per pattern: a chain of **Pool blocks** (order 16) holding extent slots `{ start_page, free }` plus an allocation bitmap (1 bit per id). Extents are `extent_pages` (a power of two) and **aligned to their size**. Spawn takes the lowest free ids first (`reuse: lowest`) and reports contiguous runs |
| LF1 tiling (§5.1) | Pattern streams tile **within each extent**: block k covers pages `[ext + k·ppb, min(ext + (k+1)·ppb, ext_end))`, so a block never spans two patterns' ids. The block order comes from the pattern (default 16) and is shrunk while the block still covers a whole extent. Core streams tile absolutely with order 16 |
| LF1 layout | Header, column descriptors (16 B each), presence bitmap, then one 64-byte-aligned column per field. Capacity is a multiple of the page size. The bitmap offset is kept in `aux[0..4]` |
| Lifetime | An LF1 block is freed when its `live` drops to 0. Core-stream blocks are never freed: `core.generation` must survive despawn for stale-handle detection |
| Spawn / despawn | New slots get schema defaults (or zero); `core.pattern` = pattern id. Despawn clears presence, sets `core.pattern = 0`, bumps `core.generation` and frees the id in its extent bitmap |
| Snapshot (§9) | Streamed block by block (`write_snapshot`): allocated blocks in full, free blocks as header page + zeros. The image is valid at any base address; restore re-validates every invariant |
| Validation (§10) | `Fabric::validate` checks invariants 1–5 and 7 over the whole arena. 6 is by API shape (structural calls exist only on the single-threaded host API in M1). 8 is a test with a counting global allocator |
| `no_std` | The core builds without `std` and `alloc`. The `std` feature adds only the schema builder and snapshot file helpers |
| Schema source | RON config compiled by `crates/se-schema` (04 §3, 05 §9) into the builder's binary format |
| Dispatch API (M2) | `id_page_end`, `struct_epoch`, `page_block(c, page) -> (block, slot)`, `presence_raw(block)`, `column_raw(block, field)`: raw pointers for the glue, valid until the next structural change |
| Schema v3 (M6a) | Spatial domain table (`DomainDef`: name, dims, key component/field, bounds, `cell_size`, `split_at`, `merge_threshold`), `PatternDef::domain` (+1, 0 = none), `PCOMP_GROUP`. `SchemaBuilder::domain(DomainSpec)`, `PatternSpec::spatial(domain, group)`; `Schema::{domain_count, domain, find_domain, pattern_domain}`. `Fabric::for_each_extent` lists id extents per pattern |
| Schema v2 (M4a) | Pattern entries are 8 bytes: `{ comp, format, flags }`. `format` is LF1 or LK1 per component, flag `OPTIONAL` marks optional components |
| LK1 (§5.3, M4a) | **One LK1 block per extent and component**, mapped on every page of the extent with tag `LOOKUP`. Layout: header, column descriptors, a sorted u32 key column (offset in `aux[0..4]`, covered pages in `aux[4..8]`), then one 64-byte-aligned column per field; `count = live` = elements, `capacity` = element capacity. Inserts keep the keys sorted directly (memmove), so there is no unsorted tail and no tombstones: structural changes happen only at sync points (D6), where an O(n) shift per change is cheap at LK1 sizes. A full block moves into one of twice the capacity; an empty block is freed and its pages unmapped. Lookup is a binary search |
| Optional components (M4a) | A pattern lists them separately; they start absent. `add_component` (schema defaults) and `remove_component` work for LF1 (presence bit) and LK1 (key insert/remove) and bump `struct_epoch`. Despawn removes every present component. `NotOptional` / `NotInPattern` errors guard required components |
| LookupN (§5.4, M4f) | **One LKN block per extent and component**, mapped with tag `LOOKUP` like Lookup1 and sharing its sorted u32 key column (`aux[0..4]`, pages in `aux[4..8]`, `capacity` = key capacity). Per key a range `{ start: u32, len: u16, cap: u16 }` (`aux[8..12]`) into a pool of elements: one 64-byte-aligned column per field, pool capacity and fill in a meta word pair (`aux[12..16]`). A list that outgrows its room moves to the pool's end with twice the room (min 4); when the pool is full the block is rebuilt with the lists compacted in key order, each list's room reset to its length rounded up to a power of two and the pool sized to 1.5× that total (this also reclaims removed lists and room left by shrunk lists) and the root `struct_epoch` is bumped. No continuation blocks: the block grows instead. Host API: `list_push` (defaults, returns the index), `list_remove(k)` (order kept), `list_clear`; `get`/`read_at`/`write_at`/`count`/`repeat_of` see the list. Dispatch API: `list_ranges_raw`, `block_capacity` = pool capacity |
| LinearN (§5.2, M4e) | Pattern entries carry `repeat` (u16, in the former pad) and flag `COUNTED`; `PatternSpec::linear_n(comp, repeat, counted)`. LFN blocks (`format = LFN`) are LF1 blocks whose field columns hold `repeat` elements per instance (instance `slot` starts at element `slot * repeat`; `ColumnDesc::stride` = element size × repeat); `aux[4..6]` = repeat, `aux[8..12]` = offset of the u8 `used` column of counted blocks. Spawn and add write the default into every element; `used` starts at 0. Host API: `get`/`read`/`write` take the whole value (`[T; n]`), `read_at`/`write_at` one element, `repeat_of`, `count` (used or repeat), `set_count` (clamped). Dispatch API: `block_repeat`, `used_raw` |
| In-place reload (M5c) | `Fabric::reload_in_place(schema, plan) -> MigrationStats` (std; `blocks_copied` = blocks kept in place), `Fabric::arena_config`. Old page tables are read with `locate_l1` / `value_l1` (block-local data only) |
| Migration (M5a/M5b) | `Fabric::migrate(arena, schema, plan) -> Fabric` and `migrate_stats` (+ `MigrationStats`) (std feature, load time; §8.3), `MigrationPlan`, `FieldMap::{Default, Copy, Cast}`, `pattern_live`, `pattern_extents`. Extents can be claimed at a given id page (`new_extent_at`); unchanged streams and the core streams are copied block by block |
| Command types (M4c/M4d) | Schema entries flagged `COMP_COMMAND` in `ComponentDef::flags`; bits 8..16 = key field index + 1 (0 = unkeyed). `SchemaBuilder::command(name, fields, key)`, `Schema::is_command`, `command_key`. A key must be a u64 (`InstanceRef`) field; patterns cannot list command types. Command data is not stored in the fabric (02 §6.2) |
| Lookup view (M4b) | `lookup_view() -> LookupView { words, word_count, block_shift, generation_l1 }` and `stream_l1(c)`: what kernels need to resolve handles themselves (02 §5). Header words read there: `inst_start` 6, `count` 8, `aux[0..4]` 12; column descriptor k at byte `64 + 16k` |
| Dispatch API (M4a) | `page_loc(c, page) -> Linear { block, slot } \| Lookup { block }`, `lookup_keys(block)`, `lookup_lower_bound(block, id)`, `block_capacity(block)`. `for_each_block` visits both formats (`BlockView::format`, `keys()`) |

**Measured** (release, Ryzen 9 9950X3D, 1M instances of a 3-component pattern): spawn 11.7 ns/instance (1.2 ms per 100k, slightly above the 1 ms target in 00 §6), despawn 48 ns, re-spawn into single-id holes 90 ns, full `validate` 6.5 ms, snapshot of 60 MiB 5.5 ms, restore + validate 12 ms.

**Deferred** (not in M1): Definition chains for schemas larger than one block, the decommit policy, per-worker block magazines (M3), change versions on column writes (M3), schema diff and repatterning (M5), flat per-element iteration over LKN (M4: LK1 in M4a, LFN in M4e, LKN per instance in M4f), spatial (M6). LK1 `[key_min, key_max]` pruning (§5.3) is not needed while the page table maps every page of an extent to its block. Known costs to optimize: despawn scans a pool's extents linearly, and each spawn run re-resolves blocks per id range.
