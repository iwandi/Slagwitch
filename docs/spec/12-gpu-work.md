# 12 — GPU work: GPU jobs, procedural geometry, UI layout on the GPU

Status: **W0–W3 implemented** (2026-11-29); §9 records what was built, where it differs and what is measured. Spec 07 planned GPU compute jobs (`[GpuJob]`, §5) and GPU-resident components (`gpu: Gpu`, §4.3) for later (M8b). Spec 11 moved the UI's quad building onto the GPU. This spec makes jobs themselves run on the GPU, generates geometry from pure data in the mesh shader, and moves the UI layout there. §7 lists the milestones (W0–W3), §8 the open questions.

## 1. Principles

- **One job language, two places to run.** A `[GpuJob]` is a Slang job function like a CPU job: the same parameter attributes, the same per-slot body. The glue generates a GPU entry (one thread per instance id) instead of the CPU batch loop.
- **Data written on the GPU lives on the GPU.** A component a GPU job writes is GPU-resident: dense columns in a GPU buffer, never copied back. CPU jobs may not touch it (build error); hosts and tests read it through an explicit, latent readback.
- **Generate, don't store, what is pure data.** Shapes with a fixed topology (boxes, spheres, tori, prisms, frusta) are generated per instance per frame in the mesh shader from a few parameters: no mesh assets, any resolution, level of detail for free.
- **Fill the GPU from the inner dimension.** Small element counts (UI) are parallelized across their inner work (characters, quads, tiles) and kept free of dependent global-memory chains (spec 11 §12 measured why).

## 2. GPU-resident components (W0)

- A component written (`out` / `inout`) by any GPU job is **GPU-resident**. The config's `gpu: Gpu` documents it (spec 07 §4.3); the glue derives it from the GPU jobs.
- Storage: one persistent GPU buffer owned by the renderer, one column per GPU-resident component, `c_stride` bytes per instance id (C layout, generated `load_c` / `store`), sized to the fabric's id range (grown with it; new rows are zero).
- Presence stays the fabric's: an instance has the component if its pattern does. Structure is mirrored as for `gpu: Mirror` components (page tables and blocks), so GPU code tests presence with `fab_locate` on the mirror and finds the values in the GPU column.
- CPU jobs that read or write a GPU-resident component are rejected at build time. `Renderer::read_gpu(comp, id)` copies a value back (waits for the GPU): for tests and tools, not gameplay.

## 3. GPU jobs (W1)

```slang
[GpuJob("ui_layout")]
[Phase("ui")]
void ui_layout([Component("UiRect")] UiRect rect, [Component("UiNode")] UiNode node, [Handle] uint64_t me,
               [Component("UiLayout")] out UiLayout layout, Lookup<UiRect> rects, Lookup<UiNode> nodes,
               Lookup<UiStack> stacks, GpuView view) { ... }
```

| Parameter | On the GPU |
|---|---|
| `[Field("C.f")]`, `[Component("C")]`, `in` | C mirrored (`gpu: Mirror`) or GPU-resident |
| `out`, `inout` | C GPU-resident only |
| `[Handle]`, `[InstanceId]` | as on the CPU |
| `Lookup<C>` | C mirrored (the generated page-table walk runs on the mirror unchanged) |
| `Asset<T>` | asset blobs in the mirror |
| `GpuView` (engine struct) | filled by the renderer: screen size, time, time step, frame |
| other uniforms (scalars, vectors) | `Renderer::set_gpu_uniform(job, name, value)` |
| `[With]`, `[Without]` | filter the instances like on the CPU |
| `WorldCommands`, `CommandBuffer`, `Commands`, `Region_*`, `RWLookup`, spans, scopes, relations | not on the GPU (W1); a build error |

- **Build.** `se_slang::build_jobs_with` discovers `[GpuJob]` declarations next to CPU jobs, validates them against the schema, leaves them out of the CPU module and writes the GPU wrapper source (`gpu_jobs.slang`, compiled with the job files into one SPIR-V module) plus a description: entry, phase, required components, the components it binds and their residency, lookups, assets, uniforms. `JobModule::gpu_jobs` / `Executor::gpu_jobs` carry it.
- **Run.** `Renderer::load_gpu_jobs` compiles the SPIR-V and makes one compute pipeline per job. Every frame, after the mirror sync and before culling, the renderer dispatches the GPU jobs in the order of the project's phases (declaration order within a phase), one thread per id of the id pages holding the job's first required component, with a barrier between jobs. Each job reads a parameter block (page list, L1 blocks, column offsets, uniforms) through a push-constant offset.
- **Ordering with the CPU.** GPU jobs see the frame's mirror: everything CPU jobs wrote this frame. Nothing flows back within the frame.

