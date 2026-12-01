# 15 — Algorithms in Slang: kernels, and moving the remaining Rust algorithms

Status: **C0–C3 implemented** (2026-12-01), kernels work block-wise with flat arrays for random access (§2.1, 2026-12-02), C4–C7 open. Spec 14 moved policy into Slang but kept every load-time build in Rust ("Rust module hosts exist only for I/O and load-time builds", spec 14 §1). That was a wrong strategy: it treated navmesh builds, convex hulls, mesh generation, meshlets and atlas packing as tool code. This spec corrects it. §1 states the rule, §2 the kernel form that was missing, §3 the inventory, §4 the milestones, §5 what was built.

## 1. The rule

- **Every engine algorithm is Slang.** Rust keeps memory, threads, dispatch, compile, file and OS I/O, the window and GPU API calls, and bindings to third-party C/C++ libraries (FreeType, msdfgen, Assimp). Anything that computes over data is Slang, whether it runs every frame, once at load or on request.
- **Load time is not tool time.** A game may rebuild a navmesh after a level edit, regenerate a mesh from modded config, or build hulls for spawned debris. The same code runs at load and at run time, so it lives where the game's code lives.
- **Slang is not only for the GPU.** CPU-shaped algorithms (heaps, greedy merges, recursion turned into loops) stay CPU-shaped, but they are written in Slang, compiled through slang-llvm. Where Slang on the CPU is slower than Rust would be, the fix goes into the compiler or the engine's codegen, not into a Rust copy (S4b set the precedent: the scalarizer patch).
- **Misfits are findings.** When an algorithm does not fit the engine's Slang forms, the engine grows a form (§2), and the misfit is recorded here (§6), instead of the algorithm staying in Rust.

## 2. Kernels

Jobs (spec 02) run a function per instance of a query. The algorithms of §3 do not have that shape: they read a whole input (a grid, a point set, an outline), produce outputs whose size is known only when they finish (polygons, triangles, meshlets), and need working memory. That is why they stayed in Rust. A **kernel** is the missing form.

```slang
import fabric;
import schema;
import kernel;

[Kernel("nav_build")]
uint nav_build(NavGrid g, In<uint> cost, Out<NavPoly> polys, Out<NavLink> links, Out<NavCell> cells, Out<float> areas, Out<NavMesh> mesh)
{
    if (!cells.resize(g.w * g.h))   // working memory and outputs grow on request
        return 0u;
    ...
    polys.push(p);
    return 0u;                      // 0: done; anything else is the kernel's error code
}
```

- A kernel is a function with `[Kernel("name")]`, returning `void` or `uint` (0 = ok, `KERNEL_MORE`, anything else an error code). It runs single-threaded.
- **Parameters:** `In<T>` is a read-only input array (contiguous, from the host); `Out<T>` an output array that grows in blocks (§2.1); `Scratch<T>` is an `Out<T>` whose contents the caller ignores (working memory); `Flat<T>` a contiguous array for random access (§2.1), input to the host like an output; `State<S>` makes the kernel resumable. Any other parameter is a uniform (`in` only). Element and uniform types are plain structs, scalars, vectors and matrices; asset and component structs from `schema.slang` are allowed, so outputs can be asset blobs as they are.
- **Kernel files** are listed per module (`module.ron` `kernels: [...]`) and compile as their own library (`kernels_cpu.dll`) against `fabric`, `kernel` and the schema-only `schema.slang` (without the game prelude). They are built right after the fabric exists, before anything needs them, and are cached by a hash of their sources and the schema.
- **Host API** (`se_slang::kernel`): `build_kernels(schema, files, out_dir)` → `KernelLib`; `lib.call("nav_build")` → a `Call` with `.uniform(name, &T)`, `.input(name, &[T])`; `.run()` → `Outputs` with `get::<T>(name)`. The element sizes come from reflection (C layout) and are checked against the Rust types.

### 2.1 Block-wise memory (2026-12-02)

Requiring a kernel's work to fit buffers sized before the call was the wrong model: the first version ran the whole kernel again for every output it found too small (3 full passes for a 320 000-triangle meshlet build). Kernels now work in blocks, the way the fabric stores data.

