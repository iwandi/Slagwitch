# Slang-Eng

A data-driven ECS game engine. Game logic runs as **Slang** jobs on the CPU. All data lives in a **power-of-two block fabric** whose layout comes from configuration. A minimal **Rust** host runs it on many threads.

Status: **specification phase**. No code yet.

Start reading at [docs/spec/00-overview.md](docs/spec/00-overview.md).

| Spec | |
|---|---|
| [00 Overview](docs/spec/00-overview.md) | Goals, principles, glossary |
| [01 Data Fabric](docs/spec/01-data-fabric.md) | Blocks, formats, directory, repatterning |
| [02 Execution](docs/spec/02-execution.md) | Slang kernel model and CPU ABI |
| [03 Glue](docs/spec/03-glue.md) | Queries, execution graph, scheduler |
| [04 Host](docs/spec/04-host.md) | Rust crates, safety model, hot reload |
| [05 Configuration](docs/spec/05-config.md) | Config formats with examples |
| [06 Roadmap](docs/spec/06-roadmap.md) | Spikes, milestones, risks, decision log |
| [07 Rendering](docs/spec/07-rendering.md) | GPU-resident rendering: Vulkan, fabric mirror, GPU-driven draws |
| [08 Physics](docs/spec/08-physics.md) | Physics as Slang jobs on the fabric: Soft Step solver, colored constraint jobs, substeps |
| [09 Time and animation](docs/spec/09-time-animation.md) | Clocks (real, game, world, ui and project clocks), phases on clocks, bullet time; asset blobs and channel animation with Slang resolvers (A0/A1) |
| [10 Gameplay](docs/spec/10-gameplay.md) | Players and input (local, AI, later remote), tuning values and per-kind tables, templates, spawning and despawning, pooled instance reuse, singleton scopes, relations (G0–G7 implemented) |
| [11 Geometry and UI](docs/spec/11-geometry-ui.md) | Generated meshes (load time and run time), bindless textures, MTSDF atlases (msdfgen + FreeType from source), UI as fabric entities laid out by Slang jobs and drawn by a GPU UI pass (U0–U6 implemented) |
| [12 GPU work](docs/spec/12-gpu-work.md) | GPU jobs (`[GpuJob]`, GPU-resident components), procedural shapes generated in the mesh shader, the UI layout on the GPU (W0–W3 implemented) |
| [13 Navigation](docs/spec/13-navigation.md) | Navmeshes from grid maps, A* and string pulling per agent in Slang jobs, crowd costs; a tower-defense stress test (N0–N4 implemented) |
| [14 Engine shape](docs/spec/14-engine-shape.md) | Modules (`module.ron`, names on a search path, phase placement), the app shell `se-app` that runs a project without game Rust, engine state in the fabric (`Viewport`, `EngineStats`, `Camera`, `ClockControl`, `PhysicsWorld`), map-driven startup and tuning, prefabs; input and players as gameplay jobs, the fabric table for lookups, assets and scopes, generic spatial index and animation library in Slang, body setup as physics jobs relation policy, pool release and cell math as Slang jobs (K0–K4, S0–S4, I0–I2, P0–P4, B0–B1 implemented) |
| [15 Algorithms in Slang](docs/spec/15-algorithms-in-slang.md) | Every engine algorithm is Slang, load-time builds included: kernels (`[Kernel]`, `In<T>` / `Out<T>` / `Scratch<T>`, outputs that grow by rerunning, their own cached library, `module.ron` `kernels`), the inventory of Rust that still computes, milestones C0–C7 (C0–C3 implemented: kernels, the navmesh build and host path queries, convex hulls, mesh generation and meshlets); kernels work block-wise: 64 KiB chunk chains, magazines, resumable kernels, views and writers, flat arrays for random access |

## Engine crates

