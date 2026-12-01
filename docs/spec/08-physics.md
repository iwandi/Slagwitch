# Slang-Eng — Specification 08: Physics

Status: **Draft v0.1** · 2026-11-29

Physics is **engine content, not a dependency**: rigid bodies, collision and constraints are Slang jobs over fabric data, scheduled by the glue like any other job. No physics library is linked. Existing engines are **references for algorithms and data layouts**, ported into Slang with their license notices (all MIT or zlib).

---

## 1. Principles

**F1 — Bodies are component sets.** A rigid body is an instance with `Transform`, `RigidBody` and `Collider` components (the edyn idea). There is no body object outside the fabric. Physics adds no second scene.

**F2 — Box3D's solver architecture, on the fabric.** The model is box3d (Erin Catto): the **Soft Step** solver (soft constraints, substepping, relax iterations), **graph coloring** for lock-free parallel solving, persistent contacts with warm starting, and island-based sleep. It is data-oriented C with ids instead of pointers, so it maps onto the fabric almost one to one (§3).

**F3 — Every stage is a job.** Broadphase, narrowphase, constraint preparation and solver iterations are jobs in pipeline phases. Parallelism comes from the glue's levels, batches and colors, never from threads inside physics code.

**F4 — Deterministic.** Results are bit-identical across thread counts and runs: the glue already guarantees this for jobs, and graph coloring is computed in id order (§4.2).

**F5 — CPU first, GPU-portable.** Jobs are written so the same Slang can later run as GPU jobs (07 §5): no recursion, bounded loops, data in fabric columns. Bullet3's OpenCL pipeline is the reference for the GPU path (§7).

## 2. References

| Engine | License | What we take |
|---|---|---|
| **box3d** (`L:\github\Physics\box3d`) | MIT | Solver pipeline (`solver.c`: stages prepare → substeps of integrate velocities, warm start, solve, integrate positions, relax → restitution, store impulses), soft constraints (`contact_solver.c`, `solver.h`), graph coloring with static-priority colors and an overflow color (`constraint_graph.c`, 24 colors), solver sets for locality and sleep (`solver_set.c`), islands (`island.c`), convex manifolds (`convex_manifold.c`), joints, character mover |
| **Box2D v3** | MIT | The same design in 2D: cross-check for the solver and coloring |
| **Jolt** | MIT | GJK / EPA (`GJKClosestPoint`, `EPAPenetrationDepth`), face clipping for manifolds, CCD by linear casts, broadphase layers (static vs dynamic), large-island splitting, character controller |
| **Bullet3 OpenCL** | zlib | GPU path: grid broadphase, cell-split contact batching (`b3Solver`), GPU narrowphase (SAT, contact reduction), Jacobi fallback |
| **edyn** | MIT | ECS composition (bodies defined by components, amorphous bodies without shapes), material mixing tables, networking ideas (later) |
| **box2d-lite** | MIT | Minimal sequential-impulse reference for first validation |

## 3. Data model

### 3.1 Components (convention, like the render components of 07 §6.1)

| Component | Fields | Notes |
|---|---|---|
| `Transform` | `pos F32x3`, `rot F32x4`, `scale F32x3` | Shared with rendering (`gpu: Mirror`) |
| `RigidBody` | `linvel F32x3`, `angvel F32x3`, `inv_mass F32`, `inv_inertia F32x3` (local, diagonal) | Dynamic bodies only; static bodies lack it |
| `Collider` | `shape U32` (sphere, capsule, box, hull, mesh), `half F32x3` / `radius F32`, `friction F32`, `restitution F32`, `filter U32` | Bodies without a collider are amorphous (edyn) |
| `Contact` | `a InstanceRef`, `b InstanceRef`, `normal F32x3`, `friction F32`, `restitution F32`, `ra U32x3`, `rb U32x3` (resolved references, §4.3) | One instance per touching shape pair |
| `ContactPoint` | LinearN(4): `anchor_a F32x3`, `anchor_b F32x3`, `separation F32`, `normal_impulse F32`, `tangent_impulse F32x2`, `feature U32` | Persistent for warm starting (feature ids match points across steps) |
| `Joint` | `a`, `b` InstanceRef, frames, limits, motor | One pattern per joint kind |
| `Sleeping` | tag | Sleeping bodies leave the solver's queries (§5.4) |

### 3.2 Patterns and box3d's solver sets

box3d keeps bodies in **solver sets** (static, awake, one per sleeping island) for memory locality. The fabric's **patterns** do exactly this:

| box3d | Fabric |
|---|---|
| Static set | Pattern `static_body` (Transform, Collider) |
| Awake set | Pattern `body` (Transform, RigidBody, Collider) |
| Sleeping island sets | `Sleeping` tag; repatterning moves the data (01 §8) |
| Body id / generation | Instance handle |
| `b3BodyState` arrays indexed by awake index | RigidBody columns; constraints reach them through resolved references (§4.3) |
| Contact begin/end events | `CommandBuffer<ContactBegin>` etc. (02 §6.2) and `[Changed]` detectors |

