# 10 — Gameplay foundations

Status: **G0–G7 implemented** (2026-11-29). The design below is kept as written; §12 records what was built where it differs (tuning as asset blobs, string references in templates, attribute forms for relations, pools through an `Inactive` tag) and what is deferred. §10 lists the milestones, §11 the open questions.

## 1. Principles

- **Gameplay reads data, not devices.** A job never asks a keyboard or a socket. Each player's intent for the frame is a component, `PlayerInput`; local devices, an AI job or (later) the network write it. The jobs that fly a ship are the same in all three cases.
- **Values live in config, not in code.** Speeds, radii, colors and spawn rates are named values in RON, hot-reloadable. A job reads them by name; Rust and Slang no longer duplicate constants.
- **A spawn is one record.** Spawning from a job names a template; the engine writes its values. Overrides are per field. No hand-counted record budgets.
- **Churn must not cost the world.** Today any spawn or despawn of any pattern invalidates every job's segments and Lookup bindings and forces a full GPU mirror upload (§2). High-churn patterns (bullets, sparks) reuse instances instead; long-lived ones keep real spawns.
- **The frame stays allocation-free** (04 §4.3), including spawns, despawns and input.
- **Determinism (D7) holds per input sequence**: the same `PlayerInput` stream gives the same game. That is what online play and replays build on.

## 2. Starting point (what the code does today)

| Area | Today | Consequence |
|---|---|---|
| Spawn / despawn | `Fabric::spawn` / `despawn` bump `CORE_GENERATION` and `CORE_PATTERN`, which every job depends on (`se-exec` lib.rs `epoch_of(deps)`) | one bullet spawned rebuilds every job's segments next frame (a walk over all id pages each) |
| GPU mirror | full sync when a mirrored component's stream epoch or `host_epoch` changes (`mirror.rs`) | every frame with a spawn uploads the whole arena |
| Host writes | only `Runtime::fabric_mut()`, which bumps `host_epoch` | full spatial rebuild, recoloring and a full mirror sync; unusable per frame |
| Uniforms | per job (`set_uniform(job, name, v)`), ≤ 2048 B per entry, one struct level | the same value set on every job by hand (geowars sets `target` twice) |
| Spawn from jobs | `WorldCommands.spawn` + one `add_value` record per component | 5–6 records per spark; `[PerSlot(400)]` counted by hand |
| Config roles | `engine.ron`, `pipeline.ron`, `schema/`, `patterns/` | `jobs/*.ron` and `startup/*.ron` are specified (05 §6, §8) but not loaded |
| Input | none; the window (`se-render::win32`) handles close and resize only | games cannot be played |
| Id reuse | `Lowest` only | — |
| Frame allocations | `gather_world` allocates a `Vec` per call when jobs spawn; `set_uniform` formats a string | spawning breaks the no-alloc rule |

## 3. Players and input

### 3.1 Player slots and sources

A **player** is an instance of the engine pattern `player` (gameplay module, §9), a Player-scope singleton (§7), with:

| Component | Fields | Written by |
|---|---|---|
| `Player` | `slot: U32` (0..MAX_PLAYERS), `source: U32` (`NONE`, `LOCAL`, `AI`, `REMOTE`), `scheme: U32`, `device: U32` | the host's player manager |
| `PlayerInput` | one field per action (§3.3), plus `frame: U32` (the frame the input belongs to) | the source: host (local), an AI job, the network (later) |

The player outlives what it controls: a ship that dies and respawns is possessed by the same player (§7.1). Controlled instances carry `Controlled { player: InstanceRef }`; a control job reads its player's input with `Lookup<PlayerInput>` (input is written before the phase that reads it, so the read is race-free by the existing rule).

**Sources are interchangeable.** `source` only tells the host who fills `PlayerInput`:

- `LOCAL`: the host writes it each frame from mapped devices (§3.2), through the cheap host-write path (§6.1), before `run_frame`.
- `AI`: the host does not touch it; a project job with `[With("AiPilot")]` writes it in an early phase. The geowars autopilot becomes such a job: it no longer moves the ship, it presses the ship's buttons.
- `REMOTE` (later, §3.5): written from received packets, same path as `LOCAL`.

### 3.2 Modes

`players.ron` (or `PlayerManager::set_mode` at run time):

| Mode | Slots | Device assignment |
|---|---|---|
| `Single` | 1 | every local device drives slot 0; the last device used picks the aim style (mouse vs stick) |
| `LocalMulti(max: n)` | up to 4 | **join-in**: a button on an unassigned device (Start / A / Enter) claims the next free slot and spawns its player from a template; holding Back leaves. Fixed assignments can be listed in config instead |
| `Online` | (later) | local slots as above plus `REMOTE` slots; §3.5 |

A slot without a human can be given to the AI (`fill_with_ai: true`), which is how the demo keeps playing itself until someone joins.

### 3.3 Actions and mapping (`input/*.ron`)

