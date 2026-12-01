# Slang-Eng — Specification 07: GPU-Resident Rendering

Status: **Draft v0.1** · 2026-11-28

Rendering is **GPU-resident**. Render-relevant fabric data is mirrored into GPU memory, and GPU jobs read it directly with the same generated Slang types the CPU jobs use. Culling, LOD and draw generation all run on the GPU. The CPU does **no per-instance render work**: no extraction, no per-draw command recording.

---

## 1. Principles

**G1 — One schema, two processors.** CPU jobs and GPU shaders import the same generated `schema.slang`. A component's byte layout is identical in CPU and GPU memory (§4.2).

**G2 — The fabric is the scene.** There is no separate render scene graph. The GPU reads the fabric mirror; render-only data (meshes, materials, textures) is fabric data too.

**G3 — Copy changes, not frames.** Only columns whose `write_version` changed since the last upload cross the bus (01 §7).

**G4 — GPU decides what to draw.** Instance culling and meshlet culling run as GPU compute jobs. Mesh shaders emit the triangles (D13, D14). The CPU records a fixed, tiny command buffer per frame.

**G5 — Passes are jobs.** Render and GPU-compute passes are Slang entry points with attributes. The glue's graph solver (03 §4) orders them and derives barriers from their access sets.

**G6 — CPU and GPU overlap.** The GPU renders frame N while the CPU simulates frame N+1.

## 2. Graphics API

**Vulkan through `ash`** 0.38 (a thin Rust binding, no wrapper engine): the Vulkan 1.3 API on a 1.4 device. `ash` 0.38 ships 1.3.281 headers, and everything below is core in 1.3 or an extension. Shaders are compiled by our self-built Slang straight to SPIR-V 1.6 (no DXC): `-target spirv -profile spirv_1_6 -fvk-use-entrypoint-name -fvk-use-scalar-layout`. Validated in spike R0.

Required device features (all core in Vulkan 1.3/1.4, all present on the dev GPU, AMD Radeon RX 9070 XT, driver API 1.4.349):

| Feature | Used for |
|---|---|
| `bufferDeviceAddress` | Shaders address the fabric mirror by pointer (§4) |
| `scalarBlockLayout` | GPU buffer layout = fabric C layout (§4.2) |
| `descriptorIndexing` (runtime arrays, partially bound, update-after-bind) | Bindless textures and samplers |
| `dynamicRendering`, `synchronization2` | Render passes without render-pass objects; explicit barriers |
| `timelineSemaphore` | CPU/GPU frame and upload synchronization |
| `meshShader` (`VK_EXT_mesh_shader`) | **Primary draw path** (D13, §6): compute meshlet culling, mesh-shader output, `vkCmdDrawMeshTasksIndirectEXT`. Task shaders are not used (D14) |
| `drawIndirectCount`, `shaderDrawParameters` | GPU-generated dispatch/draw counts; vertex-path passes (fullscreen, debug) |
| `shaderInt64`, `storageBuffer8/16BitAccess` | Pointers and packed fields |
| `sparseBinding`, `sparseResidencyBuffer`, optional | Sparse mirror arena (§4.1) |

Windowing: a **raw Win32 window** in `se-host` (no windowing crate), Linux later. Presentation through `VK_KHR_swapchain`, FIFO by default and MAILBOX when available.

## 3. Frame structure

```
CPU:  ── sim N ──┤sync N├── sim N+1 ──┤sync N+1├── sim N+2 ──
                    │ snapshot dirty columns → staging ring
GPU:                └──► upload N ─► cull N ─► draw N ─► post N ─► present N
                                    (timeline semaphore: mirror epoch N ready)
```

- At each sync point, after structural changes are applied, the glue copies the dirty columns of GPU-mirrored streams into a **staging ring** (host-visible memory). That copy is the frame's **snapshot**, so the CPU can immediately continue writing frame N+1.
- The GPU transfer work for frame N copies staging → mirror, then signals the timeline value `mirror_epoch = N`.
- GPU jobs for frame N wait on that value.
- Frames in flight: **2** (configurable). The staging ring holds that many frames of dirty data. When it's full, the sync point waits on the GPU (backpressure) instead of growing.

## 4. The GPU fabric mirror

### 4.1 Arena