## 4. Engine features physics needs (P0)

### 4.1 Repeated phases (substeps)

A phase may repeat (pipeline.ron, 05 §7):

```ron
Pipeline(phases: ["broad", "narrow", "prepare", "substep", "finish"], repeat: { "substep": 4 })
```

Its levels run `n` times; the sync point follows the last iteration only. `Frame.step` / `Frame.steps` tell jobs the iteration (a substep's time step is `frame.dt / frame.steps`). `Runtime::set_repeat` changes the count at runtime. Jobs in a repeated phase may not record commands (`CommandBuffer`, `WorldCommands`): their records would be overwritten by the next iteration (solve-time error).

### 4.2 Colored constraint jobs and `RWLookup<C>`

Jobs write only their own slots (02 §1.2). A constraint solver must write both bodies it connects. Graph coloring makes this safe: within one color, no two constraints share a dynamic body.

```slang
[Job("solve_contacts")]
[Phase("substep")]
[Colored("Contact.a,Contact.b")]
void solve([Component("Contact")] inout Contact c, RWLookup<RigidBody> bodies, Frame frame) { ... }
```

- `[Colored("C.f,...")]` names `InstanceRef` fields of the job's instances. The glue assigns colors greedily in id order (deterministic): a handle counts if its target is alive and has every component the job writes through `RWLookup` (static bodies do not, so they never limit coloring, like box3d's static colors). At most 24 colors; instances that do not fit go to an **overflow color** run as one sequential batch.
- The job runs once per color, with a barrier between colors; batches of one color run in parallel.
- `RWLookup<C>`: `has`, `get`, `set` by handle. Only legal in colored jobs; C must have only 32/64-bit fields (concurrent stores never share a word); the job may not bind C otherwise. The solver treats it as a write of every field of C.
- Colors are rebuilt when the structure changes (or after host writes). The colored fields may not be written by jobs (solve-time error): they change only through structural commands or the host.

### 4.3 Resolved references

A handle lookup walks two page tables. Constraint solving touches each body many times per step, so the prepare stage resolves handles once:

```slang
uint3 r = bodies.resolve(c.a);      // block word, slot, structural epoch
RigidBody v; bodies.get_at(r, v);   // one bounds check and the loads
bodies.set_at(r, v);
```

A reference is valid until the next structural change (sync point with structural commands); `get_at` / `set_at` check its epoch and fail on stale references. Available on `Lookup<C>` (`get_at`) and `RWLookup<C>`.

### 4.4 Per-stream structure for the GPU mirror

Contacts are created and destroyed every step. The render mirror (07 §11) must not treat that as a structural change of the scene: the fabric keeps a **structural epoch per stream**, bumped by any change of the stream's blocks or members, and the mirror syncs fully only when a mirrored stream's epoch (or the arena size) changes.

### 4.5 P1 engine additions

- **Spawn from jobs**: `WorldCommands.spawn(PATTERN_x)` returns a provisional handle that later records of the same slot can name (`add_value`, `push_value`); the gather renumbers them, the sync point spawns first (grouped by pattern) and resolves them. `PATTERN_<name>` constants in `schema.slang`. `add_value` on a component the new instance already has only sets the value.
- `[RecordWords(w)]` on `WorldCommands`: payload words per record (default: the largest component of the schema, which made segments of jobs spawning small components needlessly large).
- `Lookup<C>.handle_of(id)`: the handle of a Region neighbor.
- Resolved references carry the **target stream's** structural epoch, not the whole fabric's: references to bodies survive contact spawns and despawns.
- Array fields (`Array(F32, 12)`) as job columns (`float[12]`).
- `modules: [...]` in `engine.ron`: engine content (the physics module) merged into a project.
- Existing pairs: each body owns a LookupN list `Contacts { other, contact }`; dead entries are pruned when the owner next receives pairs.

## 5. Step pipeline (target, P1–P2)

| Phase | Jobs | Notes |
|---|---|---|
| `broad` | AABB update; pair finding with `Region_<domain>` box queries over the physics domain (M6 grid) | Large statics (terrain, meshes) in a separate static tree later (Jolt layers) |
| *sync* | Spawn contacts for new pairs, despawn ended ones | Structural commands |
| `narrow` | Manifolds per contact (sphere, capsule, box via SAT + clipping, hulls via GJK/EPA); feature matching keeps impulses | Parallel over contacts |
| `prepare` | Resolve body references, effective masses, softness; integrate external forces | box3d `b3_stagePrepare*` |
| `substep` ×4 | `integrate_velocities` → `warm_start` (colored) → `solve` (colored, with bias) → `integrate_positions` → `relax` (colored, no bias) | box3d defaults: 4 substeps, 1 solve, 1 relax |
| `finish` | Restitution (colored), store impulses, sleep candidates, contact events | |