## 4. Procedural renderables (W2)

```ron
"Procedural": (fields: [ (name: "shape", ty: U32), (name: "segments", ty: U32), (name: "params", ty: F32x4) ], gpu: Mirror),
```

- An instance with `Transform`, `Renderable` (color; `mesh` null) and `Procedural` is drawn from its parameters: no mesh asset.
- Shapes (`params` per shape): `BOX` (half extents xyz), `SPHERE` (radius), `TORUS` (major, minor radius), `FRUSTUM` (bottom radius, top radius, height: cylinders and cones), `PRISM` (outer radius, inner radius, height, twist: regular polygons with inner = outer, stars otherwise; `segments` points; flat shaded).
- Every shape is a few patches (u × v quad grids): smooth patches are cut into tiles of up to 7 × 7 quads (64 vertices, 98 triangles), flat ones into tiles of up to 16 unshared quads; a mesh workgroup generates one tile.
- `proc.slang`: the cull (one thread per id of the pages holding `Procedural`: frustum test of the shape's bounding sphere, level of detail by halving `segments` while the projected size is small, tiles appended per wave) and `procMeshMain` (vertices and triangles of a tile, the scene's lighting). The pass runs next to the meshlet draw in the scene pass. `Procedural` may be mirrored (CPU jobs set it) or GPU-resident (a GPU job animates it).

## 5. The UI layout on the GPU (W3)

- `ui_layout` becomes a GPU job writing `UiLayout`, now GPU-resident; `UiRect`, `UiNode` and `UiStack` become mirrored. The UI pass reads `UiLayout` from its GPU column.
- The layout runs every frame on the GPU (no change records, nothing uploaded for it); the CPU uploads only changes of rects, nodes, styles and texts.
- Hit testing and tests read layouts back (`Renderer::read_gpu`, one or two frames late in a running game).

## 6. Where it lives

| Piece | Crate / file |
|---|---|
| `[GpuJob]` discovery, validation, GPU wrapper codegen, `GpuJob` descriptions | se-slang (`discover`, new `gpu`) |
| `GpuView` | se-slang `fabric.slang` |
| GPU columns, GPU job pipelines and dispatch, `read_gpu`, `set_gpu_uniform` | se-render (`renderer`, new `gpujobs`) |
| Procedural cull and mesh shader | se-render `shaders/proc.slang` |
| GPU `ui_layout` | se-ui `ui/jobs/ui.slang` |

## 7. Milestones

| W | Deliverable | Exit test |
|---|---|---|
| **W0** | GPU-resident components: residency from GPU job writes, GPU columns, `read_gpu`, CPU access rejected | A CPU job reading a GPU-written component fails to build; GPU columns grow with the id range |
| **W1** | `[GpuJob]`: discovery, codegen, pipelines, dispatch in phase order, uniforms, `GpuView` | A GPU job computes a value from mirrored fields, a lookup and a uniform for 10 000 instances; `read_gpu` matches the CPU reference; a second job in a later phase reads the first one's output |
| **W2** | Procedural renderables: five shapes, tiles, cull, LOD, the draw | Offscreen pixels of each shape match the same shape as a generated mesh asset; LOD lowers the triangle count of far shapes; validation clean |
| **W3** | `ui_layout` on the GPU; geowars uses it and procedural shock-wave rings | The spec 11 layout and rendering tests pass with the GPU layout; geowars HUD unchanged; no `UiLayout` uploads |

## 8. Open questions

| Id | Question | Assumption |
|---|---|---|
| WQ1 | Persistent GPU-generated meshes (variable topology built once on the GPU into a mesh pool) | Later: fixed topologies are generated per frame (W2); variable ones (triangulation, meshlet clustering) stay on the CPU |
| WQ2 | GPU jobs writing records (spawns, commands) back to the CPU | Later, with a readback ring one or two frames late |
| WQ3 | GPU jobs over mirrored components written in the same frame by CPU jobs of a later phase | Not possible: GPU jobs run after the whole CPU frame |
| WQ4 | Default values of GPU-resident components | Rows start zeroed; jobs with `out` parameters define them |