Fabric data contains no pointers, only `BlockRef` + offsets (P3). The mirror keeps **the same offsets**:

```
gpu_address(block, offset) = mirror_base_address + (block << min_order) + offset
```

So **directory blocks, id-page tables, locators and segment lists are valid on the GPU unchanged**. The Slang page-table resolver (02 §5) runs on the GPU as-is.

- **Primary: sparse mirror.** One sparse `VkBuffer` the size of the CPU arena reservation, with memory bound only to the pages of mirrored blocks (`vkQueueBindSparse`). Address arithmetic is identical to the CPU.
- **Fallback: dense mirror + remap.** A dense GPU arena with its own buddy allocator, plus a GPU-side `BlockRef → gpu offset` table. Shaders then translate once per block. Used if sparse binding is missing or too slow (spike R1 decides, Q13).

### 4.2 Layout parity

S4b showed that Slang's non-C++ backends default to std430 (`float3` stride 16), while the fabric uses C layout (stride 12). GPU shaders are therefore always compiled with **`-fvk-use-scalar-layout`** (`scalarBlockLayout`), which gives C-compatible packing for the fabric's types (scalars, vectors, matrices, fixed arrays, structs of those). Spike R1 verifies byte-for-byte parity for every scalar type in 01 §3. The schema compiler rejects any type whose CPU and GPU layouts would differ.

### 4.3 What gets mirrored

Per component, in config:

```ron
"Transform": ( fields: [...], gpu: Mirror ),      // Mirror | Gpu | None (default None)
```

| Mode | Lives in | Written by | Use |
|---|---|---|---|
| `None` | CPU fabric only | CPU jobs | Gameplay-only data |
| `Mirror` | CPU fabric + GPU mirror | CPU jobs; uploaded on change | Transforms, renderables, lights |
| `Gpu` | GPU arena only | GPU jobs | GPU particles, skinning output, visibility results |

Directory blocks and core streams (`core.generation`, `core.pattern`, locators) of mirrored streams are mirrored automatically.

### 4.4 Upload

- Granularity: **column ranges**, not blocks. A column whose `write_version` is newer than its `uploaded_version` is copied whole. Partial column dirtiness (dirty-page bits per column) is a later optimization.
- Structural changes (new blocks, freed blocks, repatterning) bind or unbind sparse pages and upload the affected directory blocks in the same epoch.
- Path: the staging ring plus `vkCmdCopyBuffer` on a transfer queue (async). Small dirty sets (< 64 KiB, configurable) may be written directly into device-local host-visible memory (resizable BAR) instead.
- **Double buffering:** while the GPU reads mirror epoch N, upload N+1 must not overwrite it. Mirrored columns therefore keep **two GPU copies** (even and odd epochs), each with its own `uploaded_version`. GPU jobs bind the copy of their epoch. The memory cost is 2× the size of the mirrored columns only.

## 5. GPU jobs and passes

### 5.1 Kinds

| Kind | Slang entry | Example |
|---|---|---|
| GPU compute job | `[shader("compute")]` + `[GpuJob]` | Cull, LOD, skinning, particles, light binning |
| Raster pass | vertex/mesh + fragment entries + `[Pass]` | Depth prepass, G-buffer, forward, shadow |
| Fullscreen / post | compute or fullscreen triangle + `[Pass]` | Tonemap, TAA, UI composite |

GPU compute jobs use the same **per-slot job functions**, queries and segments as CPU jobs (02 §1, §4, 03 §2). Only the generated entry differs: codegen emits a `numthreads(64)` per-thread entry (the natural GPU model) that loads the slot's values through BDA column pointers, calls the job function and stores the results. Access strategies (`Direct`/`Masked`/`Indexed`) work unchanged. The glue uploads the job's segment list with the snapshot.

### 5.2 Declaration

```slang
[GpuJob("cull_instances")]
[Phase("render")]
[With("Renderable")]
void cull([Field("Transform.pos")]   float3 pos,
          [Field("Renderable.mesh")] uint mesh,
          [InstanceId] uint id,
          View view,                                   // uniform: camera, frustum
          [Writes("visible")] CommandBuffer<DrawInstance> visible)  // command buffer (02 §6.2)
{ ... }
```

Render targets and transient GPU buffers are declared in RON:

```ron
Render(
    targets: {
        "depth":  (format: D32, size: Swapchain),
        "hdr":    (format: Rgba16F, size: Swapchain),
    },
    buffers: {
        "visible": (element: "DrawInstance", capacity: 1048576),
        "draws":   (element: "DrawIndexedIndirect", capacity: 65536),
    },
    present: "hdr",            // through the tonemap pass
)
```

### 5.3 Render graph

- Nodes are GPU jobs and passes. Edges come from access sets on fabric columns, render targets and buffers, exactly like CPU conflicts (03 §4.1).
- The solver emits a **static GPU plan**: pass order, `synchronization2` barriers (stage/access masks derived from the read/write modes) and image layout transitions.
- v1: a single graphics queue plus an async transfer queue for uploads. Async compute and transient memory aliasing come later.
- The plan is rebuilt only when shaders, passes or config change (hot reload). The per-frame command buffer is recorded from the plan in O(passes), independent of instance count.

## 6. GPU-driven draw path: mesh shaders (D13)

Geometry is drawn **only through mesh shaders** (`VK_EXT_mesh_shader`); meshlet culling runs in compute, not in task shaders (D14). Every mesh is stored as **meshlets** from import onward, so later meshlet-based strategies (§6.4) build on the same data. The classic vertex/index path is kept only for fullscreen, debug and UI passes, not for scene geometry.

Dev GPU limits (RX 9070 XT, `VkPhysicalDeviceMeshShaderPropertiesEXT`): mesh workgroup ≤ 256 invocations, ≤ 256 output vertices and ≤ 256 primitives, task workgroup ≤ 1024 invocations, task payload ≤ 16 KiB. It prefers **local-invocation vertex output** (one thread per vertex) and **compact vertex output**.

### 6.1 Data