- **Kernel memory** is an arena of the fabric's allocator (`se_fabric::arena::Arena`, 2 GiB reserved), carved into **64 KiB chunks** (from 4 MiB blocks: 63 chunks each, the first holds the block header). Kernels address it as one `RWByteAddressBuffer`; elements are loaded and stored in C layout (`Load<T>` / `Store<T>`).
- **Arrays are chunk chains.** An `Out<T>` holds a power-of-two number of elements per chunk and a chunk table (up to 4096 chunks, 256 MiB): element i is in chunk `i >> shift`, slot `i & mask`. An array grows by linking chunks; data never moves.
- **Magazines.** A call gets a magazine of free chunks; arrays take from it as they grow, without returning to the host. The magazine stays with the kernel between calls (64 chunks at first, doubled when a call ran short), and so do the arrays' chunks: a call of the same size takes no memory. `KernelLib::trim` returns them.
- **When the magazine runs out**, the operation fails without writing and records what its array lacks. A **resumable** kernel (a `State<S>` parameter, zeroed on a fresh call) saves where it is and returns `KERNEL_MORE`: the host refills the magazine and calls it again; it continues. A step must be all-or-nothing (`reserve` everything the step writes, then write). `meshlet_build` is resumable: a meshlet is written whole or not at all. A kernel without State starts over with a larger magazine (its arrays emptied, their chunks kept), which costs a rerun only on its first large call.
- **Block-wise access** for hot loops:
  - `Out<T>.view()` → `View<T>`: random access with what it needs of the header copied, so stores into kernel memory do not force header reloads. When the array is **flat** (one chunk, or consecutive chunks of an element size that divides 64 KiB: arrays that take their chunks in one step, `resize` / `reserve` before filling, get consecutive ones because magazines hand them out in ascending order), element i is `base + i * stride` behind one bounds check; otherwise the chunk table.
  - `Out<T>.writer()` → `Writer<T>`: appends with its place in the current chunk in registers; the header is written when it moves to the next chunk and by `done()`.
  - `chunk_count`, `chunk_address`, `load`, `store` for code that walks chunks itself.
- **Flat arrays** (`Flat<T>`) are for random access: one run of kernel memory (one arena block, up to 1 GiB), handed to the kernel as a typed buffer, so element i is `b[i]` behind one compare with a capacity fixed for the run, the cost of a bounds-checked `Vec`. A request past the capacity (`reserve`, `resize`, `push`; refused pushes are counted) is refused and recorded; after the run the host gives the array a larger run, copying what it holds (the one array kind whose data moves), and the kernel resumes or starts over. Kernels ask for every size first and give up once (`room = a.reserve(n) && room; ...`), so one restart makes room for all of it; where bounds are known (a hull of n points has at most 2n − 4 faces; polygon work is bounded by the points plus two per hole) they reserve them up front. `remove(i)` moves the tail down in one loop (`Vec::remove`). Which arrays are flat: the hull's working arrays and outputs, the meshlet builder's vertex map, the navmesh cell table and rectangles, the polygon work (triangulation, bridges, ear clipping, extrusion) and every generated mesh's vertices and indices. Chunk chains (`Out`) stay for outputs that grow without a known size (meshlets, navmesh polygons and links).
- **Host side.** `Outputs::chunks(name)` gives each chunk's used bytes in place (a flat array: one piece); `get::<T>` gathers them. `Fabric::add_asset_parts` copies chunks straight into an asset blob (one copy). `CallStats` (runs, resumes, restarts, chunks taken) comes with every call.

Later steps of the same form (not in C0): kernels reading `Asset<T>` through the fabric view; kernels requested from jobs through a command and run at the next sync point; GPU kernels for data-parallel builds (atlases, distance fields).

## 3. Inventory: Rust that computes