## 9. Implemented (W0–W3)

| W | Result |
|---|---|
| W0 | GPU-resident components: the components GPU jobs write (`GpuJobSet::resident`); one column per component in a GPU buffer, **one copy per frame slot**: a frame's jobs read the last frame's copy and write their own, so no frame waits for the previous frame's readers (§9 deviations). Columns grow with the id range (values kept, new rows zero). `Renderer::read_gpu(rt, comp, id)` copies the last rendered frame's value back. CPU jobs reading or writing a GPU-resident component, and `Lookup<C>` of one in a GPU job, fail the build. |
| W1 | `[GpuJob("name")]` (fabric.slang `GpuJobAttribute`, engine uniform `GpuView`). `se_slang::gpu`: validation (fields, components, handle, instance id, `Lookup<C>`, `Asset<T>`, 32-bit scalar and vector uniforms, `GpuView`, `[With]` / `[Without]`; everything else rejected), the wrapper `gpu_jobs.slang` (one entry per job, compiled with the job files into one SPIR-V module against the jobs' own `schema.slang`), `JobModule::gpu` / `Executor::gpu_jobs`. `Renderer::load_gpu_jobs(rt, phases, out_dir)` makes the pipelines, mirrors what the jobs read (`GpuJobSet::mirrored`) and the structure of what they write; every frame the jobs run in phase order after the mirror sync, one thread per id of the pages holding their first component, parameters through a push-constant block offset. `Renderer::set_gpu_uniform`. A module with only GPU jobs builds (an empty CPU entry keeps the library linkable). |
| W2 | `shaders/proc.slang`: `Procedural { shape, segments, params }` (mirrored, or GPU-resident when a GPU job writes it); box, sphere, torus, frustum, prism (polygon or star); patches cut into smooth tiles (7 × 7 quads) and flat tiles (16 quads); the cull walks the pages holding `Procedural`, halves `segments` with distance (LOD, `Renderer::lod_px`), appends tiles per wave; one mesh workgroup per tile inside the scene pass. `GpuStats::proc_tiles`, `proc_triangles`. |
| W3 | `ui_layout` is a GPU job writing the GPU-resident `UiLayout`; `UiRect`, `UiNode`, `UiStack` are mirrored; the UI pass reads the layout column. `Ui::set_screen` is gone (the layout uses the renderer's size through `GpuView`). Geowars draws shock waves as procedural tori animated by the GPU job `shock_ring` (`Procedural` GPU-resident). |

**Tests**: `se-render/tests/gpujobs.rs` (two GPU jobs over 10 000 instances against a CPU reference: mirrored fields, a lookup through a link, a host uniform and `GpuView`; the later phase reads the earlier one's output; an `inout` counter keeps its value across frames through the double-buffered columns; instances without a `[With]` component are skipped; a CPU job reading a GPU-resident component fails to build), `se-render/tests/procedural.rs` (each shape against the same shape as a CPU mesh asset: box pixel-identical, the others overlap by more than 96 % with mean color differences under 14 of 255; far spheres drop from 4096 to at most 512 triangles), `se-ui/tests/ui.rs` (the spec 11 layout, text, rendering and upload tests with the GPU layout, read back at 800 × 600, 1024 × 768 and 640 × 360). Validation clean; geowars windowed and offscreen clean.

**Measured** (RTX 4070 Ti, geowars offscreen, the same frames with and without `--nohud`): early in a run the HUD costs 0.03 ms of GPU time (0.07 against 0.04 ms); on the busiest frames 0.2 ms (0.56–0.59 against 0.33–0.36 ms), against 0.07–0.09 ms with the CPU layout of spec 11. The GPU layout walks each element's ancestors through `Lookup`s: every lookup is a chain of dependent page-table and generation reads, over a mirror the CPU rewrites almost every frame in this game (enemy spawns are structural), so the chains miss the caches as the frames get busy (WQ5). Without the HUD the game's GPU time also rose on busy frames (0.20 → 0.33–0.36 ms): the shock rings, their GPU job and the extra mirrored columns (`Body`, `Lifetime`).

| Deviation from §1–§8 | Why |
|---|---|
| GPU-resident columns are double-buffered (one copy per frame slot) | With one copy, a frame's jobs had to wait for the previous frame's UI and procedural passes to finish reading (a write-after-read barrier at the top of the frame). Jobs process all their instances every frame, so the copies stay consistent; `inout` reads the last frame's copy |
| `Lookup` in GPU jobs passes structural epoch 0 | Resolved references (`get_at`) are not used by GPU jobs yet; `get` is unaffected |
| GPU jobs compile against the `schema.slang` of the job build (kept in `GpuJobSet::schema`) | The renderer writes its own `schema.slang` (without the project's prelude) into the same output directory |
| `Ui::set_screen` removed | The layout runs at the renderer's size (`GpuView.screen`) |

| Open | |
|---|---|
| WQ1–WQ4 | As in §8 |
| WQ5 | Cheaper GPU layout: walk the UI tree in one workgroup in shared memory (elements resolved once), or resolved references (`get_at`) cached per element, so ancestor walks do not chain page-table reads |
| WQ6 | GPU jobs with spans, scopes and relations (`Parent<C>`, `Children<C>`), and dispatch by segments instead of whole pages |

### 9.1 Heavy UI: health bars over enemies

Geowars puts a world-anchored health bar over every enemy (three UI entities: frame, fill, `hp/max`; `UiWorld` anchors a root to an entity's projected position; CPU jobs `bar_fill` and `bar_text` write only changes). `--heavy` makes the waves dense and the ship invulnerable, so enemies pile up to about 2 900 (8 700 UI entities). The UI layout runs either as the GPU job (`se_ui::module_jobs`) or as the CPU job of the same code (`se_ui::module_jobs_cpu`, `--cpu-layout`, the camera through `Ui::set_view`). Averages over 300-frame windows, the same frames in each run (RTX 4070 Ti, 16 workers):

| Enemies (UI entities) | No bars: GPU ms | Bars, GPU layout: GPU ms / CPU `ui` phase | Bars, CPU layout: GPU ms / CPU `ui` phase |
|---|---|---|---|
| 98 (300) | 0.08 | 0.08 / 0 | 0.08 / 0.05 ms |
| 350 (1 050) | 0.08 | 0.31 / 0 | 0.30 / 0.14 ms |
| 550 (1 650) | 0.19 | 0.59 / 0 | 0.58 / 0.17 ms |
| 1 400 (4 200) | 0.96 | 1.86 / 0 | 1.66 / 0.38 ms |
| 2 900 (8 700) | 1.23 | 2.02 / 0 | 1.78 / 0.67 ms |

- **The layout:** on the GPU it takes the CPU's `ui` phase to zero (0.67 ms per step with 8 700 elements on the CPU) for 0–0.25 ms more GPU time; with fewer than about 1 000 elements the difference is within noise either way.
- **The UI pass** (gather, sort, emit, draw) is the larger GPU cost of heavy UI: +0.4 ms at 1 650 elements, +0.8 ms at the cap.
- **The cap:** the sort draws at most 2 048 elements per frame; above about 680 enemies the rest of the bars are dropped (UQ11). Heavy world-space UI needs a larger or hierarchical sort (WQ7).
- **The mirror:** enemies spawning every frame make every sync full, and the bars' entities are part of the copied arena: the renderer's CPU time rises from 4.5 to 5.8 ms per frame at the high end. Entity churn, not the layout, is the expensive part of UI-as-entities (WQ8: incremental structural uploads).

| Open | |
|---|---|
| WQ7 | Sort more than 2 048 UI elements (multi-workgroup radix or merge sort), or sort per layer |
| WQ8 | Structural changes upload only the blocks and page tables they touch instead of the whole arena |

### 9.2 Stable draw order, 16 384 elements

The heavy run flickered: every bar root had the same draw key (layer 0, order 0), so ties were broken by the gather's atomic order, which changes every frame; and above 2 048 elements the gather kept a different subset every frame, the HUD included. Now:

- **Unique keys:** layer (6 bits) | root order (6) | root instance id (24) | the order of up to four levels below the root (7 bits each). A tree draws contiguously, parents before children, siblings in order, and the order is the same every frame. Trees are at most five levels deep (`UI_MAX_DEPTH`), orders below 127.
- **Sort:** chunks of 2 048 are bitonic-sorted in groupshared memory, then three merge passes (one thread per element, binary search for its rank in the partner run) sort up to 16 384 elements by (key, id); one workgroup sums the quad counts. WQ7 is done up to 16 384.
- **Measured** (heavy, all bars drawn now): at 2 900 enemies, 8 766 elements, 3.25 ms GPU per frame (1.23 ms without bars); two consecutive frames show the same HUD.