| Crate | Status |
|---|---|
| [`crates/se-fabric`](crates/se-fabric/src/lib.rs) | M1 core: arena, buddy allocator, schema, streams, id-page tables, LF1 blocks, id pools, snapshot; M4a: LK1 lookup blocks, optional components; M4e: LinearN blocks; M4f: LookupN lists ([spec 01 §11](docs/spec/01-data-fabric.md)) |
| [`crates/se-schema`](crates/se-schema/src/lib.rs) | RON config loading and schema compilation into se-fabric; schema diff and migration planning (M5a) ([spec 04 §3](docs/spec/04-host.md), [05 §9](docs/spec/05-config.md)) |
| [`crates/se-slang`](crates/se-slang/src/lib.rs) | Job toolchain: reflection, generated `schema.slang` and batch entries, slang-llvm compile; `Lookup<C>` random access in `fabric.slang` (M4b); `CommandBuffer<E>` / `Commands<E>`, `WorldCommands`, `[Changed]`, `[Handle]` (M4c/M4d); `Span<T>` / `RWSpan<T>` (M4e), list commands (M4f), `Region_<domain>` neighbor, box and k-nearest queries (M6a–M6c) ([spec 02 §5, §6.2, §10](docs/spec/02-execution.md)) |
| [`crates/se-exec`](crates/se-exec/src/lib.rs) | Execution and glue: segments, batches, binding plans, Direct/Masked dispatch (M2); static solver, worker pool, parallel frames, sync points (M3); Indexed dispatch over mixed formats, component add/remove commands (M4a); `Lookup<C>` binding and solver reads (M4b); `Runtime::swap` hot swap (M5a); command gather, keyed delivery and `Commands<E>` dispatch (M4c); change stamps, detectors, structural commands from jobs (M4d); LinearN span binding (M4e); LookupN list spans and list commands (M4f); spatial domain index and `Region` binding (M6a), incremental index rebuilds (M6c); repeated phases, graph-colored jobs with `RWLookup<C>`, resolved references (P0); clocks and phases on clocks (T0); asset stores and `Asset<T>` binding (A0); animation resolvers on both paths and clip uploads (A1) (
[spec 03 §9](docs/spec/03-glue.md), [08 §4](docs/spec/08-physics.md), [09 §3](docs/spec/09-time-animation.md)) |
| [`crates/se-host`](crates/se-host/src/lib.rs) | Host: open a project, hot reload of Slang jobs and config with data migration, polling file watcher (M5a); background builds (M5b) ([spec 04 §6](docs/spec/04-host.md)) |
| [`crates/se-physics`](crates/se-physics/src/lib.rs) | Physics as engine content (P1): the `physics/` module (schema, contact pattern, Slang jobs ported from box3d's Soft Step solver: grid broadphase, sphere/box collision with SAT and clipping, graph-colored contact solver with substeps, warm starting, friction); restitution and island sleep (P2); joints and ragdolls (P3a); prismatic and wheel joints and vehicles (P3c); capsules, ray casts and the `physics_lib` Slang module for game jobs (P3b); shape casts, continuous collision and a character mover (P3d); convex hulls (P3e), up to 64 points as shared assets (A0); kinematic bodies for animation resolvers (A1); body setup helpers; hulls built by the kernel `hull_build` ([spec 08](docs/spec/08-physics.md), [15 C2](docs/spec/15-algorithms-in-slang.md)) |
| [`crates/se-render`](crates/se-render/src/lib.rs) | GPU-resident rendering (M8a): Vulkan via ash, dense fabric mirror with change-driven uploads, GPU instance cull + LOD, compute meshlet cull + mesh-shader draw, offscreen captures; meshes and materials as fabric assets drawn by meshlet groups (M8b); mesh generators, triangulation and meshlets as the render module's kernels ([spec 07 §7.1, §11](docs/spec/07-rendering.md), [15 C3](docs/spec/15-algorithms-in-slang.md)) |
| [`crates/se-game`](crates/se-game/src/lib.rs) | Gameplay foundations (G1–G7): tuning groups and tables as asset blobs, templates and `spawn_template`, startup spawns, scope singletons (`Global<C>`, `Teams<C>`, `Players<C>`, `Pawns`), relations (`attach`/`detach`, `Parent<C>`, `Children<C>`), pooled patterns, the gameplay module (`Player`, `Lifetime`, …), `PlayerManager` ([spec 10](docs/spec/10-gameplay.md)) |
| [`crates/se-input`](crates/se-input/src/lib.rs) | Input devices (G6): keyboard and mouse events from the window, XInput gamepads, action mapping from `input/*.ron` with button edges ([spec 10 §3](docs/spec/10-gameplay.md)) |
| [`crates/se-font`](crates/se-font/src/lib.rs) | SDF atlases (U0): fonts and SVG-path icons through msdfgen + FreeType into packed MTSDF atlases with metrics and kerning, cached on disk ([spec 11 §5](docs/spec/11-geometry-ui.md)) |
| [`crates/se-ui`](crates/se-ui/src/lib.rs) | UI (U4–U6): the UI module (`UiRect`, `UiNode`, `UiLayout`, `UiStyle`, `UiText`, `UiIcon`, `UiImage`, `ui_layout`), screens from `ui/*.ron`, text helpers for jobs, `set_text`, `find` ([spec 11 §6](docs/spec/11-geometry-ui.md)) |
| [`crates/se-nav`](crates/se-nav/src/lib.rs) | Navigation (N0–N4): navmeshes from `maps/*.ron`, the nav module (`NavAgent`, `NavPath`, `NavCrowd`; jobs `nav_plan`, `nav_steer`, `nav_crowd`; kernels `nav_build`, `nav_find_path` over the shared `nav_lib.slang`) ([spec 13](docs/spec/13-navigation.md), [15 C1](docs/spec/15-algorithms-in-slang.md)) |
| [`crates/se-app`](crates/se-app/src/lib.rs) | App shell (K2): `App::open` / `run` load a project with its modules (atlases, generated meshes, the active map's navmesh, native `ModuleHost`s), build and solve, open the window or an offscreen target, step at a fixed rate, write `Viewport` and `EngineStats`, render from the `Camera` singleton; common command line (`--set`, `--var`, `--opt`, `--offscreen`, `--capture`, `--report`); the geowars and towers examples are data only ([spec 14](docs/spec/14-engine-shape.md)) |
| [`crates/se-import`](crates/se-import/src/lib.rs) | Asset import through Assimp (glTF, FBX, OBJ, Collada, PLY, STL): meshes, materials and node hierarchies into fabric assets; spawning models ([spec 07 §7.1](docs/spec/07-rendering.md)) |

```powershell
powershell -File tools\check.ps1     # fmt, clippy, tests, no_std build
```

```powershell
cargo run -p se-exec --release --example integrate_bench   # M2: 1M-instance integrate vs Rust
cargo run -p se-exec --release --example frame_bench       # M3: parallel frames, 1-32 threads
cargo run -p se-fabric --release --example migrate_bench  # M5b/M5c: config-reload migration (copying and in place), 1M instances
cargo run -p se-exec --release --example boids_bench      # M6: 100k boids, neighbor queries (`-- profile`: 1-thread breakdown, `-- frozen`: in-place index updates)
cargo run -p se-render --release --example scene_demo     # M8a: 1M rendered instances (`-- --overview`, `-- --stats`, `-- --offscreen --frames 300 --capture scene.png`)
cargo run -p se-app --release --example towers            # N3/K3: tower-defense navigation stress test (`-- --var map=maze --set waves.rate=200 --set waves.rate_growth=0 --set level.interval=0.5 --set level.max_agents=6000 --report`)
cargo run -p se-app --release --example geowars           # G7/U6/K3: Geometry Wars-style shooter, local co-op (Enter / pad Start to join), AI attract mode, SDF HUD (`-- --offscreen --frames 3600 --capture geowars.png --report`, `--noscreens`)
cargo run -p se-exec --release --example anim_bench       # A1/TQ4: 100k values by animators vs. tracks (routing cost)
cargo run -p se-physics --release --example physics_demo  # P1/K4: 20-row box pyramid + 10k spheres, ragdolls, cars, rocks on the app shell (`-- --var spheres=N --threads N --report`)
```

## Toolchain

Slang and LLVM are built from source. See [docs/spec/04-host.md §8](docs/spec/04-host.md).

```powershell
powershell -File tools\build-llvm.ps1    # LLVM 21.1.2 + clang -> third_party\llvm-21.1.2
powershell -File tools\build-slang.ps1   # Slang 2026.8 + patches -> third_party\slang-src-2026.8
powershell -File tools\build-assimp.ps1  # Assimp 6.0.6 (static, /MD) -> third_party\assimp-6.0.6, for se-import
powershell -File tools\build-freetype.ps1  # FreeType 2.15.0 (static, /MD) -> third_party\freetype-2.15.0, for se-font
powershell -File tools\build-msdfgen.ps1   # msdfgen 1.13.1 + extensions (static, /MD) -> third_party\msdfgen-1.13.1, for se-font
```

Spikes: [S1 ABI](spikes/s1-slang-cpu/README.md) · [S2 reflection](spikes/s2-reflection/README.md) · [S4/S4b performance](spikes/s4-perf/README.md) · [S5 job model](spikes/s5-job-model/README.md) · [R0 Vulkan](spikes/r0-vulkan/README.md)
