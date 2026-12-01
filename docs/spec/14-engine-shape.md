# 14 — Engine shape: modules, the app shell, and policy in Slang

Status: **implemented** (2026-11-30: K0–K4, S0–S4, I0–I2, P0–P4, B0–B1; deviations in §10). A review of the examples (geowars, towers, physics_demo, scene_demo) against the fabric and the glue found two gaps. First, there is no engine shell: every game is a Rust program of 250–320 lines that wires modules by hand in a fixed order and carries game logic the jobs should own (camera follow, mouse aim, map spawns, perf text). Second, policy has grown back into the Rust glue (relation cascades, pools, templates, clocks, scope tables, the spatial gather), and every binding kind is special-cased in four places. This spec reshapes both. §9 lists the milestones; §10 records what was built.

## 1. Goals

- **A game is a project, not a program.** A project is config, Slang jobs and assets. `se_app::main()` (or the `slagwitch` binary) runs it. The geowars and towers examples carry no game Rust.
- **Modules plug in one way.** A module is a directory with a `module.ron`. It brings schema, patterns, jobs, phases and config roles. Rust module hosts exist only for I/O and load-time builds (atlases, navmeshes, hulls, imports). **Superseded by spec 15:** load-time builds are algorithms and belong in Slang (kernels); Rust module hosts keep I/O and bindings only.
- **Engine state the game needs lives in the fabric.** The window's view, the camera, engine statistics and input devices are components. Jobs read and write them; the host reads the camera.
- **Policy in Slang, primitives in Rust.** Rust keeps memory, threads, dispatch, compile, sort and I/O (spec 15 narrows this: every algorithm, sorting included, is Slang). Relations, pools, templates, clocks, input mapping and player slots become engine jobs and Slang libraries.

## 2. Decisions

| # | Question | Decision |
|---|---|---|
| D14.1 | Where are modules found? | **By name on a search path**: the project's `modules/`, then `engine.ron` `module_paths`, then the engine's own modules (every `crates/*/<name>/module.ron`). A name containing `/` or starting with `.` is still a path (old projects keep working). |
| D14.2 | May a project bring Rust? | **Yes, optionally**, through the `App` builder (`App::builder(dir).host(Box<dyn ModuleHost>)`). The examples do not. |
| D14.3 | Who orders module phases? | **Placement constraints in `module.ron`** (`after`, `before`, `first`, `last`). A phase the project pipeline lists keeps the project's position; an unlisted module phase is inserted by its constraint. |
| D14.4 | Prefabs | **Templates grow parts**: a template may list child parts (template + relation), spawned together. UI screens, ragdolls and vehicles use the same mechanism. |
| D14.5 | Re-declaring a module component | A project may re-declare a module component with **identical fields** to change its attributes (`gpu` residency, storage). Any field difference is an error. |

## 3. Modules (`module.ron`)

```ron
Module(
    name: "ui",
    requires: ["render", "gameplay"],
    jobs: ["jobs/ui.slang"],                          // CPU and GPU job files, relative
    options: { "cpu_layout": (jobs: ["jobs/ui_cpu.slang"], replaces: ["jobs/ui.slang"]) },
    phases: [ (name: "ui", place: Before("lifetime")) ],
    prelude: ["jobs/ui_lib.slang"],                   // Slang library code every job may import
)
```

- `requires` pulls modules in transitively; a module's data merges before the modules that require it, and all modules before the project.
- `jobs` replaces the hand-written `module_jobs()` lists. `options` are switched on in `engine.ron` (`options: ["ui.cpu_layout"]`) or from the command line (`--opt ui.cpu_layout`).
- `phases`: `place` is `First`, `Last`, `After("x")` or `Before("x")`. Unknown anchors are errors.
- `prelude` files are Slang modules, not Rust strings: the generated parts shrink to constants and type aliases.

The engine modules:

| Module | Requires | Owns |
|---|---|---|
| `core` | — | `Transform`, `EngineStats`, `Viewport` |
| `render` | core | `Renderable`, `Procedural`, `Camera`; mesh and material assets |
| `input` | core | `InputDevices` (raw device state, written by the host) |
| `gameplay` | core, input | players, scopes, lifetimes, relations, input mapping and slot jobs |
| `ui` | render, gameplay | UI components, layout jobs, text library |
| `nav` | core | navmesh assets, agents, planning and steering jobs |
| `physics` | core | bodies, joints, contacts, solver jobs |

## 4. The app shell (`se-app`)

`App` is the composition root. `App::open(project, options)` runs the sequence every example hand-rolled: load the project and its modules, compile, create the fabric, run the module hosts' load-time builds (atlases, meshes, navmeshes, hulls), build the jobs (module jobs + every `jobs/*.slang` of the project, module preludes), solve, start the runtime, install the gameplay tables and relations, open the window or an offscreen target, load the GPU jobs, spawn the startup screens. `App::run()` is the frame loop: pump the window, write `InputDevices` and `Viewport`, run fixed steps, write `EngineStats`, render from the fabric's camera, capture, report.

`engine.ron` gains an `app` section:

```ron
Engine(
    modules: ["render", "gameplay", "ui"],
    app: (
        title: "Geometry Wars", size: (1600, 900), fixed_hz: 60.0, max_steps: 4,
        screens: ["hud"],                 // spawned at start
        offscreen_frames: 1800,           // default --frames with --offscreen
    ),
)
```

Command line, common to every project: `--frames N --offscreen --capture out.png --validation --novsync --threads N --opt module.option --set group.value=v` (tuning overrides) and `--report` (the per-window stats line on stdout). The examples become `fn main() { se_app::main_in(env!("CARGO_MANIFEST_DIR"), "examples/geowars") }`.

### 4.1 Engine state in the fabric

| Component (module) | Fields | Written by |
|---|---|---|
| `Viewport` (core) | `size` (pixels), `vp` (view-projection, F32x4x4), `cursor` (NDC), `aspect` | the app, before each step |
| `EngineStats` (core) | `fps`, `sim_ms`, `gpu_ms`, `render_ms`, `frame`, `dropped`, `phase_us[16]` | the app, every frame (change-tracked) |
| `Camera` (render) | `eye`, `target`, `up`, `fov_y`, `near` | game jobs; the renderer reads the first live camera |
| `InputDevices` (input) | keys (256-bit), mouse buttons, cursor, wheel, 4 pads (buttons, sticks, triggers, connected), edge bits | the app, before each step |

The engine patterns `view`, `stats` and `devices` are singletons spawned by the core and input modules; projects spawn their camera from a template (`render` provides `camera`).

## 5. Slang libraries instead of Rust strings

- UI text helpers (`UI_HELPERS`), `Pawns`, `possess`, `tuning`/`row` become library code in module preludes. Generated code keeps only constants (`FIELD_*`, `TEMPLATE_*`, `REL_*`), type aliases and tables.
- `Region_<domain>`, `Query_`, `Nearest_` become one generic `Region<D : IDomain>` in `fabric.slang`; codegen emits a `Domain_<name> : IDomain` with static bounds.
- Animation channels: generic samplers and blenders over `IInterp<V>`; codegen emits conformances only.
- One opcode table for `WorldCommands`: Rust and Slang constants are generated from it.

## 6. Input and players as jobs