### 5.4 Sleep

Islands (union of bodies connected by touching contacts and joints) are tracked with a union-find job pass. An island at rest for a time span gets `Sleeping` on all its bodies (one structural change); contact with an awake body or a host write wakes it. Sleeping bodies keep their contacts (box3d keeps them in the sleeping set).

## 6. Milestones

| P | Deliverable | Exit test |
|---|---|---|
| **P0** ✅ | Engine features §4.1–4.4: repeated phases, colored jobs with `RWLookup<C>`, resolved references, per-stream structural epochs | Colored parallel scatter bit-exact vs sequential on 1–32 threads; repeat counts; render mirror ignores unrelated structure — **done** 2026-11-29: `se-exec/tests/colored.rs` (distance links over 2000 masses, 3.5k links, a 61-link hub in the overflow color, links to Mass-less targets, references resolved in a prep phase: bit-exact vs a Rust Gauss-Seidel reference on 1/4/16/32 threads; repeat 4 → 2 via `set_repeat`; build and solve errors), `se-render/tests/mirror.rs` (tracer spawns and despawns keep mirror syncs incremental) |
| P1 ✅ | Spawn from jobs; spheres and boxes; grid broadphase; SAT box-box with clipping; Soft Step contact solver with coloring and substeps | Box pyramid (20 rows) stable; 10k spheres falling into a box, rendered with se-render; deterministic across thread counts — **done** 2026-11-29 (`crates/se-physics`, §8). Warm starting and friction (planned for P2) are already in |
| P2 ✅ | Persistent contacts with warm starting, friction, restitution, sleep via `Sleeping` | Stacks come to rest and sleep; wake on impact — **done** 2026-11-29 (§9) |
| P3 ✅ | Joints (revolute, distance, weld, prismatic), capsules, convex hulls (GJK/EPA), ray and shape casts, character mover, CCD | Ragdoll and vehicle samples — **done** 2026-11-29 in five blocks. **P3a done** 2026-11-29: joints and the ragdoll sample (§10). **P3b done** 2026-11-29: capsules, ray casts, the physics library for game jobs, a static broadphase domain (§11). **P3c done** 2026-11-29: prismatic and wheel joints, the vehicle sample (§12). **P3d done** 2026-11-29: shape casts, continuous collision against statics, the character mover (§13). **P3e done** 2026-11-29: convex hulls (§14) |
| P4 | GPU path: the same Slang jobs as GPU jobs (needs M8 GPU jobs) | 100k bodies on the GPU |

## 7. Risks and open questions

