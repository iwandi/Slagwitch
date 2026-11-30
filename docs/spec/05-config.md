# Slang-Eng — Specification 05: Configuration

Status: **Draft v0.2** · Format: **RON** (Rusty Object Notation). Decided, see D2 in 06-roadmap.

All engine data definitions come from config. The examples below are normative for structure. Their key names may still change.

---

## 1. Format conventions

- Each file holds **one top-level typed value**: `Engine(…)`, `Schema(…)`, `Patterns(…)`, `Jobs(…)`, `Pipeline(…)` or `Startup(…)`. The top-level type name tells the loader the file's role, so a file can't be loaded as the wrong kind.
- Every file starts with `#![enable(implicit_some, unwrap_newtypes)]`. Optional values can then be written bare (`default: 100.0` instead of `Some(100.0)`).
- Closed choices are **enum variants**, not strings. Examples: formats (`Linear1(…)`), scalar types (`F32x3`), policies (`Lowest`). A typo is then a parse error, not a silent fallback.
- **Names** of components, fields, patterns and jobs are strings, because they are user data rather than engine types.
- Field references use `"Component.field"` strings.
- Files are deserialized with `serde` (`ron` 0.12) into `se-schema` types and then merged. `Patterns({...})` keeps its explicit wrapper even with `unwrap_newtypes` enabled (it is read as a one-element tuple struct). Every name is global, and a duplicate name is an error that names both files.

## 2. File set

```
project/
  engine.ron             # Engine(...)    fabric, threads, debug
  schema/*.ron           # Schema(...)    components, commands, spatial domains
  patterns/*.ron         # Patterns(...)  patterns + id pools
  jobs/*.slang           # kernels
  jobs/*.ron             # Jobs(...)      optional job manifests (overrides)
  pipeline.ron           # Pipeline(...)  phases, ordering, sync policy
  startup/*.ron          # Startup(...)   initial spawns
  meshes/*.ron           # Meshes({...})  generated meshes (spec 11 §3.1)
  fonts/*.ron            # Fonts({...})   SDF fonts (spec 11 §5.2)
  icons/*.ron            # Icons({...})   SDF icon sets from SVG path data (spec 11 §5.2)
  ui/*.ron               # Ui(screens: {...}, strings: {...})   UI screens (spec 11 §6.5)
  maps/*.ron             # Maps({...})    ASCII grid maps (spec 13 §2)
```

## 3. `engine.ron`

```ron
#![enable(implicit_some, unwrap_newtypes)]
Engine(
    modules: ["../engine/physics"], // engine content merged into the project: schema/ and patterns/ (P1, 08)
    fabric: (
        arena_reserve: "16GiB",
        min_order: 12,              // 4 KiB
        max_order: 22,              // 4 MiB
        id_page_bits: 8,            // 256 ids per page
        decommit: Lazy,             // Lazy | Eager | Never
        large_pages: false,
        repattern_budget_us: 500,
    ),
    threads: (
        reserve: 1,                 // cores left to the OS / main
        pin: true,
    ),
    slang: (
        dev_backend: Jit,           // Jit (slang-llvm) | Aot
        ship_backend: Aot,
    ),
    debug: (
        sanitizer: true,
        bounds_checks: true,
        count_allocations: true,
        nan_check: false,
    ),
)
```

## 4. Schema: components, commands, domains