```ron
Input(
    actions: {
        "move": Axis2,           // F32x2 in [-1, 1]
        "aim": Axis2,            // direction; zero when not aiming
        "fire": Button,          // U32: bit 0 held, bit 1 pressed this frame, bit 2 released this frame
        "bomb": Button,
        "pause": Button,
    },
    schemes: {
        "keyboard_mouse": {
            "move": Keys2D(up: W, down: S, left: A, right: D),
            "aim": CursorFrom(anchor: "player"),   // cursor direction from the player's screen position
            "fire": Mouse(Left),
            "bomb": Key(Space),
            "pause": Key(Escape),
        },
        "keyboard_arrows": { "move": Keys2D(up: Up, down: Down, left: Left, right: Right), "fire": Key(RControl) },
        "gamepad": {
            "move": Stick(Left, deadzone: 0.2),
            "aim": Stick(Right, deadzone: 0.25),
            "fire": Trigger(Right, threshold: 0.3),
            "bomb": Pad(LB),
            "pause": Pad(Start),
        },
    },
)
```

- The loader generates the `PlayerInput` component from `actions` (`Button` → `U32`, `Axis1` → `F32`, `Axis2` → `F32x2`), so jobs read `[Field("PlayerInput.move")] float2 move`. Changing actions is a schema change (reload with migration, 01 §8).
- Bindings combine: an action bound twice takes the larger magnitude (keyboard and pad both driving `move` in `Single` mode).
- `CursorFrom(anchor)` needs the anchor's screen position: the host gives the player manager a projection (`Camera` → `view_projection`, already public) and the anchor's world position each frame. Games that aim in screen space use `Cursor` (NDC) instead.
- Rebinding at run time: `PlayerManager::bind(slot, action, binding)`; saving bindings is the game's concern.

### 3.4 Devices (`se-input`)

| Device | Source | Notes |
|---|---|---|
| Keyboard | `WM_KEYDOWN/UP`, `WM_SYSKEYDOWN/UP` (virtual keys) | state cleared on `WM_KILLFOCUS` so keys do not stick |
| Mouse | `WM_MOUSEMOVE`, buttons, `WM_MOUSEWHEEL` | client coordinates → NDC with the client size |
| Gamepads | XInput 1.4, loaded at run time (`xinput1_4.dll`, fallback `xinput9_1_0.dll`), 4 pads | polled once per frame; connect/disconnect detected; no allocation |

The window (`se-render::win32`) collects keyboard and mouse messages into a fixed ring of raw events; `se-input` drains it once per frame (`Devices::update(&window)`), polls XInput, edge-detects buttons and produces one `PlayerInput` value per slot. `se-input` depends on `se-fabric` and `se-exec` (for the write), not on `se-render`: the window hands over a plain `&[RawEvent]`.

### 3.5 Online play (later)

Reserved now so nothing has to change: `PlayerInput.frame` stamps each value; `REMOTE` slots are written by a network layer through the same host-write path; with D7 determinism, lockstep or rollback can be built on recorded input sequences. Not part of G0–G7.

## 4. Balancing values

Two kinds, both in `tuning/*.ron`, hot-reloadable without a schema change:

### 4.1 Shared values (tunables)

```ron
Tuning({
    "ship":   (values: { "speed": 13.0, "fire_interval": 0.085, "bullet_speed": 42.0 }),
    "arena":  (values: { "half": (32.0, 18.0) }),
    "waves":  (values: { "rate_start": 2.5, "rate_growth": 0.15, "rate_max": 14.0 }),
})
```

- A job binds a group by parameter: `[Tuning("ship")] ShipTuning ship` → `ship.speed`. The loader generates `struct ShipTuning` (types from the values: number → F32, integer with `u` suffix → U32, tuples → F32xN).
- **Binding is a uniform fan-out**: at load and on every change the glue writes the group into the uniform block of every job that binds it (existing `set_uniform` path, zero per-frame cost). This is the "global uniform" that §2 misses, without a new GPU or dispatch mechanism.
- The host reads and overrides at run time: `rt.tuning().get::<f32>("ship.speed")`, `set("ship.speed", 14.0)` (fans out at once). Overrides are not written back to RON.
- A file change re-reads the group and fans it out; jobs are not rebuilt.

### 4.2 Per-kind tables

```ron
Tuning({
    "enemy": (
        rows: {
            "seeker":   { "speed": 7.5, "radius": 0.7, "points": 50u,  "color": (0.25, 0.6, 1.0, 1.0) },
            "wanderer": { "speed": 4.5, "radius": 0.8, "points": 25u,  "color": (0.85, 0.35, 1.0, 1.0) },
        },
    ),
})
```

- Generates `struct EnemyRow`, constants `ENEMY_seeker = 0`, … and a table parameter `[Tuning("enemy")] EnemyTable kinds` → `kinds.rows[ENEMY_seeker].speed`. An instance stores the row index (`Enemy.kind`) and reads shared values through it: changing a speed in RON changes every live seeker.
- Tables bound as uniforms are limited by the 2 KB entry block (about 60 rows of 8 floats). Larger tables are stored as an **asset blob** (A0, 09 §4.4) and read through `Asset<T>`; same RON, the loader picks the storage by size. (`Runtime::set_asset` must stop forcing a full mirror sync for this, §6.1.)

### 4.3 Templates (initial values)