| Data | Storage |
|---|---|
| `Transform`, `Renderable { mesh, material, flags }`, `Bounds` | Fabric components, `gpu: Mirror` |
| **Meshlets** | Geometry pool (GPU-resident). Per meshlet: `{ vertex_offset, triangle_offset, vertex_count, triangle_count }`, a bounding sphere and a normal cone (axis, cutoff) for backface-cone culling |
| Meshlet vertices / triangles | Geometry pool: a vertex index list per meshlet (u32 into the mesh's vertex stream) plus packed local triangles (3 × u8 per triangle). Vertex attributes in separate streams, pulled by BDA |
| Mesh table | `{ meshlet_offset, meshlet_count, bounds, lod ranges }` per mesh (fabric stream `Mesh`, mirrored) |
| Materials | Material parameter table (fabric stream, mirrored) + bindless texture array |
| Camera / view | Per-frame data (push constants or a frame buffer): view-projection, frustum planes, camera position |

**Meshlet size** is a config value. The default is **64 vertices / 124 triangles** (fits the limits, one mesh thread per vertex at a 64-wide workgroup). The importer builds meshlets offline; see §7.

### 6.2 Passes

1. **Instance cull** (GPU compute job over mirrored fabric segments): frustum test of `Bounds` under `Transform`, LOD selection from distance. Visible instances are appended to `visible` as `{ instance id, mesh lod, meshlet range }`, and a meshlet-cull dispatch count is written.
2. **Meshlet cull** (GPU compute, one thread per visible instance): per meshlet, frustum culling of its bounding sphere and normal-cone backface culling. Surviving `(instance, meshlet)` items are appended to an item buffer, and a mesh-dispatch count is written. No task shader (D14).
3. **Mesh shader** (`vkCmdDrawMeshTasksIndirectEXT`, one workgroup per item, 64 threads): pulls vertices by BDA, transforms them with the instance transform from the fabric mirror, and writes vertices and local triangles. Per-primitive culling (degenerate / backface / small triangle) is optional.
4. **Fragment**: depth prepass and main pass. Material by bindless index.

Pipelines are bucketed by material pipeline. A bucket gets its own count-indirect dispatch, and the instance-cull job writes per-bucket counts.

### 6.3 Fallback

Devices without `VK_EXT_mesh_shader` are **not supported in v1**. Mesh shaders are present on all current desktop GPUs (RDNA2+, Turing+, Arc). A compute-expanded index-buffer path could be added later if a target platform needs it.

### 6.4 Rendering strategies to explore later

These build on the meshlet data and the mesh-shader pipeline. They are not part of v1.

| Strategy | Idea |
|---|---|
| Two-pass occlusion culling | Hi-Z pyramid from last frame's depth; cull instances and meshlets against it, then re-test the rejected ones against the new depth |
| Visibility buffer | Write `(instance, meshlet, triangle)` ids in the raster pass; resolve materials in a compute pass. Decouples geometry and shading cost |
| Cluster LOD hierarchy | Simplified meshlet groups with a DAG and screen-space error selection (continuous LOD, very high geometric density) |
| Software rasterization | Compute raster for tiny triangles, where hardware raster is inefficient |
| Per-meshlet streaming | Geometry residency at meshlet-group granularity |

## 7. Assets

- Meshes and textures are loaded by a host service (D9) on a background thread. The service writes asset metadata into fabric streams (`Mesh`, `Texture`, `Material`) and asset payloads into GPU pools: the geometry pool, and images in the bindless array.
- **Mesh import builds meshlets**: vertex-cache-aware clustering into ≤ 64 vertices / ≤ 124 triangles, then per-meshlet bounding sphere and normal cone. The result is cached on disk next to the source asset. The builder implementation is open (Q17).
- Asset handles are `InstanceRef`s to asset instances, so components refer to meshes and materials like to any other instance.
- Streaming and residency (LOD streaming, texture mips) come later.

### 7.1 Implemented: fabric assets and import (M8b, first part)

**Storage.** Meshes, materials and models are fabric asset blobs (A0, spec 09 §4.6) of the render module's asset types (`crates/se-render/render/schema/assets.ron`; projects add `modules: ["<path>/render"]`). A mesh is a `Mesh` record (one element) naming its data blobs: `MeshVertex` (position, normal, UV, tangent; 48 bytes), `Meshlet`, `MeshletVertex`, `MeshletTriangle` and `MeshGroup`, plus its material and LOD chain. `Renderable.mesh` is the `Mesh` id: an asset id rather than the `InstanceRef` planned above (ids are dense per type, and the GPU reads them without a page walk). `Material` holds base color, emissive, metallic, roughness, flags (double sided, alpha blend or mask) and `TextureSource` ids (UTF-8 paths as the file names them, `*k` for embedded images). `Model`, `ModelNode` (local matrix, parent, meshes) and `ModelMesh` keep an imported file's node hierarchy. All of it lives in arena blocks: snapshots, reloads and the GPU mirror carry it, so meshes stored while running are drawn after the next mirror sync. Host API (`se_render`): `store_meshes`, `store_mesh`, `store_material`, `store_texture_source`, `mesh_record`, `AssetTypes`.

**Draw path.** `render.slang` reads every mesh blob through `Asset<T>` from the mirror (the geometry buffers of M8a are gone). Meshes are split into **meshlet groups** of up to 32 consecutive meshlets with a bounding sphere: the cull tests the instance, then each group, and appends one draw per visible group (one atomic per wave), so a mesh may have any number of meshlets (M8a: 32). The meshlet cull (compute, D14) culls a draw's group meshlet by meshlet as before. The draw buffer grows from the count the cull wanted (read back with the stats; a frame that overflows drops draws, the next has room). `GpuStats::dispatched` counts draws (visible groups). The instance color is multiplied by the material's base color; UVs reach the fragment stage, which does not sample textures yet (textures exist since U1, spec 11 §4: `Texture` assets uploaded as bindless images, sampled by the UI pass; material texturing needs image decoding, UQ7).

**Import** (`crates/se-import`): Assimp 6.0.6 built from source (`tools/build-assimp.ps1`: static, /MD, importers glTF, FBX, OBJ, Collada, PLY, STL, no exporters) behind a small C shim (`shim/se_assimp.cpp`, compiled by `build.rs` through `tools/build-assimp-shim.ps1`). `Scene::load` triangulates, generates smooth normals where missing, computes tangents, joins identical vertices in cache-friendly order and drops points and lines; meshes, materials and the node hierarchy come out as Rust values. `store` writes texture sources, materials, meshes (meshlets and groups built on import) and the model into the fabric; `import` does both; `spawn_model(fabric, model, pattern, placement)` spawns one instance per node mesh at its world transform (decomposed into translation, rotation and scale).

**Tests**: `se-fabric/tests/assets.rs` (the store), `se-render` GPU tests on fabric meshes (unchanged results), `se-import/tests/import.rs`: a glTF with a node hierarchy and a textured material is loaded, stored, survives a snapshot and is spawned at the right transforms; a 32k-triangle OBJ grid (over 200 meshlets) renders with one draw per meshlet group, every triangle drawn, in its material's color, validation clean.

**Not yet**: texture decoding, upload and sampling (bindless images); skin weights (with A2); meshoptimizer meshlets (Q17); streaming; a background import thread.

## 8. Host responsibilities (`se-render` crate)

| Item | Approach |
|---|---|
| Instance, device, queues | `ash`; validation layers in debug builds (Vulkan SDK) |
| Window + swapchain | Raw Win32 window; swapchain recreate on resize |
| Memory | Own allocator: a few large allocations (mirror arena, staging ring, geometry pool, render targets). No general-purpose GPU allocator needed |
| Pipelines | Built from Slang SPIR-V plus reflection; `VkPipelineCache` persisted |
| Hot reload | Shader change → recompile → rebuild affected pipelines at frame end. Pass or config change → re-solve the GPU plan. A component layout change → repattern the mirror (01 §8) |
| Diagnostics | GPU timestamps per pass, debug labels (RenderDoc-friendly), mirror upload stats (bytes per frame) |

The no-heap rule (P2) applies to the per-frame path: recording, uploads and submission allocate nothing. Vulkan objects are created at load or reload time.

## 9. Spikes

| Id | Spike | Pass criterion |
|---|---|---|
| **R0** | Raw Win32 window, Vulkan device via `ash`, swapchain, Slang → SPIR-V triangle, shader hot reload | Triangle on screen, validation clean, shader edit visible without restart. ✅ **Done** 2026-11-28: 0 validation errors/warnings, reload ≈ 200 ms, failed compile keeps old pipeline (`spikes/r0-vulkan`) |
| **R1** | Fabric mirror: sparse buffer with block-aligned binding, dirty-column upload, a GPU compute shader reads a `Transform` column by BDA through the generated Slang types | Byte-exact CPU/GPU layout for all 01 §3 scalar types; sparse bind cost measured; decides Q13 ✅ **Done in M8a** 2026-11-29 as a **dense mirror at identical offsets** (no sparse binding, no remap; Q13): every Transform/Renderable field of every instance read back through the generated loaders is bit-exact (`se-render/tests/gpu.rs`) |
| **R2** | GPU-driven meshlet draw: 1M instances in fabric, compute instance cull, task-shader meshlet cull (frustum + normal cone), mesh-shader output via `vkCmdDrawMeshTasksIndirectCountEXT` | 1M instances at ≥ 60 fps on the dev GPU, CPU render cost O(1), validation clean; meshlet cull rate reported ✅ **Done in M8a** 2026-11-29 (task-shader meshlet cull; moved to compute in D14): 1M instances, 10 % spinning, ~430k drawn: **GPU 1.1 ms, render CPU 0.34 ms** (mirror sync 0.29 ms for 1.5 MiB of changed pages), ~880 fps offscreen; overview with ~980k drawn: GPU 2.3 ms. Validation clean (`cargo run -p se-render --release --example scene_demo`) |
| **R3** | Render graph from Slang attributes + RON, barriers derived by the glue solver | Validation (sync validation) clean; plan dump matches hand-written order |

## 10. Open questions

| Id | Question | Assumption | Decided by |
|---|---|---|---|
| **Q13** | Mirror arena: sparse buffer with identical offsets, or dense + remap table? | Sparse | R1 **Decided (M8a): dense mirror.** A buffer the size of the used arena at identical offsets needs neither sparse binding nor a remap table; it is reallocated (doubling) when the arena grows |
| ~~Q14~~ | Windowing: raw Win32 or a windowing crate (`winit`)? | **Decided (R0): raw Win32**, ~150 lines, no crate | R0 |
| ~~Q15~~ | Primary draw path: indirect draws or mesh shaders? | **Decided (D13): mesh shaders + meshlets**; advanced strategies later (§6.4) | 2026-11-28 |
| **Q16** | Double-buffered mirror for all mirrored columns, or only for those written every frame? | All mirrored columns (simple) | R1 / R2 measurements M8a: all mirrored columns, two copies (one per frame in flight) |
| **Q17** | Meshlet builder: own Rust implementation, or meshoptimizer (C++, built from source like Slang/LLVM)? | meshoptimizer from source for the importer, behind a small interface | Before R2 (R2 can use procedural meshlets) M8a: own greedy builder for procedural meshes (`se-render/src/mesh.rs`); meshoptimizer still planned for imported assets. Spec 15 C3: the builder is the Slang kernel `meshlet_build` (`render/kernels/mesh.slang`) |

## 11. Implemented in M8a

**Crate `se-render`** (2026-11-29). Vulkan 1.3 through ash with `VK_EXT_mesh_shader`, raw Win32 window or offscreen target, validation layer on request.

**Scene shader.** `render.slang` is compiled per project with `slangc` against the project's generated `schema.slang` (G1): the GPU reads `Transform { pos, rot, scale }` and `Renderable { mesh, color }` with the same generated loaders as CPU jobs, through `fab_locate` in `fabric.slang` (the page-table walk `Lookup<C>` uses, now public). A schema without these fields fails at renderer creation with the Slang error.

**Mirror (§4).** A dense copy of the arena at identical offsets in device-local host-visible memory (resizable BAR; host memory otherwise), one per frame in flight. A sync copies:

| Case | What is copied |
|---|---|
| First use of a copy, structural change (`struct_epoch`), host write (`Runtime::host_epoch`: `fabric_mut`, swaps), arena growth | Every committed block of the arena (`Arena::for_each_readable`: free blocks contribute their header page) |
| Otherwise | Only the id pages of the mirrored fields whose change stamp is newer than the copy's last sync (`Executor::watch` / `changed_pages`), merged into byte runs |

A static scene uploads nothing; spinning 100k of 1M instances uploads their rotation pages (1.5 MiB per frame). Only `Transform` and `Renderable` are kept current between full syncs.

**Frame (§6.2).** One command buffer per frame, recorded in O(1):

1. **Cull** (compute, one thread per instance id): page walk, frustum test of the mesh's bounding sphere, LOD from projected radius, one append per wave (`WavePrefixCountBits`) into the draw list.
2. **Finalize** (one thread): the draw count → a 2D grid of meshlet-cull workgroups. **Driver finding:** the RX 9070 XT reports ~4·10⁹ task workgroups in X but wraps the X count at 2¹⁶; rows of 65535 are used for every grid (found when far instances vanished).
3. **Meshlet cull** (compute, 64 draws per workgroup, one thread per draw): per meshlet frustum and normal-cone culling into a 32-bit keep mask, survivors appended as `(draw, meshlet)` items with one global atomic per workgroup. Items are capped at the device's mesh-dispatch limit (`maxMeshWorkGroupTotalCount`: 4,194,304 on the RTX 4070 Ti). A **finalize** pass turns the item count into the mesh grid.
4. **Mesh** (one workgroup per item, one thread per vertex) and a Lambert fragment shader. Reverse-Z with an infinite far plane, D32.

**Geometry.** Procedural cube, UV sphere (with LOD chain), plane; greedy meshlets (≤ 64 vertices, ≤ 124 triangles, ≤ 32 meshlets per mesh) with bounding spheres and normal cones in the meshoptimizer convention. Since §7.1 meshes are fabric assets, drawn by meshlet groups without the 32-meshlet limit.

**Diagnostics.** GPU time per frame (timestamps), draw count always; meshlet-cull/mesh counters (meshlets in/out, triangles) with `Renderer::stats` (they cost contended atomics). `Renderer::probe` reads every instance back through the GPU loaders (parity tests). The R0 spike's capture path: `capture_next` / `take_capture`.

**Deferred to M8b:** user `[GpuJob]` codegen (done in spec 12: GPU jobs and `gpu: Gpu` components), the render graph (R3) and render config in RON, shader and pass hot reload, `gpu: Gpu` components, textures (materials and asset import: §7.1), async transfer queue and staging ring (uploads are direct writes into BAR memory), occlusion culling. RenderDoc labels.
