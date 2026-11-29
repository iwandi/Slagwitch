# Slang-Eng — Specification 00: Overview

Status: **Draft v0.2** · 2026-11-28 · Spec only, no implementation yet.

## 1. Purpose

Slang-Eng is an ECS-style game engine built for **mass iteration on many cores**.
It has three big blocks:

| Block | Role | Language |
|---|---|---|
| **Data Fabric** | Stores all engine data in power-of-two blocks. The layout comes from configuration, not from code types. | Rust (core) |
| **Execution** | Worker jobs (kernels) that read data from the fabric and transform it. | **Slang**, compiled for the CPU |
| **Glue** | Solves the execution graph, queries the fabric, binds the data to kernels and dispatches them across threads. | Rust |

A thin **Host** (Rust) does the bootstrap: memory reservation, threads, the Slang compiler, loading config and watching files for hot reload.

```
            config (components, patterns, jobs, pipeline)
                               │
                  ┌────────────▼────────────┐
                  │   Schema Compiler (Host)│──► generated Slang types
                  └────────────┬────────────┘
                               │ compiled schema (stored in fabric)
┌──────────────┐   query /   ┌─▼────────────┐   bind views /   ┌──────────────┐
│ Data Fabric  │◄────────────┤    Glue      ├─────────────────►│  Execution   │
│ (blocks)     │  segments   │ graph+sched  │   dispatch       │ Slang kernels│
└──────▲───────┘             └──────▲───────┘                  └──────┬───────┘
       │      structural commands   │ command streams                 │
       └────────────────────────────┴─────────────────────────────────┘
```

## 2. Spec documents

| # | Document | Contents |
|---|---|---|
| 00 | this file | Goals, principles, glossary |
| 01 | [Data Fabric](01-data-fabric.md) | Arena, blocks, formats, directory, instances, repatterning |
| 02 | [Execution](02-execution.md) | Slang kernel model, CPU ABI, views, command buffers |
| 03 | [Glue](03-glue.md) | Queries, segments, execution graph, scheduler, sync points |
| 04 | [Host](04-host.md) | Rust crates, bootstrap, safety model, hot reload driver |
| 05 | [Configuration](05-config.md) | Config file formats with examples |
| 06 | [Roadmap & decisions](06-roadmap.md) | Milestones, spikes, risks, decision log |
| 07 | [GPU-resident rendering](07-rendering.md) | Vulkan, GPU fabric mirror, GPU jobs, render graph, GPU-driven draws |
| 08 | [Physics](08-physics.md) | Rigid bodies as Slang jobs on the fabric: box3d's Soft Step solver, graph-colored constraint jobs, substeps |
| 09 | [Time and animation](09-time-animation.md) | Clocks and phases on clocks (bullet time, UI time); channel animation with Slang resolvers |

## 3. Design principles

**P1 — Data defined by config.** Components, fields, layouts and patterns are declared in config files. The engine core has no Rust or Slang type for "Position". Slang types are *generated* from the config.

**P2 — Everything in the fabric.** All runtime engine data lives in fabric blocks. That includes the schema (definitions), directories, allocator metadata, command buffers and frame scratch. **The steady-state frame loop makes zero heap allocations.**

**P3 — Power-of-two blocks, relative references.** Every block has a size of 2^k bytes and is aligned to its own size. Data inside the fabric never holds raw pointers, only `BlockRef` and offsets. The fabric can therefore be relocated, snapshotted and memory-mapped as it is.

**P4 — Positional identity.** Instance ids are dense integers. Linear blocks cover aligned id ranges, so `id → address` is arithmetic, with no hashing in the common case.

**P5 — Layout adapts at runtime.** Each block format is a *pattern* choice. Patterns can change at runtime: through a config reload, or automatically from occupancy. Only the affected blocks are rewritten.

**P6 — Kernels are pure transforms.** Slang kernels use only stack data. They read and write the views that are bound to them and record into per-batch command buffers. Structural changes (spawn, despawn, add or remove a component) are deferred commands.

**P7 — The schedule proves safety.** Kernels touch fabric memory with no locks. The glue builds a schedule in which no two concurrent batches alias a writable column. In debug builds a sanitizer checks this at runtime.

**P8 — CPU simulation, GPU-resident rendering.** Simulation jobs run on the CPU. Rendering is GPU-resident (07): render-relevant fabric data is mirrored to the GPU unchanged, because blocks are relocatable and pointer-free. GPU jobs read it with the same generated Slang types.

**P9 — Minimal host.** Rust handles memory, threads, compilation, scheduling and I/O. Game logic lives in Slang and config.

## 4. Glossary

| Term | Definition |
|---|---|
| **Arena** | One large virtual-memory reservation. The fabric's only memory source. |
| **Block** | A 2^k-byte region of the arena, aligned to its own size, with a 64-byte header. |
| **BlockRef** | A `u32` naming a block: `arena_offset >> min_order`. |
| **Order** | log2 of a block's size in bytes. |
| **Component** | A named set of fields declared in config, e.g. `Transform { pos: f32x3, rot: f32x4 }`. |
| **Field / Column** | One member of a component. In SoA layout each field is a contiguous column inside a block. |
| **Instance** | An entity. Identified by `InstanceId` (u32 index) plus a generation for external handles. |
| **Id page** | An aligned range of `2^p` instance ids (default 256). The unit of directory mapping. |
| **Stream** | All storage for one component across all instances. It is a set of blocks of possibly mixed formats. |
| **Format** | How a block maps instances to data: `LinearFixed1`, `LinearFixedN`, `Lookup1`, `LookupN`, `Spatial`. |
| **Pattern** | A config rule that says which format, block order and layout to use for which instances and components. |
| **Id pool** | A reserved id range used by a pattern, so that its instances get contiguous ids. |
| **Chain** | A linked sequence of blocks (`next`/`prev` BlockRefs), used for iteration order, overflow and large definitions. |
| **Job / Kernel** | A Slang compute entry point that transforms data. A job is a kernel plus its query and its config. |
| **Query** | A job's declared data needs: components with access modes, filters and region. |
| **Segment** | A query result unit: a run of instances whose data can be addressed the same way. |
| **Batch** | A slice of a segment handed to one worker as one task. |
| **Sync point** | A barrier where deferred commands are applied and the structure changes. |
| **Epoch** | A counter of structural or schema changes, used to invalidate caches. |

## 5. Scope of v1

In scope: the fabric with all five formats, Slang CPU execution, the glue graph and scheduler, config hot reload, a headless test host, benchmarks, and **GPU-resident rendering** (Vulkan, fabric mirror, GPU-driven draws; added 2026-11-28, see 07).

Out of scope for v1: audio, networking, editor, GPU *simulation* jobs beyond rendering (e.g. GPU physics), ray tracing, scripting languages other than Slang.

## 6. Initial performance targets (to validate in M1–M3)

| Scenario | Target |
|---|---|
| Integrate 1M instances (read `Velocity`, read/write `Transform.pos`), 16 cores | ≥ 70 % of measured memory bandwidth; < 1 ms |
| Scheduler overhead per batch | < 1 µs |
| Batch spawn of 100k instances from one pattern | < 1 ms at sync point |
| Query re-resolution when structure is unchanged | ~0 (served from cache) |
| Heap allocations per frame in steady state | **0** |