```ron
Templates({
    "seeker": (
        pattern: "enemy",
        values: {
            "Enemy.kind": Row("enemy.seeker"),
            "Enemy.speed": Tuning("enemy.seeker.speed"),     // copied at spawn (instance may change it)
            "Body.radius": Tuning("enemy.seeker.radius"),
            "Renderable.mesh": Asset("mesh.seeker"),
            "Renderable.color": Tuning("enemy.seeker.color"),
        },
    ),
    "spark": (pattern: "particle", values: { "Life.t": 0.9, "Renderable.mesh": Asset("mesh.cube") }, lifetime: 0.9),
})
```

- A template is a pattern plus field values; unlisted fields keep the schema default. Values are literals or references (`Tuning(..)`, `Row(..)`, `Asset(..)` by name), resolved at load and on tuning changes.
- Templates are the **unit of balancing for initial values**; per-kind tables are the unit for **shared** values. A field can be either: copy it (template) if instances change it, reference it (table row) if they do not.
- Named assets: `store_meshes` gains names (`Asset("mesh.seeker")`), so Slang and Rust stop agreeing on mesh ids by hand.

## 5. Spawning and despawning

### 5.1 From jobs

```slang
uint64_t h = world.spawn_template(TEMPLATE_spark);          // one record
world.set(h, FIELD_Transform_pos, pos);                     // per-field overrides, one record each
world.set(h, FIELD_Velocity_linear, dir * speed);
world.despawn(other);
```

- New record ops: `SPAWN_TEMPLATE` (template id, no payload) and `SET` (field id, field-sized payload). `FIELD_<Comp>_<field>` and `TEMPLATE_<name>` constants are generated.
- **Budgets are declared in spawns, not records**: `[Spawns(n, overrides: k)]` on a `WorldCommands` parameter means "up to n spawns per slot, each with up to k field overrides" (k defaults to 4); the generator sizes the segment as `n × (1 + k)` records of the largest override field. Counting overrides from the job body is not attempted. `[PerSlot]`/`[RecordWords]` stay for raw use.
- Provisional handles from `spawn_template` work like today's `spawn` (valid for later records of the same slot).

### 5.2 From the host and at startup

- `rt.commands().spawn_template("seeker").set("Transform.pos", p)` queues a spawn with overrides; `rt.commands().spawn_template_n("dot", n, |k, s| s.set(...))` for bulk.
- `startup/*.ron` (05 §8) is loaded: spawn lists by template or pattern with the init generators (`Value`, `RandomBox`, `RandomSphere`, `Grid`), applied once before the first frame. Geowars' walls and 2,405 grid dots move there.

### 5.3 Lifetime

The gameplay module provides `Lifetime { t: F32 }` and a job `lifetime_tick` (last phase by default, configurable) that counts down and despawns at zero. A template's `lifetime: s` adds it. Bullets, sparks and shock waves stop carrying their own timers.

### 5.4 Despawn effects

Out of scope as an engine feature: a job that wants an effect on death records it itself (as `enemy_die` does). Revisit if many projects repeat it (GQ6).

## 6. Instance reuse and preparation

### 6.1 Engine changes underneath (G0)

| Change | Why |
|---|---|
| **Host field writes**: `Runtime::write(id, field, v)` / `write_input(slot, …)` write a value, stamp its page for change tracking and the mirror, and do **not** bump `host_epoch` | per-frame input and tuning without full rebuilds |
| Liveness writes without epoch bumps (§6.2) | pooled reuse must not invalidate every job |
| `gather_world` and `set_uniform` stop allocating per call (scratch buffers, precomputed names) | no-alloc rule with spawns |
| `FixedStep` frame pacer in `se-exec` (accumulate real time, step the simulation at a fixed rate, cap catch-up) | game speed independent of display rate (geowars ran at half speed under Remote Desktop at 32 Hz) |

### 6.2 Pooled patterns

```ron
"bullet": ( components: [...], pool: (prewarm: 2048, grow: 1024, max: 16384) ),
```