```ron
#![enable(implicit_some, unwrap_newtypes)]
Schema(
    components: {
        "Transform": (
            fields: [
                (name: "pos", ty: F32x3),
                (name: "rot", ty: F32x4, default: [0.0, 0.0, 0.0, 1.0]),
            ],
            aliases: ["Xform"],     // earlier names, used for reload diffs
        ),
        "Velocity": (
            fields: [ (name: "linear", ty: F32x3) ],
        ),
        "Health": (
            fields: [
                (name: "hp",  ty: F32, default: 100.0),
                (name: "max", ty: F32, default: 100.0, migrate: Cast),   // reload rule
            ],
        ),
        "Alive": (fields: []),      // tag component
        "Frozen": (fields: []),
        "Buff": (
            fields: [
                (name: "kind",  ty: U16),
                (name: "ticks", ty: U16),
                (name: "value", ty: F32),
            ],
        ),
        "Inventory": (
            fields: [ (name: "item", ty: U32), (name: "qty", ty: U16) ],
            split: Field,           // Component (default) | Field — see 01 §8.3
        ),
        "UiRect": (                 // key field of the "ui" spatial domain below
            fields: [ (name: "origin", ty: F32x2), (name: "size", ty: F32x2) ],
        ),
    },

    commands: {                     // typed command buffers (M4d; `events` is accepted too)
        "Damage": (
            fields: [
                (name: "target", ty: InstanceRef),
                (name: "amount", ty: F32),
            ],
            key: "target",          // optional InstanceRef field: routes to the target's Commands<Damage> job
            lifetime: 1,            // frames (only 1 is implemented)
        ),
    },

    spatial: {
        "world": (
            dims: 3,
            bounds: (min: (-4096.0, -512.0, -4096.0), max: (4096.0, 512.0, 4096.0)),
            cell_size: 16,          // finest cell, power of two
            key: "Transform.pos",
            split_at: 1024,         // slots per cell before split
            merge_threshold: 0.25,
        ),
        "ui": (
            dims: 2,
            bounds: (min: (0.0, 0.0), max: (4096.0, 4096.0)),
            cell_size: 32,
            key: "UiRect.origin",
            split_at: 256,
            merge_threshold: 0.25,
        ),
    },

    assets: {                       // asset types (A0, 09 §4.4): host-uploaded blobs, read through Asset<T>
        "Curve": ( fields: [ (name: "t", ty: F32), (name: "v", ty: F32) ] ),
    },

    animation: {                    // animation channels (A1, 09 §4.1)
        "Transform.pos": (interp: Linear),
        "Transform.rot": (interp: Rotation),            // F32x4 quaternions
        "Door.open":     (interp: Linear, events: true), // keys with an event id record AnimEvent
        "Sprite.frame":  (interp: Step, phase: "animate"), // phase of the track samplers (default)
    },
)
```

**Assets and channels (A0/A1):** `assets` declares struct types that are never stored in patterns; the host uploads blobs of them (`Executor::add_asset`) and jobs read them by id. Each `animation` channel `C.f` generates the command `Anim_C_f { target, value, weight, layer, mode }` (keyed by `target`), the asset `AnimKey_C_f { t, v, event }` (clip keys), the components `Animator_C_f { clip, time, speed, weight, clock, wrap, next, next_time, fade, fade_t }` (crossfades) and `Track_C_f { target, clip, time, speed, weight, clock, wrap, layer, mode }` for patterns to list, and (if any channel has `events`) the command `AnimEvent { target, event, channel, time }`. `interp`: `Linear` and `Cubic` (Catmull-Rom; F32 scalars, vectors, matrices), `Rotation` (F32x4), `Step` (any type).


**Scalar type variants:** `U8 U16 U32 U64 I8 I16 I32 I64 F16 F32 F64 Bool32`, vectors `F32x2 F32x3 F32x4` (and the same for the integer types), `F32x3x3 F32x4x4`, `Array(ty, n)` and `InstanceRef`. An `InstanceRef` without `default` starts as the null handle (M4b).

**Migrate rules:** `Cast`, `Default`, `Keep` (same bits), `Fn("name")` (a registered conversion kernel).

## 5. Patterns and id pools

```ron
#![enable(implicit_some, unwrap_newtypes)]
Patterns({
    "unit": (
        id_pool: (name: "units", extent_pages: 16, reuse: Lowest),   // Lowest | Fifo | Never
        components: ["Transform", "Velocity", "Health", "Alive", "Buff", "Inventory"],
        default: Linear1(block_order: 16, layout: SoA),
        storage: {
            "Buff":      LookupN(),
            "Inventory": LinearN(repeat: 8, counted: true),
        },
        adapt: (                    // occupancy-driven repatterning
            to_lookup_below: 0.20,  // live/capacity
            to_linear_above: 0.70,  // key-range density in lookup blocks
            hold_frames: 120,
        ),
    ),
    "boid": (
        id_pool: (name: "boids"),
        components: ["Transform", "Velocity", "Alive"],
        default: Spatial(domain: "world", group: ["Transform", "Velocity"]),
    ),
})
```

**Format variants:**

| Variant | Parameters |
|---|---|
| `Linear1(block_order, layout)` | — |
| `LinearN(repeat, counted, block_order, layout)` | `repeat`: N copies of the component per instance |
| `Lookup1(block_order)` | — |
| `LookupN(block_order)` | — |
| `Spatial(domain, group, block_order)` | `group`: components stored together in the cell block |

Parameters that are left out take engine defaults. `layout` is `SoA` (default) or `AoS`.

**Optional components** (M4a) are listed apart from the required ones. Instances start without them; jobs and host code add or remove them at sync points. `storage` overrides apply to them as well:

```ron
"unit": (
    components: ["Transform", "Velocity", "Health", "Alive"],
    optional: ["OnFire", "Stunned"],
    storage: { "Health": Lookup1(), "OnFire": Lookup1() },
),
```

## 6. Job manifests