| Code (2026-11-30) | Lines | What it computes | Goes to | Milestone |
|---|---|---|---|---|
| `se-nav` `NavMesh::build` | 75 | greedy rectangle merge of the grid, portal links | kernel `nav_build` | C1 |
| `se-nav` `find_path`, `astar`, `portal`, `funnel` | 130 | the Rust copy of `nav_plan` (reference A*) | removed; kernel `nav_find_path` runs the job's own functions for host queries | C1 |
| `se-physics` `hull.rs` | 250 | convex hull (incremental), volume, centroid, inertia tensor, Jacobi eigenvectors, principal frame | kernel `hull_build` | C2 |
| `se-physics` `Shape::mass_properties`, `radius` | 40 | duplicates of the `mass_setup` / `collider_setup` jobs | removed (bodies set up by the jobs) | C2 |
| `se-physics` `joint.rs`, `ragdoll.rs`, `vehicle.rs` | 300 | joint frames from world anchors, ragdoll and car layouts | prefabs + a `joint_setup` job | C6 |
| `se-render` `geometry.rs` | 520 | polygon triangulation with holes (ear clipping, bridges), extrusion, rounded boxes, lathe, ribbons | kernels `mesh_*` | C3 |
| `se-render` `mesh.rs` | 290 | cube, sphere, capsule, LOD spheres, plane, convex hull mesh, winding fix, **meshlet build** | kernels `mesh_*`, `meshlet_build` | C3 |
| `se-font` `atlas.rs` `pack` | 30 | shelf packing of glyph cells | kernel `atlas_pack` | C4 |
| `se-font` `path.rs` `arc_to_cubics`, outline flattening | 120 | SVG arcs to cubics, curve flattening | kernels | C4 |
| `se-import` `trs_matrix`, `decompose`, world transforms | 80 | TRS composition, polar decomposition, node hierarchy | kernel `model_nodes` | C5 |
| `se-exec` clock arithmetic (P1 deviation) | 60 | parent step × scale, pause | engine job at frame start | C7 |
| `se-exec` spatial index sort and scatter (S4 deviation) | 300 | radix sort by cell, cell directory | jobs/kernels, kept only within 5 % of `boids_bench` | C7 |
| `se-exec` `game::apply_rows` (P4 deviation) | 40 | template rows into instances | sync-phase job | C7 |
| `se-game` startup placement (`Rng`, map cells) | 120 | random and map-driven spawn positions | startup kernel | C6 |