- At load the fabric spawns `prewarm` instances **inactive**. A pooled pattern's instances are always structurally present; what changes is a per-id **active** bit.
- **Spawn** (any path: job, host, startup) on a pooled pattern takes a free id from the pattern's free list, writes the template (or schema defaults), bumps the id's generation **in place** (old handles go stale, `CORE_GENERATION`'s stream epoch does not move), and sets the active bit. **Despawn** clears the bit, bumps the generation and returns the id. Both are value writes at the sync point: no block allocation, no `touch_pattern`, no segment rebuild.
- **Who honours the bit**: the active bits live in a core stream (`CORE_ACTIVE`, one bit per id, kept for all patterns; always 1 outside pools).
  - Dispatch: pages of pooled patterns are never `Direct`; their `Masked` mask is the cached presence mask ANDed with the live active words at dispatch (a few `u64` ANDs per page, no rebuild).
  - `Lookup<C>.has` / `get` and `fab_locate` check the bit; `is_alive` checks it.
  - Spatial domains skip inactive instances; activity changes stamp pages, so the incremental index update (M6c) picks them up.
  - The GPU cull checks the bit in the mirror; activity changes upload only the changed pages.
- **Growth**: when the free list is empty, `grow` more instances are spawned structurally at the next sync point (one-time cost, counted in `FrameStats::pool_grown`); the spawn that found the list empty waits for them in the same sync point. At `max`, spawns are dropped and counted (`pool_exhausted`).
- **Reset**: a reused instance gets the full template (or defaults); nothing of its previous life survives except its id.
- Optional components on pooled patterns are allowed but adding/removing them is structural (normal cost).

### 6.3 Real spawns and preparation

Patterns without `pool` keep real spawn and despawn (players, enemies with long lives, scenery). **Preparation** for them: `reserve: n` claims ids and blocks for n instances at load so spawning never grows the arena mid-game; the structural cost per spawn (§2) remains. GQ2 tracks making that cost local to the spawned pattern.

### 6.4 Implemented (G0)

| Piece | Implementation |
|---|---|
| Host writes | `Runtime::write(id, field, v)` / `write_at(id, field, k, v)`: a value write plus `mark_changed` for the instance's page; `host_epoch` does not move. Detectors, the incremental spatial index and the GPU mirror see the write. False if the instance lacks the field (despawned, optional component absent). `fabric_mut` stays for setup and structural host edits |
| Spatial index after host writes | updated in place (M6c) as long as no instance changed cell; a move into another cell rebuilds the domain, as for job writes. `fabric_mut` always forces a full rebuild |
| Allocation-free spawning frames | `gather_world` keeps its spawn table in the executor (was a `Vec` per call) and finds provisional handles by binary search (the table is in record order; the linear search was quadratic in spawns per segment); uncolored jobs keep their per-pass tables in their scratch (`build_segments` allocated two `Vec`s per rebuild, i.e. every frame with structural changes); `set_uniform` builds the `u_<name>` key on the stack |
| Frame pacing | `se_exec::pacing::FixedStep::new(hz)`: `advance(real_dt)` returns the steps to run (at most `max_steps`, default 8; the excess is dropped and reported by `dropped()`), `alpha()` the leftover fraction for interpolation, `dt()` the step. Geowars steps the game at 60 Hz and renders once per display frame; offscreen runs one step per frame and stay bit-identical run to run |
| Tests | `se-exec/tests/noalloc_churn.rs` (300 emitters spawn 1,200 sparks per frame, sparks despawn themselves: 100 frames, 120,000 job spawns, zero allocations; 3 s instead of 9.6 s before the binary search), `host_write.rs` (1,000 frames moving one instance per frame through `write`: index `Updated` with one changed page every frame, the detector sees every write, neighbor counts equal brute force; a cell change and a `fabric_mut` write give `Full`), `pacing.rs` unit tests (600 steps in 10 s at 32–240 Hz, exact multiples, capped stalls) |
| Moved to G1 | `set_asset` without a full mirror sync: only tuning tables stored as assets need it |

## 7. Scopes (singletons)

Some data exists once per scope rather than per entity: the game's state, a team's lives, a player's score, the ship a player flies. Four scopes, one mechanism: **a singleton is an instance of a pattern whose cardinality the engine enforces.** It is stored, snapshotted, migrated and mirrored like any other instance; only its addressing and its write rules are new.

### 7.1 Scope patterns

| Scope | Instances | Created by | Address | Geowars |
|---|---|---|---|---|
| Global | exactly 1 | engine, before the first frame (from its template) | — | `GameState { phase, time, wave, bomb }` |
| Team | one per declared team | engine, before the first frame | team index (config order) | `TeamState { lives, score }` (co-op: one team) |
| Player | one per occupied slot | the player manager, on join; removed on leave | slot | `Player`, `PlayerInput`, `PlayerState { score, multiplier, kills }` |
| Pawn (player-controlled entity) | 0 or 1 per player, of any pattern | the game (spawn, then possess) | slot, through its player | the ship |

```ron
Patterns({
    "game":   (components: ["GameState"], scope: Global, template: "game_start"),
    "team":   (components: ["TeamState"], scope: Team(names: ["players"]), template: "team_start"),
    "player": (components: ["Player", "PlayerInput", "PlayerState"], scope: Player(max: 4)),
    "ship":   (components: ["Transform", "Renderable", "Velocity", "Body", "Controlled"], ...),   // pawns are ordinary patterns
})
```

- Global and team instances exist from load to shutdown: despawn records against them are dropped and counted (`FrameStats::scope_despawn_ignored`). Player instances follow the slots (§3.2).
- **Membership is data**: an entity belongs to a team through `Team { index: U32 }` and to a player through `Controlled { player: InstanceRef }` (pawns) or `Owner { player: InstanceRef }` (what a player's pawn produced, such as bullets, for score attribution). `Player` carries `team: U32` and `pawn: InstanceRef`.
- **The pawn link is two-sided and set in one step** (the 1:1 relation `pawn`, §8.2): `world.possess(player, entity)` (a record) or host `rt.commands().possess(slot, h)` writes `Player.pawn` and the entity's `Controlled.player` at the sync point and clears the previous pawn's link. A despawned pawn leaves a stale handle that `Lookup` reports as absent, so "the pawn died" needs no cleanup job.

### 7.2 Reading from jobs

The engine keeps a handle table per scope (global 1, teams ≤ 8, players ≤ 4 slots, pawns one per slot), refreshed at sync points and bound by value to the jobs that use it, like a `Lookup`:

```slang
void steer(..., Global<GameState> game, Players<PlayerState> players, Pawns pawns, Lookup<Transform> xf)
{
    GameState g = game.get();
    for (uint i = 0u; i < players.count(); ++i)        // occupied slots
    {
        Transform t;
        if (xf.get(pawns.handle(players.slot(i)), t))   // nearest player's ship
            ...
    }
}
```

| Parameter | Methods |
|---|---|
| `Global<C>` | `get()`, `handle()`; field form `[Global("GameState.wave")] uint wave` for one value |
| `Teams<C>` | `count()`, `get(k)`, `handle(k)` |
| `Players<C>` | `count()`, `slot(i)` (the i-th occupied slot), `get(slot)`, `handle(slot)`, `has(slot)` |
| `Pawns` | `handle(slot)` (`INSTANCE_NULL` when none) |

- The access rules are `Lookup`'s: a scoped component read by a job must not be written by any job in the same phase (build error otherwise); reads see the last sync point.
- This replaces host-set uniforms such as geowars' `target` and `alive`: enemies find the nearest pawn themselves, and co-op needs no host code.

### 7.3 Writing

Two ways, both existing machinery:

- **A job on the singleton.** It is a normal instance, so `[With("GameState")]` runs once per frame and `[With("PlayerState")]` once per player. Wave logic, timers and game-over decisions live here and read tuning (§4).
- **Contributions from many entities**: keyed commands to the singleton's handle, consumed by a job on the singleton (`Commands<E>`) in a fixed order (02 §6.2). A dying enemy records `AddScore { player, points }` for the bullet's `Owner.player`; a dying pawn records `LoseLife` keyed to its team. No atomics, no races, deterministic results.
- **Host**: `rt.scopes().global()`, `.team(k)`, `.player(slot)`, `.pawn(slot)` return ids; read with `Fabric::read`, write with host writes (§6.1). The geowars title bar reads the players' scores instead of summing `Kill` commands.

### 7.4 What stays out

- No resources outside the fabric: singletons are instances, so snapshot, reload, migration, the mirror and the debugger see them without extra code.
- Counts stay small by design (≤ 8 teams, ≤ 4 local players; online raises the player count, GQ9); tables are bound by value, not searched.
- No further scope levels (squad, region, …): a project models them with ordinary patterns and references.

## 8. Relations (1:1, 1:n, n:1)

Data that belongs to something else: items in an inventory, the ship a player flies, the player a bullet scores for. The aims: as few lookups as possible, and where a lookup is needed, the glue does it.

### 8.1 Choose the shape by what the item is

| The related thing... | Shape | Lookups per access |
|---|---|---|
| is plain data: a potion ×3, a sword with durability | a **value list** on the owner: `Inventory` stored `LookupN` of `Slot { item: U32 (tuning row), count: U32, durability: F32 }`; shared item values (stack size, weight, mesh) come from a per-kind table (§4.2) | **none**: the owner's job takes `[Span("Inventory.slots")] RWSpan<Slot>`, contiguous |
| has identity or behavior of its own: a ticking bomb, an item that can be dropped, rendered or referenced by others | **child instances** linked by a declared relation (§8.2) | one indexed load through a resolved reference (§8.3) |

Value lists exist today (`LookupN`, list commands `push_value` / `remove_at`, 01 §11); most inventories need nothing more. Moving a value item between owners is a keyed command to the receiver plus a `remove_at` on the giver.

### 8.2 Declared relations

```ron
Schema(
    relations: {
        "inventory": (child: "Item.owner", parent_list: "Inventory.items", on_parent_despawn: Despawn),
        "pawn":      (child: "Controlled.player", parent_one: "Player.pawn", on_parent_despawn: Detach),
        "owner":     (child: "Owner.player"),        // n:1; the parent never iterates, so no back-list
    },
)
```

- A relation names the child's reference field (`InstanceRef`) and optionally the parent side: `parent_list` (a `LookupN` list of `InstanceRef`, for 1:n) or `parent_one` (an `InstanceRef`, for 1:1).
- **The engine keeps both sides consistent.** `world.attach(child, parent, REL_inventory)` / `world.detach(child, REL_inventory)` (records; host: `rt.commands().attach(..)`) update the child's reference and the parent's list or field together at the sync point, in record order. Attaching a child that already has a parent moves it. Fields managed by a relation cannot be written directly (build error), so the two sides never disagree.
- **Despawn policy**: when a parent is despawned its children are despawned (`Despawn`) or detached (`Detach`); a despawned child is removed from its parent's list.
- The pawn link of §7.1 is the 1:1 relation `pawn`; `possess` is `attach` with it.

### 8.3 Automatic lookup in the glue

A job names the relation instead of resolving handles itself:

```slang
// over items: read the owner (child -> parent)
void tick_item(..., Parent<PlayerState, REL_inventory> owner) { PlayerState p; if (owner.get(p)) ... }

// over players: read and write their items (parent -> children)
void use_items(..., Children<Item, REL_inventory> items)
{
    for (uint k = 0u; k < items.count(); ++k) { Item it = items.get(k); ... items.set(k, it); }
}
```

| Parameter | Methods | Access |
|---|---|---|
| `Parent<C, R>` | `has()`, `get(out C)`, `handle()` | read of C (the `Lookup` rule: not written in the same phase) |
| `Children<C, R>` | `count()`, `get(k)`, `set(k, v)`, `handle(k)` | read, or write of C with `set` |
| field forms | `[Parent("inventory", "PlayerState.level")] uint level` | read of one field |

- **Resolved references underneath** (08 §4.3): the relation keeps, per child, the resolved location of its parent, and per parent list entry the location of the child. They are refreshed when the target stream's structure changes (per-stream epochs, 08 §4.4) and by `attach`/`detach`, not per access, so a steady-state access is a bounds check and the loads: no page-table walk.
- **Writes to children need no coloring.** A 1:n relation is exclusive: every child has exactly one parent, so parent slots never touch the same child, and `Children.set` runs in parallel without the graph coloring that general `RWLookup` requires (08 §4.2). The solver counts it as a write of C in the phase (jobs over the children themselves are ordered against it).
- **Child → parent writes stay keyed commands** (§7.3): many children may write one parent.
- **Later: grouped storage.** A child pattern stored grouped by its parent (like `LookupN` ranges) would make a parent's children one contiguous range; `Children` keeps its API (GQ10).

## 9. Where it lives

| Piece | Crate / module |
|---|---|
| Host writes, `FixedStep`, pooled spawn/despawn apply, template store, tuning fan-out, new record ops | `se-exec` (+ `se-fabric` for active bits and in-place generation) |
| `Tuning`, `Templates`, `Startup`, `Input`, `pool`/`reserve` config, `PlayerInput` generation | `se-schema` |
| `spawn_template`, `set`, `FIELD_*`, `TEMPLATE_*`, `[Tuning]`, `[Spawns]` | `se-slang` (`fabric.slang`, codegen) |
| Gameplay module: `Player`, `PlayerInput`, `Controlled`, `Owner`, `Team`, `Lifetime`, `lifetime_tick` (schema + Slang, like `physics/`) | `crates/se-game/gameplay/` (new crate `se-game`, content + host helpers) |
| Scope patterns, handle tables, `Global<C>` / `Teams<C>` / `Players<C>` / `Pawns`, `possess` | `se-schema` (config), `se-exec` (tables, binding), `se-slang` (types, codegen) |
| Relations: config, `attach`/`detach` records, despawn policies, resolved-reference upkeep, `Parent<C,R>` / `Children<C,R>` | `se-schema`, `se-exec`, `se-slang` |
| Devices, mapping, player manager | `se-input` (new crate) |
| Raw keyboard/mouse events from the window | `se-render::win32` (fixed event ring) |

## 10. Milestones

| G | Deliverable | Exit test |
|---|---|---|
| **G0** ✅ | Host field writes, allocation fixes, `FixedStep` | 1,000 frames writing a field per frame from the host: no spatial rebuild; no-alloc test with job spawns passes; geowars at a 32 Hz display runs at game speed — **done** 2026-11-29 (§6.4) |
| **G1** ✅ | Tuning (groups, tables) as asset blobs, `Runtime::update_asset`, named assets, `Game::tuning / set_tuning / reload_tuning` | Editing a speed in `tuning/*.ron` while running changes every live instance without a job rebuild — **done** 2026-11-29 (§12) |
| **G2** ✅ | `Templates`, `spawn_template` / `set` records, `[Spawns]`, `Game::spawn`, `startup/*.ron`, `Lifetime` | A spark costs 1 + overrides records; startup spawns the geowars grid; lifetimes despawn on time — **done** 2026-11-29 (§12) |
| **G3** ✅ | Scopes: `scope:` on patterns, engine-created singletons, `Global<C>` / `Teams<C>` / `Players<C>` / `Pawns`, `possess`, `Game::join / leave` | Score kept in `PlayerState` through keyed `AddScore`; a pawn's despawn reads as absent; despawning a global is ignored and counted — **done** 2026-11-29 (§12) |
| **G4** ✅ | Relations: config, `attach` / `detach`, despawn policies, `[Parent]` / `[Children]` / `RWChildren` | An inventory gives the right counts and sums, parents write their children without coloring, cascading despawn leaves no dangling references — **done** 2026-11-29 (§12; resolved-reference caching deferred, GQ10) |
| **G5** ✅ | Pooled patterns (`Inactive` tag, implicit `Without`, index exclusion, inactive values, in-place generation), `reserve` | 10,000 pooled spawns and releases: no rebuild of unrelated jobs, no structural change of mirrored streams, zero allocations, stale handles detected — **done** 2026-11-29 (§12) |
| **G6** ✅ | `se-input` (keyboard, mouse, XInput), action mapping, `PlayerInput` generation, `PlayerManager` (Single with attract mode, LocalMulti join-in, AI fill and take-over) | Scripted device tests per binding kind; edge bits exact; keyboard and two pads drive three players; a disconnect frees the slot — **done** 2026-11-29 (§12) |
| **G7** ✅ | Geowars on the foundations: players with keyboard+mouse and pads (co-op up to 4, join-in), the autopilot as an AI source, game/team/player state in scopes, bullets owned by their player, tuning and templates for every value, pooled bullets, sparks and shock waves, startup scenery, fixed-step loop | Attract mode when idle; restarts when the shared lives run out; frame cost as before; no Rust/Slang duplicated constants, no host uniforms — **done** 2026-11-29 (§12) |

## 11. Open questions

| Id | Question | Assumption |
|---|---|---|
| GQ1 | Input latency: write `PlayerInput` before `run_frame` from events of the same frame | Yes; one frame of latency at most, no input thread |
| GQ2 | Make real spawns cheap too (only the spawned pattern's jobs rebuild; mirror stamps instead of full syncs) | After G3: measure geowars enemies; may not be needed once churn moves to pools |
| GQ3 | Pooled instance memory: prewarm reserves blocks for `max`? | No: `prewarm` up front, `grow` in chunks, `max` is a cap, not a reservation |
| GQ4 | Tuning precedence when the host overrides and the file changes | The file wins on change (it is the authored value); overrides are debug tools |
| GQ5 | Mouse aim relative to the player needs the camera: engine or game? | Engine provides `CursorFrom(anchor)` with a projection the host passes; the camera stays game code |
| GQ6 | Despawn effects (on-death spawns) as an engine feature | Not yet (§5.4) |
| GQ7 | Text/HUD for score and join prompts | Out of scope here (07 M8b); geowars keeps the window title |
| GQ8 | Gamepad rumble, hot-plug beyond XInput, other platforms | XInput only on Windows in G6; rumble later |
| GQ9 | Scope table sizes for online play (more than 4 players, more teams) | Tables are bound by value up to 8 teams and 4 players now; online raises the player limit and may switch the player table to a `Lookup` over the player pattern |
| GQ10 | Resolved-reference caching for `Parent` / `Children`, then grouped storage of children by parent | Not built in G4 (they use `Lookup`); add when profiling shows the page-table reads matter; the API stays |
| GQ11 | Gather joins (the glue copies parent fields into a per-batch column before dispatch, for vectorized kernels) | Not before measurements; resolved references first |

## 12. Implemented (G1–G7)

Crates: `se-game` (gameplay module, `Game`, `PlayerManager`), `se-input` (devices, action map); changes in `se-schema`, `se-slang`, `se-exec`, `se-fabric`, `se-render` (window input). Tests: `se-game/tests/arena.rs` (G1–G5 on one project), `noalloc_pool.rs`, `players.rs` (G6), `se-input` unit tests; geowars is the G7 proof.

### 12.1 Where the build differs from the design

| Design (§) | Built | Why |
|---|---|---|
| Tuning bound as uniforms through `[Tuning("g")]`, assets above 2 KB (§4.1, §4.2) | Every group is an **asset type** `Tuning_<group>` (blob 0, one element per table row), generated by `se-schema`; jobs take `Asset<Tuning_g>` and call the generated `tuning(a)` / `row(a, k)`; rows are `TUNING_<table>_<row>` constants | one mechanism for any size, no new binding kind; `Runtime::update_asset` rewrites a blob without a host write (jobs rebind, the GPU mirror does not sync fully) |
| `rt.tuning()` host API, file reload by the host driver | `Game::tuning(path)`, `set_tuning(rt, path, v)`, `reload_tuning(rt, dir)` (re-reads `dir/tuning/*.ron`; a changed type is refused) | tuning lives in `se-game`, which `se-exec` does not know |
| Template references `Tuning(..)`, `Row(..)`, `Asset(..)` (§4.3) | strings: `"tuning:group.field"`, `"tuning:table.row.field"`, `"row:table.row"`, `"asset:name"`, `"null"` | RON cannot mix plain numbers and enum variants in one untagged value |
| Input syntax `Key(Space)`, `Stick(Left, deadzone: ..)` (§3.3) | quoted names and named fields: `Key("Space")`, `Keys2D(up: "W", ..)`, `Stick(side: "Left", deadzone: 0.2)`, `Trigger(side: "Right", threshold: 0.3)`, `Pad("A")`, `Mouse("Left")`, `CursorFrom(anchor: "pawn")`, `Any([..])` | RON struct variants cannot mix positional and named fields |
| `players.ron` (§3.2) | `PlayerManager::new(game, rt, Mode::Single / LocalMulti { max }, kbm_scheme, pad_scheme)` with `ai_min` (players the AI keeps while fewer humans play) and `attract_after` (single mode: idle frames before the AI takes over); joins with Enter or Start / A, leaves with Backspace, Back or a pad disconnect; a joining human takes over an AI slot | modes are a host decision; nothing to reload |
| `Parent<C, R>` / `Children<C, R>` by relation (§8.3) | attribute forms naming the field: `[Parent("Item.owner")] Parent<C>`, `[Children("Inventory.items")] Children<C>` / `RWChildren<C>`; discovery adds a hidden field or span plus a hidden `Lookup<C>` / `RWLookup<C>` (no `[Colored]` needed for `RWChildren`) | jobs are discovered before relations are known; the field says everything the glue needs |
| Resolved references per relation, no page-table walk in steady state (§8.3, G4 exit) | **deferred**: `Parent` / `Children` go through `Lookup` (two page-table reads per access) | correctness first; GQ10 / GQ11 track the cached form |
| Pooled instances through a live `CORE_ACTIVE` bit ANDed at dispatch (§6.2) | an optional engine tag **`Inactive`** on pooled patterns. `Game::prepare_jobs` adds `Without("Inactive")` to every job that can run over a pooled pattern; spatial indexes leave tagged instances out (`Executor::exclude_from_indexes`); released instances get the pool's `inactive` values (by default `Renderable.mesh` = none, so the GPU cull skips them). Spawn takes a free id, removes the tag, resets defaults (`Fabric::reset_defaults`), writes the template; despawn adds the tag, writes the inactive values and bumps the generation in place (`Fabric::bump_generation`, no stream epoch moves) | reuses the mask machinery; jobs that touch the pooled pattern rebuild their segments when activity changes, **unrelated jobs do not** (the G5 exit test), the mirror never syncs fully for it |
| Host spawn builder on `rt.commands()` (§5.2) | `Game::spawn(rt, template, n, \|k, o\| o.set(..))` now (a structural host edit), `rt.commands().attach / detach` queued | host spawns are rare; queued spawns cannot return ids |
| `reserve: n` claims blocks at load (§6.3) | spawns and despawns n instances at install: the arena has grown once, later spawns reuse the freed blocks | the same effect without a new fabric call |

### 12.2 Pieces

| Piece | Implementation |
|---|---|
| Config | `se-schema::gameplay`: `Tuning`, `Templates`, `Startup`, `Input` file roles (directories `tuning/`, `templates/`, `startup/`, `input/` in modules and project); patterns gain `scope`, `template`, `pool`, `reserve`; schemas gain `relations`. `Project::expand_gameplay` adds `Tuning_<group>` asset types, `PlayerInput` (fields from the actions, plus `frame`) and the `Inactive` tag. `se_schema::load_game(dir)` returns the compiled schema and `Gameplay` (tuning, templates, startup, input, relations, pools, scopes, reservations, Slang prelude) |
| Generated Slang | `FIELD_<C>_<f>` (all components, `schema.slang`); prelude via `se_slang::build_jobs_with`: `TUNING_*`, `tuning()` / `row()`, `TEMPLATE_*`, `REL_*`, `Pawns`, `possess(world, player, pawn)` |
| Records | `WorldCommands.spawn_template(t)`, `set(h, FIELD_.., v)` (float1–4, uint, int, uint64_t), `attach(child, parent, REL_..)`, `detach(child, REL_..)`; `[Spawns(n, overrides)]` sizes the segment as `n × (1 + overrides)` |
| Runtime | `se_exec::game::GameTables` (templates, pools, relations, protected singletons) installed by `Runtime::set_game`; the sync point applies despawns (protected ones ignored and counted, relations unlinked or cascaded, pooled ones released), spawns (pooled ones acquired, templates applied), adds, sets, links, lists. `FrameStats::{pool_grown, pool_exhausted, scope_despawn_ignored, links}`; `Executor::rebuilds(job)` counts segment rebuilds |
| Scopes | `Game::install` creates the Global and Team singletons from their templates (`Team.index` set) and keeps the tables; `Game::join / leave / player / pawn / global / team`; the tables reach jobs as the hidden `ScopeTable` uniform of each `Global<C>` / `Teams<C>` / `Players<C>` / `Pawns` parameter (`publish_scopes`, on every change) |
| Gameplay module | `se-game/gameplay`: `Player { slot, source, scheme, device, team, pawn }`, `Controlled`, `Owner`, `Team`, `Lifetime`; relation `pawn` (`Controlled.player` ↔ `Player.pawn`, detach); job `lifetime_tick` in phase `lifetime` (`se_game::module_jobs()`) |
| Input | `se-input`: `Devices` (keys, mouse, wheel, focus loss, client size; XInput 1.4 / 9.1.0 loaded at run time, 4 pads; `headless()` for tests), `ActionMap` (bindings resolved once, strongest binding wins, radial dead zones, button edge bits); the window (`se-render::win32`) queues `RawEvent`s, `Window::drain_input` hands them over. `PlayerManager::update` writes local players' `PlayerInput` with `Runtime::write` |
| Bug found on the way | the M6c incremental index update kept the previous build's entry of an id that the next build left out (the reset ran after the id list was cleared); harmless until inactive pool members stayed present but unindexed |

### 12.3 Measured

- `arena.rs`: tuning edits (host and file) change every live instance in the next frame with the same executor; a table edit re-resolves templates; startup builds a 10 × 10 grid; a pooled spark costs two records; 5 frames of 100 units give exactly 5,000 points through keyed `AddScore`; a pawn's despawn clears `Player.pawn`; cascading despawn removes exactly the owned items; under pooled churn (100 spawns and releases a frame) `drift` and `score` never rebuild, `Transform`'s stream epoch and `host_epoch` do not move, stale handles are detected, the index holds active sparks only.
- `noalloc_pool.rs`: 100 frames, 10,000 pooled spawns and releases, zero heap allocations.
- `players.rs`: keyboard + two pads drive three players, a held trigger counts one press, a disconnect frees its slot, the AI fills an empty slot and is taken over by a joining human, single-player attract mode after 5 idle frames.
- Geowars (G7): 0.6–1.0 ms simulation per 60 Hz step with 80+ enemies, 0.25 ms GPU; lives run out and the game restarts; no dropped records; no constants shared between Rust and Slang, no host uniforms.
