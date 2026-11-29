# Slang-Eng — Specification 04: Host (Rust)

Status: **Draft v0.2**

The host is the minimal non-Slang layer. It is written in **Rust**, so that the fabric's memory rules are encoded in types and unsafe code is confined to a small, audited surface.

---

## 1. Responsibilities

1. Reserve the arena and bootstrap the Root Block
2. Load config, compile the schema, generate Slang modules
3. Compile Slang kernels (JIT or AOT) and read reflection
4. Run the glue: plan, scheduler, frame loop
5. Watch files and drive hot reload
6. Provide a platform layer (time, threads, files). Window and input come later, outside v1.

The host contains **no game logic** (D9). Every game rule is a Slang job plus config. There are no Rust-native jobs. If a capability is missing from Slang (file I/O, OS services), the host exposes it as an engine service that jobs reach through events or commands. It is never exposed as a Rust job.

## 2. Crate layout

| Crate | Purpose | Notes |
|---|---|---|
| `se-fabric` | Arena, buddy allocator, blocks, formats, page tables, repatterning engine | `#![no_std]`-compatible core. **No `alloc` crate use** |
| `se-schema` | RON config parse (`ron` + `serde`), schema compile, diff, migration planner, Slang codegen. **Implemented (M1): load + validate + compile** (`crates/se-schema`); **M5a: diff + migration planner** (`plan_migration`) | May allocate (load time only) |
| `se-slang` | FFI to the Slang compiler API: compile, link, specialize, reflect, load entry points | Wraps `slang.h` of our self-built Slang (§8). **Implemented (M2)**: reflection via the C API, `schema.slang` + entry codegen, slang-llvm object compile + DLL link |
| `se-glue` | Queries, segment cache, graph solver, batcher, scheduler, sync points | Steady state alloc-free. Implemented as `crates/se-exec`: segments, batching, binding plans, dispatch (M2); static solver, worker pool, frame loop and sync points (M3) |
| `se-host` | Binary: bootstrap, frame loop, hot-reload watcher, diagnostics | **Implemented (M5a) as a library** (`crates/se-host`): `Engine` (open a project, reload), polling `Watcher`. No binary yet |
| `se-tools` | Snapshot inspector, plan visualizer, benchmarks | |

## 3. Schema compiler and codegen

Pipeline: `config files → parse → validate → resolve (ids, aliases, layout) → schema binary → write into Definition blocks` plus `→ generate schema.slang / views.slang / params.slang / events.slang`.

Validation covers: unknown types, duplicate names, alignment, patterns that reference unknown components, spatial key fields that are not `f32x2/x3`, and id-pool overlaps.

Generated Slang goes into a build directory. It is never edited by hand. Its content hash is part of the kernel cache key.


**Implemented in M1** (`crates/se-schema`):

- `load_project(dir)` reads `engine.ron`, `schema/*.ron` and `patterns/*.ron` (05 §2), merges them in file-name order and reports every problem at once. Each diagnostic carries file, line and column; a duplicate name names both files.
- `compile(&project)` validates and produces the binary schema for `se_fabric::Fabric::create` plus the `ArenaConfig`. Defaults are encoded for every scalar type, including f16 and integer range checks.
- Problems are **errors** when the config is invalid or asks for something the current milestone can't honor: block formats other than `Linear1`, `reuse` other than `Lowest`, shared id pools, `id_page_bits != 8`, the reserved `core.` prefix. They are **warnings** when the config is valid but not yet effective: events, spatial domains, `gpu`, `split: Field`, `adapt`, `decommit`, `large_pages`, AoS layout, per-component block orders. Aliases and migrate rules are accepted silently (used by M5 reload).
- Validation implemented so far: unknown field types, duplicate names (components, fields, events, spatial domains, patterns), default-value shape and range, patterns referencing unknown components, storage overrides for components outside the pattern, spatial keys that are not `F32x2`/`F32x3` component fields, extent sizes.

## 4. Safety model

### 4.1 Safe layer

- `BlockRef`, `StreamId`, `FieldId` and `InstanceId` are newtypes. They never convert to pointers outside `se-fabric`.
- Host-side data access uses **dynamic typed views**. A view is checked against the schema at creation (field id, scalar type, size) and then reads or writes bytes safely. It is used by tools, tests and command application.
- Phase types: `Fabric<Structural>` (sync point) and `Fabric<Stage>` (running jobs). Structural methods exist only on the first. The type system therefore forbids structural changes during a stage on the host side.

### 4.2 Unsafe boundary

All `unsafe` sits in three places, each with documented invariants:

1. **Arena mapping**: reserve, commit, decommit.
2. **Kernel binding**: building parameter blocks with raw column pointers and calling Slang entry points through FFI.
3. **Block-internal raw access** in format implementations.

The proof obligation for (2) is "no two concurrent batches alias a writable column". It is discharged by the glue's validated plan (03-glue §4). The debug sanitizer (01-data-fabric §7) checks it again at runtime.

### 4.3 No-heap guarantee

- `se-fabric` does not link `alloc`.
- In debug builds the host installs a **counting global allocator**. After warm-up the frame loop asserts zero allocations per frame. This is a CI test.
- Load-time and reload-time code (`se-schema`, `se-slang`) may allocate. Its results end up in the fabric.

## 5. Bootstrap sequence