Slang attributes are the primary source (D4). A manifest overrides or adds to them: tuning, ordering across files, and parameters.

```ron
#![enable(implicit_some, unwrap_newtypes)]
Jobs({
    "integrate": (
        source: "jobs/integrate.slang",
        entry: "integrate",
        phase: "simulate",
        after: ["apply_forces"],
        query: (with: ["Alive"], without: ["Frozen"]),
        batch_bytes: 32768,
        params: {                   // generated into params.slang, hot-tunable
            "drag": (ty: F32, value: 0.02),
        },
    ),
})
```

## 7. Pipeline

```ron
#![enable(implicit_some, unwrap_newtypes)]
Pipeline(
    phases: ["input", "simulate", "resolve", "late"],
    repeat: { "resolve": 4 },      // substeps: the phase's levels run 4 times, Frame.step / Frame.steps (P0, 08 §4.1)
    ambiguity: Error,               // Error | Warn | DeclarationOrder
    dependency_granularity: Job,    // Job | Block
    write_granularity: Field,       // Field (default) | Component
    deterministic: true,            // same-machine determinism (D7)
    sync: (
        force_after: ["resolve"],   // extra explicit sync points
    ),
)
```

## 8. Startup data

```ron
#![enable(implicit_some, unwrap_newtypes)]
Startup(
    spawn: [
        (
            pattern: "unit",
            count: 100000,
            init: {
                "Transform.pos": RandomBox(min: (-1000.0, 0.0, -1000.0), max: (1000.0, 0.0, 1000.0)),
            },
        ),
    ],
)
```

Init generators: `Value(v)`, `RandomBox(min, max)`, `RandomSphere(center, radius)`, `Grid(origin, spacing, dims)`. They are seeded from the deterministic frame seed.

## 9. Implementation status (M1–M4a)

`crates/se-schema` loads `engine.ron`, `schema/*.ron` and `patterns/*.ron` exactly as shown above. The examples in §3–§5 are its test data and parse unchanged. What compiles into a running fabric today:

| Feature | M1 |
|---|---|
| Components, all field types, defaults, aliases, migrate rules | ✅ (aliases and `migrate: Cast/Default/Keep` drive reload migrations since M5a; `Fn` is an error) |
| `Linear1` patterns, id pools with `Lowest` reuse, `extent_pages`, pattern `block_order` | ✅ |
| `engine.ron` fabric section (`arena_reserve`, `min_order`, `max_order`) | ✅ |
| `Lookup1` storage as pattern `default` or per-component override; `optional: [...]` components | ✅ (M4a; `Lookup1(block_order)` is ignored with a warning, LK1 blocks size themselves) |
| `LinearN(repeat, counted)` per-component storage | ✅ (M4e; `repeat` 1..=4096, counted ≤ 255; its `block_order`/`layout` warn; not as pattern `default`) |
| `LookupN()` per-component storage | ✅ (M4f; `block_order` warns: LKN blocks size themselves; not as pattern `default`) |
| `Spatial(domain, group)` as pattern `default` | ✅ (M6a: the pattern is indexed in the domain, its components are Linear1; group components must be required and Linear1; `block_order` warns) |
| `commands` (alias `events`) with optional `key` | ✅ (M4c/M4d; `lifetime` other than 1 warns) |
| Spatial domains | ✅ (M6a: `cell_size` must be a power of two; `split_at` and `merge_threshold` are reserved: they size storage cells, which the index design does not have, 01 §5.5) |
| `adapt`, `gpu`, `split: Field`, AoS, `decommit`, `large_pages` | parsed and validated, warning (no effect yet) |
| `pipeline.ron`: `phases`, `ambiguity`, `write_granularity`, `sync.force_after` (validated) | ✅ (M3; sync points follow every phase anyway) |
| `pipeline.ron`: `dependency_granularity: Block` | warning, `Job` used |
| `pipeline.ron`: `repeat` | ✅ (P0: repeated phases run their levels n times, one sync point after the last; jobs in them cannot record commands; `Runtime::set_repeat`) |
| `startup/*.ron` | ✅ (G2, spec 10 §5.2: by template or pattern; `Value`, `RandomBox`, `RandomSphere`, `Grid`; vectors as tuples) |
| `tuning/*.ron`, `templates/*.ron`, `input/*.ron`; patterns `scope`, `template`, `pool`, `reserve`; schema `relations` | ✅ (G1–G6, spec 10 §12) |
| `meshes/*.ron`, `fonts/*.ron`, `icons/*.ron`, `ui/*.ron` | ✅ (U0–U6, spec 11 §12; read by se-render and se-ui) |
| `jobs/*.ron` | not loaded yet |