| Id | Question | Assumption |
|---|---|---|
| PQ1 | SIMD width: box3d solves 4/8 contacts at once with hand-written SIMD. Our per-slot code gathers bodies through references and will not auto-vectorize | Scalar first, measure; wide constraint batches later if needed |
| PQ2 | Barrier cost: a step has ~150 color barriers (4 substeps × 3 colored stages × ~12 colors) | **Measured (P1): not the bottleneck**: ~9 µs per level at 16 threads (2k spheres, 108 levels per frame) |
| PQ6 | Constraint memory layout: a contact's solver data was ~23 columns, i.e. ~23 cache lines per solve | **Measured (P1b): not the bottleneck.** Packing it into 5 read-only 64-byte blocks plus a state block, and the body state into one 64-byte block (box3d's `b3BodyState`, no false sharing), changed nothing measurable. The time was in the glue: recoloring per job and per frame, segment rebuilds keyed on the whole fabric's structure, too few batches (§8, P1b). The packed layout stays (fewer bindings, aligned blocks) |
| PQ7 | Per-contact compute: ~60-70 ns per contact and stage on one thread (box3d's SIMD solver is several times faster) | Wide (4/8) constraint batches if physics becomes the bottleneck of a game example |
| PQ3 | Broadphase for mixed sizes: the M6 grid fits similar-sized bodies | **P3b**: two grids (Jolt's layers): dynamic bodies in 2 m cells, statics of any size in 32 m cells; statics emit the static–dynamic pairs. A tree if level geometry needs it |
| PQ4 | Contacts as instances churn the fabric every step | Per-stream epochs (§4.4) keep other consumers unaffected. **Measured (P1)**: a settled 10k-sphere pile changes 0-5 contacts per frame; while pouring, ~500 per frame, absorbed by the sync point |
| PQ5 | GPU solver: graph coloring vs Bullet3's cell batching | Decide in P4 |

## 8. Implemented in P1

**Crate `se-physics`** (2026-11-29): the `physics/` module (`schema/physics.ron`, `patterns/contacts.ron`, `jobs/physics.slang`, ~800 lines of Slang) plus host helpers (`configure`, `Shape`, `BodyDef`, `Fields`). A project adds it with `modules` in `engine.ron`, defines `Transform` / `Renderable`, its body patterns (`Spatial(domain: "physics", group: ["Transform", "Collider"])`, `Contacts` as LookupN) and the pipeline:

```ron
Pipeline(phases: ["broad", "pairs", "narrow", "substep", "finish"], repeat: { "substep": 4 })
```

| Phase | Job | What it does |
|---|---|---|
| broad | `find_pairs` | Region box query per body (own AABB + `min(radius, max_radius)`); the larger body of a pair (then the lower id) records `Pair` keyed to the smaller one; rotated AABBs with a 0.1 m margin |
| pairs | `new_contacts` | Owners (bodies that received pairs) spawn a contact for every pair not in their `Contacts` list and prune entries of dead contacts |
| narrow | `narrow` | New contacts push themselves into their owner's list; contacts whose AABBs separated despawn; manifold (sphere-sphere, box-sphere, box-box SAT with face clipping and edge-edge, ≤ 4 points), warm-start matching by anchor distance, box3d constraint preparation (normal masses, friction center, tangent and twist masses, softness), Body references resolved |
| substep ×4 | `integrate_velocities` → `warm_start`* → `solve`* → `integrate_positions` → `relax`* | box3d's Soft Step substep; * colored jobs writing both bodies through `RWLookup<Body>` |
| finish | `finalize` | Transform from the step's dp / dq, world inverse inertia |

**Tests** (`se-physics/tests/physics.rs`): a sphere comes to rest on the ground; an 8-box tower stands; a 20-row pyramid (210 boxes) stands (no box moves 0.1 m in 4 s); 1000 spheres pile up in a walled box without escaping or sinking; 21 boxes + 60 falling spheres give bit-identical positions on 1, 3, 8 and 16 threads.

**Demo** (`cargo run -p se-physics --release --example physics_demo`): 20-row pyramid + 10k spheres poured into a container, rendered by se-render.

| 10k spheres + 210 boxes, ~26.8k contacts, 9 colors | 1 thread | 16 threads |
|---|---|---|
| Frame (simulation) | 40.6 ms | 12.1 ms |
| broad / pairs / narrow / substeps / finish | 8.6 / 0.7 / 5.6 / 25.6 / 0.2 ms | 2.2 / 0.6 / 0.7 / 8.5 / 0.05 ms |
| 2k spheres (5.6k contacts) | 6.7 ms | 2.2 ms |

**P1b (same day): glue costs.** Tracing levels (`SE_TRACE_LEVELS=1`) showed the colored levels of a frame summing to 3.5 ms of an 8.7 ms substep phase at 16 threads; the rest was between levels. Changes, all in the engine:

- Job segments, Lookup bindings and spatial indexes are cached per **stream epochs** of the components they depend on (`Fabric::epoch_of`), not the whole fabric's structural epoch: contact churn no longer rebuilds body jobs or the physics domain index from scratch.
- **Shared, incremental coloring**: jobs with the same colored instances (warm start, solve, relax) share one coloring; contacts keep their color while their handles are unchanged, removed ones free their bodies, new ones are colored in id order (box3d's persistent graph colors). A full recolor happens when the written components' structure changes or after host writes.
- `[BatchBytes]` on `find_pairs` and `new_contacts` (10 and 1 batches before).

| 10k spheres + 210 boxes, 26.8k contacts | 1 thread | 8 threads | 16 threads |
|---|---|---|---|
| P1 | 40.6 ms | 14.4 ms | 12.1 ms |
| P1b | 38.4 ms | 9.6 ms | **7.2 ms** |
| P1b phases at 16 threads | broad 1.56, pairs 0.17, narrow 0.65, substeps 4.78, finish 0.06 ms | | |

2k spheres (5.6k contacts): 2.0 ms at 16 threads. 32 threads (SMT) is slower than 16, as for boids (M6b).

**How the architecture held up** (the point of P1, see also §9):

- **Fit well**: bodies as component sets; solver sets as patterns; phases and levels as the step's stage graph; repeated phases as substeps; colored jobs as box3d's graph-colored stages (no locks, deterministic for free); keyed commands for pair delivery; structural commands for contact lifetime; the GPU mirror picked the bodies up without any physics code.
- **Engine gaps found and closed in P1**: spawning from jobs, record sizing, handle-of-neighbor, per-stream reference epochs, array columns, `add_value` on present components, project modules.
- **Open**: constraint data layout (PQ6) is the main performance gap to box3d; the broadphase has a serial tail (large statics query wide regions in one slot; command gather) (PQ3); restitution, sleep and joints follow in P2/P3.

## 9. Implemented in P2

**Restitution.** box3d's Poisson kinetic restitution (`restitution`, colored, finish phase, before `finalize`): points that approached faster than 1 m/s (normal velocity sampled in `narrow`, `k4[i].w`) and were compressed (`relax` accumulates the total normal impulse in `state[2]`) get a bounce impulse bounded by `e` times the compression impulse, so restitution never adds energy.

**Sleep** (§5.4, island based, all in jobs):

| Job | Phase | What it does |
|---|---|---|
| `rest_timers` | finish | `Rest.timer`: time the body has been slower than 0.05 m/s at its bounding radius; `Rest.island = min(island + dt, timer)` |
| `propagate` ×8 | islands (repeated) | Colored over touching contacts between awake bodies: both ends take the minimum `island` (Gauss-Seidel over the colors). The value persists across frames, so long chains converge over a few frames |
| `fall_asleep` | sleep | `island ≥ 0.5 s`: velocities zeroed, `Rest.asleep`, tag `Sleeping` (one structural change per body) |
| `narrow` | narrow | A sleeping body is static for its contacts; a body that moved within the last 0.1 s wakes a sleeping body it touches (`remove(Sleeping)`, `add_value(Rest)`); a contact with no awake body keeps its manifold, is flagged and tagged `Dormant` |

Body jobs (`integrate_*`, `finalize`, `find_pairs`) skip `Sleeping` bodies, the solver and island jobs skip `Dormant` contacts (`[Without]`): a sleeping island costs its contacts' narrowphase check only, like box3d's sleeping solver sets, here as tags on patterns. Awake bodies query the grid with `max_radius` and emit pairs with sleeping neighbors of any size, since sleeping bodies do not query. Colorings skip instances excluded by the jobs' `[Without]` filters (engine).

**Tests**: a sphere with restitution 0.8 bounces back to 64 % of its drop height (e = 0: no bounce); an 8-box tower falls asleep within 90 frames, does not move while asleep, wakes when a heavy sphere lands on it and sleeps again with the sphere on top; the 20-row pyramid sleeps; results stay bit-identical on 1–16 threads.

**Demo** (10k spheres + 210 boxes, 16 threads): 7.2 ms per frame while everything moves, **1.7 ms** once the scene sleeps (28k contacts, mostly dormant).

**Open**: wake spreads one contact per frame (an island wakes over as many frames as its depth; box3d wakes the whole island at once); joints and kinematic bodies (P3) will need to join islands.

## 10. Implemented in P3a: joints

A joint is an instance of the module's `joint` pattern: `JointPair { a, b }` (the colored fields), `Joint` (kind, local frames, limits, motor, spring) and `JointSolve` (prepared constraint and accumulated impulses). Ported from box3d's joints:

| Kind | Rows |
|---|---|
| Spherical | point; cone limit (swing axis updated every substep), twist limit |
| Revolute | point; collinearity (2x2); axial spring, motor, angle limits |
| Weld | point; angular (3x3) |
| Distance | min / max length (a rod when equal), spring, motor |

| Job | Phase | |
|---|---|---|
| `joint_prepare` | narrow | frames with world rotation, masses, Body references, axes and effective masses; wakes a sleeping body joined to an awake one; joints between sleeping bodies are inactive |
| `joint_warm_start`, `joint_solve` (biased), `joint_relax` | substep | colored over `JointPair.a/b` with `RWLookup<Body>`, each before its contact stage (box3d solves joints first within a stage) |
| `propagate_joints` | islands | joints join sleep islands |

**Joined bodies do not collide** (box3d's default): `spawn_joints` lists each body in the other's `JointEdges` (LookupN), and `new_contacts` skips joined pairs. `Collider.group` additionally keeps whole groups apart.

**Host side**: `JointDef`, `spawn_joints`, and `ragdoll(origin)`: 10 boxes, cone-limited ball joints at waist, neck, shoulders and hips, limited hinges at elbows and knees.

**Tests** (`se-physics/tests/joints.rs`): a pendulum keeps its 2 m length within 2 cm and swings through; a 10-link chain's anchors stay within 2 cm; a door hinge stays within its +-0.5 rad limit and a motor spins a wheel at 3 rad/s; welded boxes tumble and land as one; a kicked limb stays inside a 0.3 rad cone; six ragdolls fall onto each other, keep their joints within 5 cm and come to rest. The demo drops 40 ragdolls onto the pyramid (`--ragdolls N`, `--look x,y,z,tx,ty,tz`).

**Finding**: limits act on angular velocity with the bodies' own inertia (box3d does the same). For a mass far from its joint (a point mass on a 1.5 m rod) the coupling to the point constraint makes convergence slow (inertia ~1.6 vs m r^2 ~146): the cone limit is meant for limbs whose center is near the joint, which is what the test uses.

## 11. Implemented in P3b: capsules, ray casts, the physics library

**Physics library.** Math, shapes, collision and ray casts moved from `physics.slang` into the module `physics/jobs/physics_lib.slang` (`module physics_lib`). The physics jobs import it, and so can a game's jobs (`import physics_lib;`, the job file directory is a search path): one collision and query code for the solver and for gameplay.

**Capsules** (`SHAPE_CAPSULE = 2`, `Shape::Capsule { radius, half_height }`): a sphere swept along the local y axis; `Collider.extent = (radius, half_height, 0)`, mass properties of a cylinder plus two hemispheres.

| Pair | Method |
|---|---|
| capsule–sphere | closest point on the segment, then sphere–sphere |
| capsule–capsule | closest points of the segments; (near) parallel segments give two points from the overlap, so a capsule lies stable on another |
| box–capsule | when the segment is flat to the box face it rests on: the segment clipped to the face slab, two points (a capsule lying on a box or the ground does not roll on one point); otherwise the closest segment point by a ternary search, then box–sphere |

**Two broadphase domains** (the module now owns them, so a project only adds `Spatial` with its domain to patterns): `physics` (2 m cells) for bodies that move, `static` (32 m cells) for static colliders of any size. A static body queries the dynamic grid with its own bounds and emits the static–dynamic pairs; dynamic bodies skip static neighbors. This replaces large statics querying a wide region of the fine grid. Both grids are sparse; the bounds (−1024..1024, −64..448) only limit where bodies are indexed.

**Ray casts.** `ray_collider` (sphere, box slabs, capsule cylinder and caps; the normal at entry; rays starting inside a collider do not hit it) and `raycast(Region_physics, Region_static, o, d, max_t, max_radius, max_static_radius, ignore) -> RayHit { hit, t, normal, id }`. It walks the ray through each grid in chunks (8 m in the dynamic grid, 64 m in the static grid), each chunk a box query expanded by the largest bounding radius of that grid, and stops at the first chunk with a hit. A job calls it per slot; the test project's `probe` job (`Probe { dir, max_t, hit_t, hit_id, normal }`) is the example.

**Fabric fix (found by the demo).** A `LookupN` block rebuild doubled the old pool every time a list outgrew it, even when most of the room belonged to lists that had shrunk. Churning contact lists (~2k new contacts per frame while 1000 capsules rain in) grew the block past the arena's `max_order` and failed with `LookupFull`. A rebuild now compacts: each list keeps its length rounded up to a power of two, and the pool is 1.5× the compacted total (01 §5.4).

**Tests** (`se-physics/tests/shapes.rs`): a capsule lying on the ground stays horizontal at its radius height; a crossed capsule rests on it; a capsule rests on a box; a sphere dropped on a lying capsule rolls off without sinking in. Six rays through both grids hit the ground, a sphere, a capsule and a box (from above and from the side) at the expected distance with a normal facing the ray, and a ray upward hits nothing. The demo rains 1000 capsules into the container (`--capsules N`, se-render `Mesh::capsule`).

**Measured**: the demo with 1000 capsules, 40 ragdolls, the pyramid and 10k spheres: ~80k contacts in 24 colors (overflow ~1.8k), 35 ms per frame on 16 threads while the pile settles.

**Open**: convex hulls (GJK/EPA), shape casts, character mover, CCD; prismatic and wheel joints followed in P3c (§12). Capsule piles fill the overflow color (box3d has the same limit at 24 colors). The overflow color is solved sequentially.

## 12. Implemented in P3c: prismatic and wheel joints, vehicles

Two more box3d joints (`JointKind::Prismatic = 4`, `Wheel = 5`), in the same colored joint jobs. Both keep B's anchor on frame A's x axis (point-to-line, a 2x2 block); their effective masses are computed fresh in every solve (box3d saw divergence with prepared ones under stress).

| Kind | Rows |
|---|---|
| Prismatic | point-to-line; rotation locked (3x3); along x: spring to `target`, motor (m/s, N), limits (m) |
| Wheel | point-to-line; suspension along frame A's x (spring to `target`, limits); spin about frame B's z (motor: rad/s, N m; at speed 0 it brakes); steering about A's x (`JOINT_STEER`: a spring to `Joint.steer_angle` with torque up to `max_steer`, `JOINT_STEER_LIMIT`); collinearity: one row with steering, two rows (as the revolute joint) without |

New fields: `Joint.steer_angle`, `steer_hertz`, `steer_damping`, `max_steer`, `steer_lower`, `steer_upper`; `JointSolve.line_impulse`, `steer_impulse`. **Driving from game code** is writing `Joint.motor_speed` and `Joint.steer_angle` (a job or the host; `drive()` does it for a vehicle's joints). **Wake**: a joint whose motor runs (`motor_speed != 0`) wakes both bodies in `joint_prepare` (box3d wakes a joint when its motor is set; here the write itself is the input). Steering alone does not wake a parked vehicle.

**Host side**: `vehicle(origin, yaw) -> Vehicle { bodies, joints, wheel_radius }`: a 2.4 m box chassis on four capsule wheels (radius 0.35 m) lying along their axles, suspension springs (5 Hz) with ±0.2 m limits, all-wheel drive, steering on the front wheels (±0.6 rad). Frame A on the chassis has x up and z along the negative axle, so positive spin drives forward and positive steering turns left.

**Tests** (`se-physics/tests/vehicle.rs`): a slider on a 30° axis slides to its upper limit (within 0.1 mm), stays on its axis and does not turn; a motor drives a slider at 1.5 m/s; a vertical 2 Hz spring sags by g/ω² (6.3 cm). A car rests level on its springs at its heading with each wheel under its mount; it drives at the wheel speed (5 m/s), turns left with positive steering (0.68 rad in 2 s, upright), brakes, falls asleep when parked, and wakes and drives off when its motors run. The demo adds six cars driving circles (`--cars N`).

**Open (P3)**: convex hulls (GJK/EPA), shape casts, character mover, CCD; the last three followed in P3d (§13).

## 13. Implemented in P3d: shape casts, continuous collision, character mover

All three are `physics_lib` functions built on one sweep: a sphere or capsule (a segment with a radius) translated along a direction against the collider shapes.

**Sweep** (`cast_collider`): conservative advancement. `segment_distance` gives the distance from the caster's segment to a collider (closest points of segments for spheres and capsules; for boxes a ternary search along the segment over the signed point-box distance, which is convex). The caster only translates and the shapes are convex, so the distance along the sweep is convex in t: stepping t by the gap minus the skin never tunnels, and once the distance stops shrinking (`dot(normal, d) >= 0`) nothing further along can be hit. Touching without approaching is not a hit (a character standing on the ground walks freely).

**Shape casts**: `cast_bodies` / `cast_statics` walk both grids in chunks like ray casts (§11), each chunk a box query around the swept segment; `shape_cast(...) -> RayHit` returns the first hit over both. The test probe casts a sphere or capsule when `Probe.radius > 0`. Box casters are not supported (characters and CCD need spheres and capsules).

**Continuous collision** (in `finalize`, box3d's non-bullet CCD against statics): a body that moved more than half its core in a step (box3d's safety factor 0.5) sweeps its core against the static grid: spheres and capsules as themselves, boxes as their inscribed sphere. The step is cut at the hit only when the core's center line would end less than a quarter core above the surface (box2d's minimal clipping); shallower overlaps are left to the contacts. Velocity is kept; the contact found next step stops the body. `configure` takes `max_static_radius` for the query.

**Character mover** (`Mover`, `move_character`): a kinematic capsule (axis y) moved by collide-and-slide, not a body (bodies do not see it; it does not push them). Per move: the horizontal part slides along up to 4 surfaces (steep ones act as vertical walls); when blocked while grounded it retries `step` higher and settles down, accepted only if the foot lands at most `step` above where it was, on a walkable surface, and gets farther; the vertical part stops on walkable ground (no sliding down slopes); finally it snaps down by up to `step` to stay on slopes and stairs. Walkability uses the face under the contact: the rounded bottom meets ledges and stair edges with tilted normals, so a short ray down just inside the contact finds the face. The test project's `walk` job (`Character { velocity, vertical, grounded, radius, half_height, step }`) adds gravity and calls the mover; game code sets the velocity.

**Tests**: `se-physics/tests/casts.rs`: sphere and capsule sweeps onto the ground, a ball, a lying capsule, a box edge (t and the edge normal exact to 1 cm and 0.02), sideways into a box face, a near miss 1 cm beside a ball, and nothing. A sphere, a capsule and a box at 300 m/s (5 m per frame) do not pass a 10 cm wall; a box at 150 m/s stops on a 10 cm plate. `tests/characters.rs`: a character falls and lands; stops at a wall at its radius; climbs a 0.2 m step and walks down off it; is blocked by a 0.5 m block (above the 0.3 m step height); walks up a 20° ramp but not a 60° one; slides along a wall it walks into at 45°. The demo adds 16 walkers (`--walkers N`).

**Findings**:
- A box landing at 150 m/s is stopped by CCD, but the impact leaves it spinning: its four contact points solved one after the other do not converge at that speed (box3d's per-point solver behaves the same).
- CCD stops a body at the surface while its joint partners move on: a ragdoll limb hitting the ground at 7 m/s before any contact exists stretches its joint by ~5.7 cm for one frame (below 3.5 cm without CCD); the joint pulls it back the next frame.

**Open (P3)**: convex hulls (GJK/EPA), done in P3e (§14). Later: characters that push bodies and collide with each other, bullets (CCD against dynamic bodies), box casters.

## 14. Implemented in P3e: convex hulls

**Data.** `Shape::Hull(Arc<Hull>)`, `Collider.shape` 3. `Hull::new(kernels, points)` builds the convex hull with the module's Slang kernel `hull_build` (spec 15 C2; until 2026-12-01 on the host) (incremental, interior points dropped; at most 64 vertices, flat sets rejected), its volume, center of mass and inertia, and moves the vertices into the body frame: origin at the center of mass, axes along the principal axes (Jacobi), so the solver's diagonal inertia applies; `Hull::place(pos, rot)` turns a placement of the input points into the body transform. The points are an asset blob (A0, spec 09 §4.6) of the module's `HullPoint` type, shared by every body of the shape: `Hull::new` registers them under the hull's `id`, and `sync_hulls` (called by `configure`) uploads the ones an executor lacks. The optional `Hull` component holds `count`, `inner`, `points` (the blob id), `volume` and `inertia` (per unit density; the `hull_mass_setup` job derives `Mass` from them); jobs take `Lookup<Hull>` and `Asset<HullPoint>` and pass `Hulls(lookup, points)` to `physics_lib`, whose `Hulls.get` fills a `HullShape` (until A0 the points lived in the component, four per `F32x4x4` block, at most 32). `Collider.extent` holds the largest |coordinate| per axis, rotated like a box for the AABB; `inner` is the radius of the largest sphere at the center inside the hull.

**Collision** (`collide_proxies`): every pair with a hull collides as two point sets with radii (sphere 1 point, capsule 2, box 8, hull up to 32).

| Step | |
|---|---|
| Distance | GJK over the point sets; the simplex is reduced by trying every subset (at most 15), each solved by the triangle normal and area ratios or signed volumes (Gram matrices lost the small distances in float) |
| Overlap | the resting state (contacts settle slightly inside each other), and also pairs closer than 1 mm. The least overlapping of 14 candidate axes (both bodies' axes, the center direction, both signs) separates the sets once B is moved along it just past the overlap; GJK on that pair finds the touching features and their normal. EPA was tried first: from a nearly flat GJK simplex (a rock on a large ground face) it returned wrong normals |
| Points | each set's points within 4 cm of its support plane, in angular order (at most 8); the one with 3 or more points is the reference polygon and clips the other set (polygon, segment or point) against its side planes; separations from the reference plane; reduced to 4 |
| Precision | a box meeting a hull is clipped (in its frame) to the part within reach of the other shape, and both sets are moved near the origin: the corners of a 60 m ground slab drowned the millimetre distances near the contact |

**Queries**: rays and sweeps against hulls use a GJK sweep (`cast_proxy`, conservative advancement with GJK distances, any convex caster); the final normal comes from 2 cm back along the sweep, since at contact the closest points' difference is mostly rounding. `raycast`, `shape_cast`, `cast_*` and `Mover` take a `Lookup<Hull>`.

**Continuous collision** now sweeps the whole shape (box3d) instead of a core: boxes and hulls by `cast_statics_proxy`, spheres and capsules as before. With the inscribed-sphere core a 0.2 m rock stopped with its tip 11 cm into a 10 cm wall and was pushed out the far side. The step is cut when the shape would end more than a quarter core (inscribed radius) inside.

**Tests**: `hull.rs` unit tests (a box hull's volume, center and inertia; interior points dropped; flat and oversized sets rejected). `tests/hulls.rs`: a hull box, a box and a hull box stack; a sphere and a lying capsule rest on a hull slab; a tilted tetrahedron dropped point first tips onto a face; all at rest. 40 rocks (12-point hulls) settle into a sleeping heap, resting no deeper than 5 mm in the ground. A ray and a sphere sweep hit a static and a dynamic hull at the exact distance with an upward normal; a hull rock at 60 m/s (1 m per frame) does not pass a 10 cm hull wall. The demo drops 300 rocks of 6 shapes (`--rocks N`, se-render `Mesh::convex`).

**Measured**: the demo with the rock heap added: narrow phase 1.9 → 3.3 ms, 36 ms per frame on 16 threads while the scene settles.

**Findings**:
- Tumbling rocks landing at ~5 m/s dip 3-7 cm into the ground for a frame or two: a corner outside the 2 cm speculative margin swings down within the step (box3d uses the same margin); at rest they sit within 0.2 mm.
- A hull rock at 300 m/s whose tip hits a 10 cm wall is stopped by CCD, but the contact does not absorb the impact in one step and the rock swings through; at 60 m/s it bounces back.
- Sweeping full box shapes in CCD stops ragdoll limbs at impact slightly more often: one frame of 6.3 cm joint stretch (the ragdoll test allows 6.5 cm).

**P3 is complete.** Later: characters that push bodies, bullets (CCD against dynamic bodies), hull faces for SAT (exact box3d-style manifolds), heightfields and meshes. Hulls of up to 64 points through shared assets and kinematic bodies came with A0/A1 (spec 09 §4.6).
 Next: P4 (the physics jobs on the GPU) and game examples.