- The host writes only `InputDevices`. Action mapping (`input/*.ron`) compiles to a binding table asset; the gameplay job `input_map` evaluates it per local player into `PlayerInput` (the generated `apply_actions` writes the project's action fields).
- Join, leave and AI fill (`PlayerManager`) become the gameplay job `player_slots` over a `PlayerSlots` singleton: it spawns and despawns players through commands, the same way AI players are already driven by jobs.
- The mouse anchor is the player's pawn projected through `Viewport.vp`, inside `input_map`.

## 7. Sync-point policy in Slang

- **Primitives (Rust):** spawn, despawn, add/remove component, list push/remove/clear, set field bytes, bump generation, and a `Despawned` command stream.
- **Relations:** an engine job in a sync sub-phase reads `Commands<Despawned>` and records cascades (despawn or detach). The sync point repeats the sub-phase until no new commands (bounded by the relation depth).
- **Pools and templates:** templates are asset blobs of `(field, words)`; `spawn_template` is a library function emitting `spawn` + `set` records. Pool release is an engine job (add `Inactive`, apply inactive values, bump generation); acquire keeps a Rust free list.
- **Scope tables** (global, teams, players) live on the global singleton and are read through `Lookup`; `publish_scopes` disappears.
- **Clocks** are fabric entities (`Clock { parent, scale, paused, dt, time }`) advanced by an engine job at frame start; scale and pause requests are ordinary commands.

## 8. One binding mechanism

- Every job receives one engine uniform, `FabricView`: arena, shift, generation table, per-stream L1 and epoch, asset index, domain indexes, scope tables. Random-access parameters (`Lookup`, `RWLookup`, `Asset`, `Region`, scopes, handles) build themselves from it through `IEngineParam`.
- The binding plan becomes a generic table of `(offset, source)`; the solver receives one generic access list `(component, field, access, indirect)` per parameter instead of matching binding kinds and label prefixes.
- `CommandBuffer`, `WorldCommands`, `Commands`, contributions and animation events share one record-segment type.

## 9. Milestones

| Track | Milestone | Exit test |
|---|---|---|
| K | **K0** `module.ron`, names on a search path, `requires`, module jobs, options, phase placement, component refinement | the old relative paths and the new names load the same projects; module jobs come from the project; a module phase is placed without being listed |
| K | **K1** `core` and `render` own `Transform`, `Renderable`, `Procedural`, `Camera`, `Viewport`, `EngineStats`; projects drop their copies | all render, physics, UI and nav tests pass with the shared definitions |
| K | **K2** `se-app`: `App::open` / `run`, CLI, module hosts, camera from the fabric, `Viewport` and `EngineStats` written each frame | an app test opens the UI test project offscreen, runs frames and captures |
| K | **K3** examples on the app: geowars and towers without game Rust (camera, aim anchor, perf text as jobs; the towers map from startup config and `map:` values); examples move to `se-app` | `--offscreen --frames N --capture` matches the old runs' behaviour; the example `main`s are one line |
| S | **S0** Slang text in Rust strings moves to module prelude files | no `public` Slang in Rust string literals outside codegen of constants |
| I | **I0** `InputDevices` in the fabric; **I1** `input_map` job; **I2** `player_slots` job, `PlayerManager` removed | the players test passes with the jobs; geowars joins with Enter / Start |
| P | **P0** one opcode table; **P1** clocks in the fabric; **P2** scope tables in the fabric; **P3** relations as engine jobs; **P4** templates as blobs, pool release as a job | the gameplay, relation and pool tests pass; frame bench within 5 % |
| B | **B0** `FabricView` and `IEngineParam` for `Lookup` / `Asset` / handles; **B1** regions, scopes, records; generic access lists in the solver | all exec tests pass; integrate and boids benches within 5 % |
| S | **S1** generic `Region`; **S2** generic animation channels; **S3** physics `body_init` job and tuning instead of `configure`; **S4** spatial gather in Slang (kept only if `boids_bench` stays within 10 %) | the same tests and benches |
| K | **K4** prefabs: templates with parts; UI screens, ragdolls and vehicles as prefabs; physics_demo on the app | physics_demo carries no scene Rust |

## 10. Implemented

### K0 — modules (2026-11-30)

- `se_schema::module`: `ModuleCfg` (`Module(...)` in `module.ron`: `name`, `requires`, `jobs`, `prelude`, `options`, `phases`), `find_module` (project `modules/`, `engine.ron` `module_paths`, then every `crates/*/<name>/module.ron`; names with `/`, `\` or a leading `.` stay paths), `resolve` (requirements first, cycles and duplicate names are errors, a directory without `module.ron` is a data-only module), `place_phases` (unlisted module phases inserted by `First`/`Last`/`After`/`Before`, with their `repeat` and `clock` unless the project sets them; an empty project phase list stays empty).
- `Project::{modules, dir, job_files(options), prelude_files(), has_module}`; `job_files` = module jobs with `engine.ron` `options` and the caller's, then the project's `jobs/*.slang`.
- D14.5: `add_schema` lets a re-declared component with the same field names and types replace the module's (defaults, `gpu` residency); any other difference stays a duplicate error.
- `module.ron` for `core`, `render`, `input`, `gameplay`, `ui` (option `cpu_layout`), `nav`, `physics` (its seven phases on the world clock with the substep and island repeats). Every engine and test project names modules instead of paths.
- Tests: `se-schema/tests/modules.rs` (order, job files with options, phase placement with repeat and clock, refinement, unknown module and anchor errors).

### K1 — core and render own the shared components

- `crates/se-exec/core`: `Transform` (mirrored), `Viewport`, `EngineStats` on the engine singleton (pattern `engine`, scope Global), and `core_lib.slang` (`stats_live`, `stats_phase_ms`). Named `Viewport`, not `View`: the renderer's shaders have their own `View`.
- `crates/se-render/render`: `Renderable`, `Procedural`, `Camera` (pattern `camera`, scope Global).
- `Global<C>` resolves to the global singleton whose pattern holds C (several Global patterns per project; `Game::global_of`; `Game::global` is the project's, the last declared).
- Deviations: Array fields have at most 16 lanes, so the live counts are four 16-wide fields; 16 F32 lanes are generated as a 4×4 matrix (hence the `stats_*` helpers). `FrameStats::phase_us` grew to 16 phases.

### K2 — the app shell (`crates/se-app`)

- `App::open` / `App::open_with` / `App::builder(dir).host(..)`, `App::run`, `App::step`, `App::camera`, `main_in(base, rel)`; `Options::parse` (`--frames --offscreen --capture --validation --novsync --threads --opt --set --var --report --noscreens --out`).
- `ModuleHost` (D14.2): `prepare_fabric(LoadCtx)`, `prelude`, `install`, `step`.
- Load-time builds: UI atlases, generated meshes (named `mesh.<name>`), the active map's navmesh (named `nav.<map>`). The app prelude adds `PHASE_<name>` constants.
- Per frame: `InputDevices` and `Viewport` before the steps, `EngineStats.frame` every frame, the averages every 0.5 s (300 frames offscreen), rendering from the `Camera` singleton; join and leave messages from the player table.
- `engine.ron` `app`: `title`, `size`, `fixed_hz`, `max_steps`, `screens`, `offscreen_frames`, `lod_px`, `vars`. `se_host::solve_options` is public (the app uses the full pipeline: repeats, clocks).
- Tests: `se-app/tests/app.rs` (options; geowars offscreen with capture, `--set`, engine state and camera in the fabric; towers map; the maze variable).

### K3 — the examples are data

- geowars and towers moved to `crates/se-app/examples/*/` with one-line `main`s; se-render lost its dev-dependency cycle on se-game, se-ui and se-nav.
- geowars: `camera_follow` job; the perf line is a `hud_text` kind (`stats_live`, `ui_push_fixed`); health bars from tuning `hud.bars`; `--heavy` and `--nobars` are documented `--set` lines in `engine.ron`.
- towers: `startup/map.ron` spawns tiles, walls and towers per map character (`map: (chars: ...)`, `MapCell(offset: ...)`); each map's `tuning` exports fill the `level` group (`cell:S.k`, `count:S`, `asset:nav.<map>`); `--var map=maze`; `camera_fix`; the perf line with `plan_rate`, `stats_phase_ms(e, PHASE_nav_plan)`.
- se-game: `name_value`, `set_active_map` / `active_map`, `override_tuning` (before the runtime), map startup spawns and `InitGen::MapCell`, `Gameplay::maps`.

### S0 — Slang out of Rust strings (UI and gameplay)

- `ui/jobs/ui_lib.slang` (the `UiString` helpers, plus `ui_push_fixed`) and `gameplay/jobs/gameplay_lib.slang` (generic `tuning<T>` / `row<T>`, `Players<C>`, `Pawns`, `possess`, slot helpers, `SOURCE_*` / `DEVICE_*`) are module preludes; `Project::gameplay()` appends every module's prelude files to the generated prelude. Generated code keeps the constants, `ui_push_text`, `input_kind`, `input_write`, `spawn_player`.

### I0–I2 — input and players as jobs

- Input module `crates/se-input/input`: `InputDevices` (pattern `devices`, scope Global). se-input keeps only `Devices`, `DeviceState` (`Devices::state`), key and pad names; `ActionMap` and `PlayerManager` are gone (se-input no longer depends on se-schema).
- Gameplay module: `PlayerSlots` + `SlotPolicy` (pattern `players`, scope Global), command `SlotOf`, assets `InputBinding` and `InputRules`. Jobs `player_scan` (phase `player_scan`, first) and `player_table` (phase `players`) rebuild the table from the players every frame; `jobs/input.slang` (option `gameplay.input`, switched on when the project has input actions) holds `player_slots` (join, leave, disconnect, AI fill and take-over, single-player attract mode) and `input_map` (the binding table, the strongest binding wins, button edges in `PlayerInput.held`, `CursorFrom` from the pawn projected through `Viewport`).
- `Players<C>` and `Pawns` read the table through a hidden `Lookup<PlayerSlots>` (shared per job, like the hidden component lookups); a slot counts while its player is alive. The host writes the scope tables once at install.
- `input/*.ron` `players: (max, ai_min, attract_after, keyboard_scheme, pad_scheme)` replaces the host's `Mode`; `Game::set_players` changes it at run time; `se_game::input::{compile, DevicesWriter}`.
- Host API: `Game::player(f, slot)`, `players(f)`, `pawn(f, slot)` read the table; `join` / `leave` stay for hosts and tests and update the table directly.
- Deviation: a player a job spawns is in the table from the next frame (the table is rebuilt from the players' reports, never from provisional handles).
- Tests: `se-game/tests/players.rs` (devices only, no host player logic), `se_game::input` unit test, `se_input` state test.

### P0 — one opcode table

- `crates/se-exec/build.rs` generates `se_exec::abi` (`WCMD_*`, `FAB_PROVISIONAL_ID`) from `fabric.slang`; `gather_world` matches on the generated constants, `PROVISIONAL_ID` is `abi::FAB_PROVISIONAL_ID`, and an opcode the glue does not know is skipped instead of being read as an addition.

### B0 — the fabric table (Lookup, RWLookup, Asset)

- Jobs that reach the fabric take one view: `fw`, `fshift`, `fgen` and the fabric table `ftab` (per component c: L1 block, structural epoch, asset index block at words 3c..3c+3). `Lookup<C>(fw, fshift, fgen, ftab)`, `RWLookup<C>(fw, fwr, fshift, fgen, ftab)` and `Asset<T>(fw, fshift, ftab)` read their own entries (`C.id()`); the per-parameter `l_` / `e_` / `ax_` arguments, their offsets in `Entry` and their rebinding are gone. The table is per entry, sized once at load (no allocation when a structural change rebinds).
- Not done here (B1): regions and scopes still take their own arguments, and the GPU job generator (`se_slang::gpu`) keeps the old constructors, which stay as overloads.

### S1 — one generic spatial index

- `fabric.slang`: `IDomain` (bounds as static functions), `RegionIndex<N, D>`, `RegionQuery<N, D>`, `RegionNearest`. Codegen per domain emits only `Domain_<name> : IDomain`, `Query_<name>` / `Nearest_<name>` aliases and a thin `Region_<name>` (snapshot columns, typed accessors, forwarding); about 120 lines of Slang-as-Rust-strings are gone.
- The bounds are compile-time constants through `IDomain`: a first version with runtime bounds fields measured slower; with `IDomain`, an A/B against HEAD (`boids_bench`, 3 interleaved runs) is equal: 1 thread 23.6–24.0 ms (HEAD 23.7–24.5), 32 threads 2.78–3.09 ms (HEAD 2.89–3.10). The boids suite stays bit-exact.

### B1 (scopes) / P2 — scope tables are fabric data

- The fabric table grew to five words per component: the handle of the global singleton holding it (`Executor::set_global`, carried across hot swaps). `Global<C>(lookup, ftab)` reads its handle there (`fab_global<C>`); `Teams<C>` and `Players<C>` / `Pawns` (gameplay library) read the `TeamSlots` and `PlayerSlots` tables of the gameplay module's `players` singleton through a hidden lookup. The `ScopeTable` uniform, its hidden parameters and the per-job uniform writes are gone; `Game::publish_scopes` names the singletons once at install and writes `TeamSlots`.
- Record buffers: `CommandBuffer<E>` and `WorldCommands` segments are one type (`Segments`: units of `stride` bytes, `per_slot` units per slot, `counters` per batch; `size`, `reset`, `bind`, `words`), replacing `RecordBuf`'s and `WorldBuf`'s parallel code.
- Deviation: regions keep their own arguments. Their snapshot buffers are host memory built per phase, not fabric blocks, so they cannot come from the fabric table.

### S3 — body setup as jobs

- Physics module job file `jobs/setup.slang`, phase `body_setup` (first): `collider_setup` derives the bounding radius from shape and extent; `mass_setup` derives inverse mass, local and world inverse inertia from `Collider.density` (new field, default 1000) for spheres, boxes and capsules. Bodies already set up are skipped (radius > 0; inverse mass > 0, density ≤ 0, `Kinematic`). `Fields::write` writes shape, extent and density only (hulls and kinematic bodies are still set up on the host: it knows hull volumes and inertia; spec 15 C2 moved hulls to the kernel `hull_build` and the `hull_mass_setup` job). `se_physics::job_files()` replaces `job_file()`.
- Physics configuration is fabric data: `PhysicsWorld` (gravity, `max_radius`, `max_static_radius`, with the old values as defaults) on the physics module's `physics_world` singleton, read by `find_pairs`, `integrate_velocities`, `finalize` and the test scene's probe and walk jobs through `Global<PhysicsWorld>`. `se_physics::configure(&mut Runtime, ..)` writes it (spawning the singleton where no gameplay install did). `Global<C>` now reads its value once per batch.

### K4 (partial) — the physics demo on the app

- `crates/se-physics/tests/data/stack` is also a module (`module.ron`: its probe and character jobs, phase `probe` last); `examples/physics_demo/` is a project of that module, a pipeline with a `camera` phase and an `orbit` camera job. `physics_demo.rs` is the scene's native `ModuleHost` (`--var spheres=N`, `capsules`, `ragdolls`, `cars`, `walkers`, `rocks`, `bullet_time`): bodies, joints, hull rocks and meshes at load, `configure` and bullet time at install. `LoadCtx` carries the `--var` values.

### K4 — prefabs

- Templates grow parts (`TemplateCfg::{parts, refs, lists}`, `PartCfg { template, offset, values, refs, lists, relation }`): a prefab is a root template plus named parts, placed at the root's position plus their offsets, linked by InstanceRef fields naming other parts (`"root"`), pushes into LookupN lists and relations.
- Hosts: `Game::spawn_prefab(rt, name, pos, each)`; startup spawns of a prefab expand it around every root. Jobs: the gameplay prelude generates `uint64_t spawn_prefab_<name>(WorldCommands w, float3 pos)` (spawns, positions, literal part values, refs, list pushes, relations as records).
- Handles in values: `gather_world` renumbers provisional handles inside `set` and `push` payloads (segment offset → spawn number) and the sync point resolves them, so parts spawned in one frame can name each other (allocation-free).
- The ragdoll is data: `crates/se-physics/tests/data/stack/templates/ragdoll.ron` (11 boxes, 10 joints, JointEdges lists); the physics demo spawns its 40 ragdolls with `spawn_prefab`. Tests: `se-physics/tests/prefab.rs` (a host prefab falls in one piece; a job prefab's joints name living bodies).
- Deviations: part offsets are translations (the root's rotation does not turn them), so cars (random headings) are still built by `se_physics::vehicle`; UI screens keep their own config role (`ui/*.ron`, `Ui::spawn_screen`); prefab part values for jobs must be literals (tuning references are host-only).

### P1 — clock control is fabric data

- Core component `ClockControl` (per-clock scale in four F32x4 lanes, a pause bitmask) on the engine singleton. `Runtime::bind_clock_control(h)` (called by `Game::publish_scopes`) makes the runtime apply it at every frame start; `Runtime::set_clock` writes it from the host. Jobs read `Global<ClockControl>` and commit changes with ordinary `set` records (`clock_set_scale`, `clock_pause`, `clock_commit` in `core_lib.slang`).
- Removed: the `WCMD_CLOCK_SCALE` / `WCMD_CLOCK_PAUSE` opcodes, `WorldCommands.set_clock_scale` / `pause_clock`, `WorldCommand::ClockScale` / `ClockPause`, the runtime's clock request queue and `FrameStats::{clock_requests, clock_ignored}`. Projects without the core module keep the Rust clock API (`clocks_mut`, `set_clock`).
- Deviation: the clock math itself (a parent's step times the scale) stays in the runtime, which needs every clock's step before the first phase to fill `Frame` and skip paused phases.

### S2 — one generic animation library

- `fabric.slang`: `IAnimChannel` (associated value, key and contribution types; key and contribution accessors; the interpolation's value arithmetic: `mix`, `fade`, `add`, `sub`, `scale`, `zero`), `IAnimRotation`, the shared play state `AnimPlay`, `AnimCrossing`, and the generic `anim_length`, `anim_sample` (binary search, Catmull-Rom on uneven key times), `anim_event_key`, `anim_animator` (crossfades), `anim_track`, `anim_blend_linear` / `_step` / `_rotation`.
- Codegen per channel emits only `AnimChannel_<n>` (one-line statics) and thin wrappers that keep the names jobs and resolvers call (`anim_sample_<n>`, `anim_animator_<n>`, `anim_track_<n>`, `anim_blend_<n>`, `anim_events_<n>`, ...): about 180 lines of Slang-as-Rust-strings became 30 lines of adapters.
- The 11 animation tests pass unchanged (thread-count bit-identity included); `anim_bench` A/B against HEAD, two interleaved runs: animators 2.21 ms / 0.18 ms (HEAD 2.20–2.21 / 0.18), one track each 3.86–3.88 / 1.27–1.30 ms (HEAD 3.92–3.95 / 1.22–1.34), two tracks 7.26–7.31 / 1.69–1.80 ms (HEAD 7.32–7.35 / 1.71–1.80).

### P3 — the relation policy is a Slang job

- Sync-phase jobs: jobs of phase `sync` stay out of the plan (`Plan::sync`); the runtime runs them inside sync points on commands it posts (`Executor::post_commands`, `command_id`, `gather_world_more`).
- Gameplay module: command `Orphaned { target, relation }`, asset `RelationPolicy` (per relation: the child field, cascade or detach; uploaded by `Game::prepare_fabric`), job `relation_policy` (`jobs/relations.slang`): a despawning parent's children are despawned (cascading through their own children, round after round in the same sync point) or detached by records the job writes.
- Rust keeps the primitives: unlinking a dying child from its parent's list or 1:1 field, 1:1 replacement on attach, and collecting a dying parent's children into `Orphaned` records. Without the job (projects without the gameplay module's jobs) the runtime applies the policy itself (`drop_child`).
- `FrameStats::orphans`; the relation test asserts that the job decided. A heavy geowars run (dense waves, health bars on every enemy, 1800 frames) shows the `resolve` phase, where enemies and their bars die, at 0.01 ms.

### P4 — templates and pool values are fabric data, pool release is a Slang job

- Gameplay module assets `TemplateValue` (blob t: template t) and `PoolValue` (blob p: pattern p's inactive values), rows of (field, word count, 16 words); `Game::install` uploads them (`upload_values`) and re-uploads on tuning changes; `GameTables::template_values` makes the runtime apply job spawns' templates from the fabric (`game::apply_rows`).
- Command `Released { target, pattern }` and the sync-phase job `pool_release` (`jobs/pools.slang`, option `gameplay.pools`, switched on by the loader for projects with pooled patterns): the job adds `Inactive` and writes the inactive values with `WorldCommands.set_words` (new: up to 16 raw words). The runtime keeps the primitives: the generation bump at release (old handles go stale at once) and the free list, which the instance joins at the end of the sync point; acquiring stays Rust. Without the job the runtime releases as before. `FrameStats::released`; the arena tests now build the project's module jobs (`Project::job_files`) and assert the job path.
- Deviation: `spawn_template` stays one record whose template the runtime applies from the fabric blob. As separate `spawn` + `set` records the examples' templates (3–22 values against 1–8 budgeted overrides) would multiply the records per spawn (the geowars director from about 64 to about 272 per slot) and replace a copy with per-field record decoding.
- A released slot is reused from the next sync point on (it waits for its inactive values), so a frame that releases and spawns in one sync point may grow the pool once; the pooled-churn and no-allocation tests show no growth in steady state.

### S4 — the cell math is Slang

- se-schema adds per spatial domain `d` the component `SpatialCell_<d> { cell: U64 }` to the domain's patterns (`expand_spatial`); se-slang generates per domain the job `spatial.<d>.cells` (phase `spatial`, outside the pipeline like `sync`): `cell = region_cell<N, Domain_<d>>(key)`, the generic row-major cell index in fabric.slang.
- The runtime runs a domain's cell job right before an index build that will rebuild or update it (`Executor::index_needs_cells`, `cell_job_domain`; `Executor::run` does the same for single jobs); the Rust gather and the in-place update read the cells instead of computing them. Sorting, scattering and the snapshot copy stay Rust (memory movement). Schemas built without se-schema (no cell column) keep the Rust computation (`key_cell`).
- A/B against HEAD, `boids_bench` (three interleaved runs): 1 thread 22.8–24.0 ms (HEAD 23.8–24.1), 32 threads 2.76–3.14 ms (HEAD 2.90–3.26); the Rust gather fell from 1.6–1.7 ms to 0.46–0.49 ms. Frozen flock (in-place updates): 1 thread 33.0 ms (HEAD 33.5–33.6), index update 0.58–0.65 ms (HEAD 1.10–1.12). The boids suite stays bit-exact.

### Deviations kept

- B1: regions bind their own snapshot buffers (host memory built per phase, not fabric blocks).
- P4: `spawn_template` stays one record applied from the fabric's template blob (see P4).
- K4: prefab part offsets do not follow the root's rotation; UI screens keep their own config role.
- P1: the clock arithmetic stays in the runtime (it fills `Frame` before the first phase).