1. Parse the CLI and the engine config (`engine.ron`).
2. Reserve the arena and initialize the Root Block, allocator blocks and core streams.
3. Compile the schema, write the Definition chain and generate Slang modules.
4. Compile kernels (cache keyed by source hash + generated hash + compiler version + target), then reflect.
5. Solve the Static Plan.
6. Spawn the worker pool.
7. Run the startup phase (config-declared init jobs or spawn lists).
8. Enter the frame loop.

Optional: **restore from snapshot** replaces steps 2–3 (and 7) by mapping a fabric image. A schema diff against the current config then runs as a hot reload.

## 6. Hot-reload driver

- A file watcher on config and Slang source directories, debounced (default 100 ms).
- Reload kinds:

| Change | Steps |
|---|---|
| Job params only | Write the new uniform values; no recompile |
| Kernel source | Recompile the affected kernels → reflect → re-solve plan if access changed → swap at frame end |
| Schema (components / patterns) | Diff → migration plan → regenerate Slang → recompile dependants → re-solve → apply migration at sync point → swap |
| Pipeline | Re-solve plan → swap |

- Every reload is transactional. On any error, the running state stays and a diagnostic report goes to the console and the overlay.
- Compilation runs on a background thread, so the frame loop never blocks on the compiler.

**Implemented in M5a** (`crates/se-host`):

- `Engine::open(EngineConfig { project, jobs, out_dir, threads, debounce })` loads and compiles the project, creates the fabric, builds the jobs into `out_dir/gen-0` and starts a `Runtime`.
- **M5c:** config reloads migrate **in place** by default (`EngineConfig::in_place`): load → compile → build → `plan_migration` → `Executor::load` → `prepare_swap` → `Fabric::reload_in_place` → `commit_swap`. Changed arena parameters (`engine.ron` `fabric`) or `in_place: false` use the copying migration instead.
- `Engine::reload()`: load → compile → `plan_migration` → (`Fabric::migrate` when the schema changed) → build jobs into `gen-<n+1>` (a loaded DLL cannot be overwritten on Windows) → `Executor::load` → `Runtime::swap`. Returns a `ReloadReport { kind: Kernels | Config, generation, changes, ms }`; any error returns the diagnostics and leaves generation and state unchanged. Build directories two generations old are removed.
- `Engine::poll_reload()` polls a `Watcher` (mtime and size of every `.ron` / `.slang` file under the project and the job files; changes count once they have been quiet for `debounce`). **M5b: the build runs on a background thread** (config load + compile + Slang build, which need no running state) while frames continue; when it is done, the next `poll_reload` plans the migration against the current data, migrates, loads the kernels and swaps on the caller's thread (`ReloadReport::{build_ms, swap_ms, migration}`). An edit during a build discards it and starts a new one. `Engine::reload()` does both halves synchronously.
- Pipeline-only and job-param-only changes are kernel reloads (the plan is re-solved with the rebuilt jobs). Not yet: selective recompiles (every reload rebuilds all jobs, ~2 s in the background), the overlay.

## 7. Platform

- Windows first (the dev machine), Linux second. No platform-specific code outside `se-host` and the arena mapping.
- Large pages are optional (`fabric.large_pages = true`) for blocks ≥ 2 MiB where the OS allows.

## 8. Toolchain (built from source, D12)

The kernel compiler is built from source, and no prebuilt Slang or LLVM binaries are used. Everything lives under `third_party/` (git-ignored). The scripts and patches are versioned in `tools/`:

| Script | Does | Output |
|---|---|---|
| `tools/msvc-env.ps1` | Loads the MSVC x64 environment and puts the VS-bundled CMake + Ninja first on PATH | — |
| `tools/build-llvm.ps1` | Clones `llvmorg-21.1.2` and builds LLVM + clang with the same options as Slang's `external/build-llvm.sh` (static CRT, X86/ARM/AArch64, no tools/tests) | `third_party/llvm-21.1.2` |
| `tools/build-assimp.ps1` | Clones Assimp `v6.0.6`, builds it static with the DLL C runtime (/MD), importers glTF, FBX, OBJ, Collada, PLY, STL, no exporters, tools or tests; `tools/build-assimp-shim.ps1` (run by `se-import`'s build script) compiles the C shim against it | `third_party/assimp-6.0.6` |
| `tools/build-slang.ps1` | Clones Slang `v2026.8` with submodules, applies `tools/patches/slang-2026.8-*.patch`, builds with `USE_SYSTEM_LLVM`, DXIL/tests/gfx off (no binary downloads) | `third_party/slang-src-2026.8` (incl. `slang-llvm.dll`) |
| `tools/link-kernel-dll.ps1` | Links a slang-llvm kernel object into a DLL exporting all entry points | kernel DLL |

Patches carried:

| Patch | Purpose |
|---|---|
| `slang-2026.8-llvm-scalarize.patch` | Runs LLVM `ScalarizerPass` before the O1–O3 pipeline when `SLANG_LLVM_SCALARIZE=1`, so vector-typed kernel code is vectorized across slots (S4b: 24–32 % → 95–106 % of Rust) |

Build notes: on this machine, LLVM's configure needs `CC=cl`, `CXX=cl` and `-DCMAKE_ASM_COMPILER=cl` (generic ASM detection fails for MSVC). The default Slang install omits `slang-llvm.dll`, so the script copies it.