Stays Rust (host): the fabric (allocator, blocks, migration), the plan solver and codegen (the engine's compiler), the worker pool, sync-point primitives, RON parsing and config compilation, frame pacing (wall clock), window, input devices, Vulkan, PNG writing, DLL loading, and the C/C++ bindings. msdfgen's distance fields are third-party C++ today; a Slang (GPU) MTSDF generator is a candidate once kernels run on the GPU.

## 4. Milestones

| Milestone | Exit test |
|---|---|
| **C0** kernels: `[Kernel]`, `In` / `Out` / `Scratch`, discovery, generated entries, own library with cache, growth protocol, `se_slang::kernel` host API, `kernels:` in `module.ron`, `Project::kernel_files`, the app builds the kernel library after the fabric | a kernel test: uniforms, inputs, outputs that grow over several reruns, an error code, element sizes checked against Rust types |
| **C1** navigation: `nav_build` and `nav_find_path` kernels; `se_nav::build(&KernelLib, &mut Fabric, &MapCfg)`; the Rust `NavMesh` algorithms removed | the nav tests (cover, near the grid optimum, corners) run against the kernels; `jobs_plan_like_the_reference` compares the jobs with `nav_find_path`; towers runs |
| **C2** hulls in Slang; Rust mass-property copies removed | the hull tests through the kernel; physics_demo rocks |
| **C3** mesh generation and meshlets in Slang | generators closed and outward; meshlets cover every triangle within limits; scene_demo and geowars captures unchanged |
| **C4** atlas packing and path flattening in Slang | pack without overlap; icons and text unchanged |
| **C5** import transforms in Slang | decompose round trip |
| **C6** physics setup and startup placement | physics_demo, towers maps |
| **C7** the runtime deviations of spec 14 (clocks, spatial sort, template rows) | benches within 5 % |

## 5. Implemented

### C0 — kernels (2026-12-01)

(The contiguous buffers and the rerun-on-growth protocol below were replaced by block-wise memory on 2026-12-02, §2.1.)

- `crates/se-slang/slang/kernel.slang` (module `kernel`): `[Kernel("name")]`, `In<T>` (`count`, clamped `get`, `[]`), `Out<T>` (`push`, `pop`, `get` / `set` / `[]` clamped to the capacity, `resize`, `reserve`, `clear`, `ok`), `Scratch<T>` (an alias of `Out<T>`).
- `se_slang::kernel`: `discover_kernels` (reflection, like jobs), `generate` (one `numthreads(1)` entry per kernel: flat `i_` / `in_`, `o_` / `os_` / `oc_` buffers and a status word), `build_kernels` (schema-only `schema.slang`, its own `kernels_cpu.dll`, cached by an FNV hash of the generated entries, the schema, the CPU features and every `.slang` file in the kernel files' directories), `KernelLib::call(name)` → `Call::{uniform, input, capacity, run}` → `Outputs::{get, bytes, len, stride}`. Element strides are computed from the reflection JSON (C layout) and checked against the Rust types; empty inputs read one zeroed element; outputs start at 64 elements and keep their buffers across calls; at most 40 reruns.
- `compile::compile_named` (jobs and kernels side by side), `compile::read_reflection`; `FuncRef::result_text`.
- `module.ron` `kernels: [...]`, `Project::kernel_files()` (modules' kernels, then the project's `kernels/*.slang`); the app builds the kernel library right after the fabric (`App::kernels`, `LoadCtx::kernels`).
- Tests: `se-slang/tests/kernel.rs` (1 000 elements through several reruns, scratch, an asset struct with a `u64` as output elements, a reused call, error codes, missing inputs and wrong sizes refused, a `void` kernel, the cache).

### C1 — navigation (2026-12-01)

- `nav/jobs/nav_lib.slang` (module `nav_lib`): the A*, heap, funnel, `nav_cross`, `nav_locate`, `nav_unstick`, generic over `INavCells` / `INavSource` (where the mesh comes from) and `INavCorners` (where corners go). The jobs (`nav.slang`) bind it to asset blobs and the crowd lookup (`AssetNav`, `PathCorners`: 8 corners); the kernels to inputs (`InNav`, `OutCorners`: every corner).
- `nav/jobs/nav_kernels.slang`: `nav_build` (cost grid in, `NavMesh` / `NavPoly` / `NavLink` / `NavCell` records and areas out; error 1: more than 1024 polygons) and `nav_find_path` (one query, every corner).
- `se-nav` keeps the map-to-grid step, storing the blobs, spawning the crowd entities (F2) and the records' Rust mirrors: `NavMesh::build(&mut KernelLib, &MapCfg)`, `NavMesh::find_path(&mut KernelLib, ..)`, `install`, `build_and_install`. Removed: the Rust build, A*, funnel, `locate`, `CROWD_K`, `MAX_POLYS`.
- Tests: `se-nav/tests/build.rs` (cover, symmetric links, areas, a rebuild is identical, the polygon limit, 60 maze paths within 1.1 × grid Dijkstra, a corner path on the mesh, no path off the mesh) and `plan.rs` (1 000 agents: the jobs match `nav_find_path` corner for corner for ≥ 95 %; a loaded lane against a query with loads).
- Measured: 4 000 agents replanning every frame on 1 thread, best of 15 frames: 2.01 ms before (A* written against assets), 1.97–2.01 ms after (generic A*, three runs). The generic code specializes fully.
- The app shell builds the kernels after the fabric; `se-app/tests/app.rs` (towers map, the maze variable) passes, and towers runs offscreen on both maps (1 200 frames, no validation errors).

### C2 — convex hulls (2026-12-01)

- `physics/jobs/hull.slang` (kernel file of the physics module): `hull_build` — the incremental hull over `Scratch` faces, visibility and horizon edges (faces compacted in place, the horizon by swap-remove like the Rust it replaces), the input-to-vertex map, mass properties from tetrahedra, Jacobi on a `double3x3`, a proper rotation, the body-frame vertices, the inner radius, extent and bounding radius; double precision throughout. Errors 1 (fewer than 4 points), 2 (flat), 3 (more than 64 vertices).
- Schema: `Hull.volume`, `Hull.inertia` (per unit density). Job `hull_mass_setup` (phase `body_setup`, after `mass_setup`, without `Kinematic`): inverse mass and inertia, world inverse inertia, through `setup_mass`, which `mass_setup` now shares.
- `se-physics`: `Hull::new(&mut KernelLib, points)` calls the kernel and keeps the blob registry (`sync_hulls`); `Hull` carries `extent` and `radius` from the kernel; `kernel_files()`. Removed: the Rust hull, Jacobi, quaternion and mass integration, `Shape::mass_properties` (a copy of `mass_setup`), `Shape::radius` (a copy of `collider_setup`), `Hull::extent` / `radius` as computations, the host's world-inertia math. The physics demo builds its rocks through `LoadCtx::kernels`.
- Tests: `se-physics/tests/hulls.rs` gains the former unit tests (a box's volume, center, inertia, inner radius, extent and radius; outward triangles; too few, flat and oversized point sets) through the kernel; the 35 physics tests pass. A temporary comparison against the removed Rust on 200 random point sets (5 to 44 points) gave identical vertex counts and triangles and a largest difference of 0 in every point, center, rotation, volume, inertia and inner radius. `physics_demo` runs offscreen (600 frames, 300 rocks, no validation errors).
- Left for C6: `Hull::place` (a quaternion compose when spawning) and the joint, ragdoll and vehicle builders.

### C3 — mesh generation and meshlets (2026-12-01)

- `render/kernels/mesh.slang` (the render module's `kernels`): `mesh_box`, `mesh_sphere` (one LOD level per call; the segment and ring rules of `meshes/*.ron`), `mesh_capsule`, `mesh_plane`, `mesh_convex`, `mesh_rounded_box`, `mesh_lathe`, `mesh_outline` (star, polygon, circle, rounded rectangle), `mesh_ribbon`, `mesh_triangulate` (nesting, Eberly bridges, ear clipping), `mesh_extrude` (caps and sides, the XZ and XY layouts, text alignment and scale), `meshlet_build` (greedy meshlets, spheres, normal cones, groups of 32, the mesh's sphere). Polygons travel as one point array and per-polygon end offsets; the polygon work runs on `Scratch` lists.
- `se-render`: `Mesh::{cube, sphere, sphere_lods, capsule, plane, convex, meshlets}` and `geometry::{generate, outline_points, triangulate, build_meshes, regenerate}` take the `KernelLib`; so do `store_meshes`, `store_mesh`, `replace_mesh` (the meshlets) and `se_import::{store, import}`. `se_render::kernel_files()`. `store_level` writes the kernel's meshlet outputs into the fabric without an intermediate copy (`Outputs::slice` then; since §2.1 `Outputs::chunks` and `Fabric::add_asset_parts`). Removed: every Rust generator, the triangulation, the meshlet builder and their vector helpers.
- Tests: `se-render/tests/meshes.rs` (the former unit tests through the kernels, plus a 60 × 60 plane's meshlets, a repeated meshlet build, sphere LODs, a three-level nesting); the workspace's 211 tests pass (the GPU regeneration and import render tests, 3D text included). A temporary comparison against the removed Rust (7 primitives, 13 generator configurations covering every generator, holes, smooth sides, both layouts, sphere LODs; a nested triangulation; the meshlets of each, up to a 100 × 100 plane) gave identical indices, triangles and meshlet lists and a largest difference of 0 in every position, normal, sphere and cone. scene_demo, geowars and physics_demo run offscreen without validation errors.
- Measured (320 000 triangles, best of 5): the old Rust meshlet builder 4.71–4.81 ms; the kernel's run 4.77–4.79 ms; through `Mesh::meshlets` (outputs copied into `Vec`s) 5.05–5.31 ms (F4).

### Block-wise memory — measured (2026-12-02)

Old Rust, the first kernels (contiguous buffers, reruns) and the block-wise kernels; first call on a fresh library and warm (best of 5–20 calls, best of three runs; these timings vary by up to 25 % between runs):

| | Rust | first kernels: first / warm | block-wise: first / warm |
|---|---|---|---|
| meshlets, 320 000 triangles | 4.1 ms | 15–19 / 5.0 ms | 6.0 / 5.9–6.2 ms |
| extrude of a 400-point circle | 0.13 ms | 0.8–1.5 / 0.18 ms | 0.30 / 0.21 ms |
| navmesh build, 48 × 32 maze | 0.36 ms | 0.85 / 0.38 ms | 0.54 / 0.45 ms |
| hull, 200 points (warm) | 120 µs | 147–151 µs | 191 µs |
| hull, 8–40 points (warm) | 1.5–15 µs | 1.2–13 µs | 1.6–17 µs |
| path query (warm) | 6.8 µs | 5.5 µs | 5.7 µs |

First calls, which is what load-time builds are, are 1.5–3× faster: no reruns. Warm calls of random-access-heavy kernels are 10–30 % slower than the first kernels (F5).

With flat arrays (2026-12-02), measured interleaved (old Rust and kernel alternating call by call, best of each; stable to a few percent across three rounds), kernel against Rust:

| | Rust | kernel | |
|---|---|---|---|
| hull, 14 / 40 / 200 points | 3.4 / 15.2 / 121 µs | 2.6 / 11.5 / 107 µs | −24 / −24 / −12 % |
| extrude of a 400-point circle | 0.20–0.21 ms | 0.19 ms | −5 to −11 % |
| rounded box | 6.7 µs | 5.7 µs | −13 % |
| navmesh build, 48 × 32 maze | 0.42 ms | 0.45 ms | +7 % |
| meshlets, 320 000 / 20 000 triangles | 4.83 / 0.23 ms | 5.19 / 0.30 ms | +7 / +32 % |
| rounded rectangle with three holes | 6.5 µs | 7.1 µs | +8 % |
| sphere with 3 levels (3 calls) | 11.4 µs | 14.5 µs | +28 % |
| triangulation alone, 400-point circle | 0.114 ms | 0.151 ms | +32 % |

What is left is where outputs still grow as chunk chains (the meshlet writers address bytes, F6) and the fixed cost of a call (magazine, output copies) on small calls.

## 6. Findings (what did not fit)

- **F1 — whole-dataset algorithms had no Slang form.** Jobs are per instance with fixed-size outputs per slot. Kernels (§2) are the form; block-wise memory with magazines (§2.1) replaces allocation, which Slang on the CPU does not have.
- **F3 — shape data the jobs need lives in two places.** A hull's volume and inertia go from the kernel's output through the host into every body's `Hull` component, because jobs cannot read kernel outputs and the kernel cannot write asset blobs. Kernels writing asset blobs (with ids the host assigns) would let `hull_build` produce the `HullPoint` blob and a per-hull shape record that bodies reference, like the points already are.
- **F4 — kernel outputs were copied out.** At equal kernel speed, copying outputs into owned `Vec`s added about 6 % to the meshlet build. Outputs are now read in place chunk by chunk (`Outputs::chunks`) and `Fabric::add_asset_parts` copies them into a blob once. The fabric adopting the kernel's chunk chains as asset blobs (spec 01 §6.3) would remove that copy too.
- **F5 — one array type for growth and for random access costs in hot loops (resolved by `Flat<T>`).** Micro-benchmarks put block-wise reads (through `Out`, views or manual chunk addressing) at Rust's speed and writers at `Vec::push` speed; `Out.push` was 1.8× (header traffic). In whole kernels, views stay 10–30 % behind the first, contiguous kernels: each access carries a bounds check and the flat-or-table branch, and LLVM does not split large loops on the loop-invariant `flat`. Measured along the way: plain `base + i * stride` with no checks put the 200-point hull at 149 µs; masking addresses into the kernel arena instead of per-array bounds checks (a WebAssembly-style sandbox) gained only 3–9 %. Resolved with `Flat<T>` (§2.1): growth and random access are separate array kinds, so the addressing is known at compile time; with it hulls, extrusion and rounded boxes run faster than the Rust they replaced.
- **F6 — Slang lowering details that cost.** A struct with an array inside (a view holding a 256-entry chunk table) is copied on every non-mutating method call (`this` by value; LLVM cannot keep it in registers): 29 ms instead of 6 ms for the meshlet build. Views now hold no arrays. Branches written as `c ? fast : slow(i)` become selects that compute both sides. Byte-address-buffer offsets are 32-bit and sign-extended to 64 bits: kernel memory stays below 2 GiB, and `base + i * stride` computed in 32 bits with wrap-around keeps LLVM from strength-reducing or vectorizing address arithmetic. Typed buffers (`RWStructuredBuffer<T>` bound to a flat array's run) index with `b[i]` and do not have the problem: switching `Flat<T>` from byte addressing to a typed buffer took the triangulation from +57 % to +32 % and the 200-point hull from +34 % to −12 %. Chunked arrays still use byte addressing (a chunk cannot be bound as its own typed buffer from inside Slang); 64-bit byte-address offsets in the compiler, or typed per-chunk buffers, would close that.
- **F2 — kernels cannot spawn yet.** `nav_build` cannot spawn the per-polygon `NavCrowd` entities, so the host spawns them from the kernel's output and writes their handles into the polygons. Kernels emitting `WorldCommands` (run inside a sync point) would remove that.
