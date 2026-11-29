# 09 — Time and animation

Status: **T0, A0 (CPU) and A1 implemented**: clocks (§3), asset blobs and channel animation (§4; implementation notes in §4.6). Skeletal animation (§6) is the next block.

## 1. Principles

- **Time is not one source.** Each part of a game advances on its own clock: gameplay pauses while the UI keeps animating; bullet time slows the world while some actors keep their speed.
- **Clocks are engine state, time steps are data.** The glue advances the clocks once per frame from the host's time step; jobs read them from the `Frame` uniform. No job owns time.
- **Animation runs in Slang** and can animate any field. What a value means for its field (a position that must not fight physics, a rotation, a color) is decided by a **resolver**, also a Slang job, one per animated field and kind of instance.
- **Determinism**: given the host's time-step sequence, clocks, animation and their results are bit-identical on any thread count (keyed commands are delivered in a fixed order, 02 §6.2).

## 2. Requirements

| Need | How |
|---|---|
| UI time separate from world time | `ui` clock under `real`; pausing `game` does not stop it |
| Pause the game | pause `game`: its phases are skipped, `world` and project clocks under it stop |
| Bullet time | scale `world` (0.25): physics and world animation slow down |
| Actors at normal speed in bullet time | the actor's jobs read a clock that `world` does not scale (`game`, or a project clock such as `player`) via `Frame.dt_of(clock)` |
| Animate arbitrary data | channels: a field plus its interpolation and resolver (§4) |
| Combine animations on one value | contributions routed to the target, combined by its resolver (§4.3) |

## 3. Clocks (T0, implemented)

**Hierarchy.** Built-in clocks (`fabric.slang` constants, `se_exec::CLOCK_*`):

| Id | Clock | Parent | Use |
|---|---|---|---|
| 0 | `real` | — | the host's time step (`Runtime::run_frame(dt)`) |
| 1 | `game` | real | gameplay; pause it to pause the game |
| 2 | `world` | game | physics, world animation; scale it for bullet time |
| 3 | `ui` | real | runs while the game is paused |

Projects add clocks in `pipeline.ron` (`clocks: [ (name: "player", parent: "game") ]`, parents first, at most 16 in all). Each frame a clock's time step is its parent's times its `scale`, or 0 while it or an ancestor is paused; its time accumulates in f64 on the host. `Runtime::clocks_mut()` sets scales and pauses between frames (`set_scale`, `set_paused`); `clocks().id(name)` finds project clocks.

**Phases run on a clock.** `pipeline.ron` binds phases to clocks (`phase_clocks: { "substep": "world" }`; unlisted phases run on `game`). The phase's jobs see that clock in `Frame.dt` / `Frame.time` / `Frame.clock`, so a job written against `frame.dt` follows bullet time and pauses without change. A phase whose clock did not advance (paused, scale 0) is **skipped**, sync point included (`FrameStats::phases_skipped`): nothing in that world moves, and no job divides by a zero time step.

**Every clock in every job.** `Frame.clock_dt[16]` / `clock_time[16]` (helpers `dt_of(c)`, `time_of(c)`) carry the whole table. An instance on its own clock stores the clock id in its data and advances by `frame.dt_of(id)`: one array read, no lookup. This is how an actor keeps its speed while its phase runs on the slowed world clock.

**Physics** binds its phases (broad .. sleep) to `world`: `frame.dt` in every physics job is world time, so bullet time and pause need no change in the physics jobs. Rays and characters stay in a game-time phase.

**Layout.** `Frame` grew from 16 to 152 bytes; the executor checks at load that the Slang and Rust layouts agree, and the parameter block limit went from 1 KB to 2 KB (dispatch copies only the used size).

**Tests**: `se-exec` unit tests (scale and pause down the hierarchy, definition errors); `se-exec/tests/clocks.rs` (phases see their clocks; bullet time slows the world phase and a world-clocked actor while gameplay and a player-clocked actor keep full speed; jobs read every clock; pausing `game` skips two phases while the UI runs; unknown clocks and phases in `phase_clocks` are errors). `se-physics/tests/time.rs`: under bullet time a falling ball gains exactly a quarter of the speed while a character walks at full speed; with the world paused the ball hangs, the 7 physics phases are skipped and the character walks on; resumed, the ball falls on from where it was. The physics demo takes `--bullet-time S` (walkers keep full speed).

**Jobs set clocks** (TQ1): `WorldCommands.set_clock_scale(clock, scale)` and `pause_clock(clock, paused)` are gathered at the phase's sync point and applied at the start of the next frame in record order (the last request wins), so game code in Slang triggers bullet time or pauses the game deterministically. Requests for the real clock, unknown clocks or negative and non-finite scales are ignored (`FrameStats::clock_requests`, `clock_ignored`). Test: `clocks.rs` (a UI-phase director sets bullet time, then pauses and resumes the game).

**Not yet**: fixed physics steps with render interpolation (today physics takes the scaled time step directly, which the Soft Step solver tolerates); rewinding.

## 4. Channel animation (design, A1)

### 4.1 Channels

A **channel** is an animatable field with its interpolation and resolver, declared in config (sketch):

```ron
animation: {
    "Transform.pos":    (interp: Linear),
    "Transform.rot":    (interp: Rotation),   // nlerp / slerp: an F32x4 can be a color or a quaternion
    "Renderable.color": (interp: Linear),
    "Door.open":        (interp: Linear),
    "Sprite.frame":     (interp: Step),       // integers, flags and InstanceRefs step
}
```

For each channel the glue generates the contribution command type (`Anim_Transform_pos { target, value, weight, layer }`), instantiates the generic sampler for the field's type, and checks that resolvers cover every instance the channel can reach (§4.3).

### 4.2 Two paths, one resolver

| Path | When | Data | Cost |
|---|---|---|---|
| **Animator** on the target | one clip per value (the common case) | an animator component on the animated instance: clip, local time, speed, clock | sampled and resolved in one job, no routing |
| **Tracks** | several sources on one value (blends, UI tweens, one controller animating other instances) | track instances: target `InstanceRef`, channel, clip, time, speed, weight, layer, clock | sampling records a contribution keyed by the target; the resolver consumes them (`Commands<E>`); one sort per frame |

Both call the same resolver function, so a value behaves the same whichever way it is animated.

### 4.3 Resolvers

A resolver is a Slang job of the channel's command type: it receives the contributions for one instance (`Commands<Anim_C_f>`), may read any of the instance's data (a rest value, a mask, a body), and writes the field.

- **The same code for every instance; variation by instance kind** through filters: `[With("Body")]` and `[Without("Body")]` give a physics body's `Transform.pos` a resolver that drives it kinematically (a target velocity) and every other instance a plain write. The solver checks that exactly one resolver covers each instance the channel reaches.
- **The single writer** of its field in its phase: gameplay that also sets an animated value sends a contribution instead of writing; unordered writers are already a solver error (02 §8).
- **Blending**: weighted sums are deterministic because keyed commands arrive sorted by (target, record order). Override and additive **layers** carry an explicit priority in the contribution; record order is not a priority.
- Library resolvers (generic over the value type) cover blend, additive and override; projects write their own for anything else.

### 4.4 Clips and the asset store (A0)

Clips are shared, variable-size data (keys per channel). Jobs cannot read another instance's list (LookupN spans are the slot's own; `Lookup<C>` does not read lists), the limit that capped hulls at 32 points (08 §14). **A0** adds read-only **asset blobs**: data uploaded by the host, addressed by id from jobs (`Asset<T>` parameter: `count(id)`, `get(id, k)`), mirrored to the GPU like components. Clips, hulls with more points, heightfields and curves all use it.

### 4.5 Sampling and events

- Local time: `t += frame.dt_of(clock) * speed`, then loop, clamp or ping-pong per clip.
- Interpolation per channel: linear (numbers, vectors), rotation (normalized blend, slerp for two keys), step; cubic later.
- **Events** (a footstep at 0.3 s): sampling detects keys crossed since the last frame and records commands (`CommandBuffer<AnimEvent>`), consumed by gameplay jobs in a later phase.

### 4.6 Implemented (A0 on the CPU, A1)

**Config.** Schema files declare `assets` (struct types never stored in patterns, fabric flag `COMP_ASSET`) and `animation` channels (`"C.f": (interp: Linear | Cubic | Rotation | Step, events: bool, phase: "animate")`). `Project::expand_animation` (run by `load_project`) generates per channel the command `Anim_C_f { target, value, weight, layer, mode }` keyed by `target`, the clip key asset `AnimKey_C_f { t, v, event }`, the components `Animator_C_f { clip, time, speed = 1, weight = 1, clock = game, wrap, next, next_time, fade, fade_t }` and `Track_C_f { target, clip, time, speed, weight, clock, wrap, layer, mode }`, and `AnimEvent { target, event, channel, time }` when a channel has events. Clips default to none (`ANIM_NONE`): an animator or track contributes nothing until it gets one. `Linear` and `Cubic` take F32 scalars, vectors and matrices, `Rotation` F32x4, `Step` any type. `Cubic` samples a Catmull-Rom curve through the keys (Hermite segments, tangents from the neighbor keys scaled to uneven key spacing, one-sided at the ends) and blends like `Linear`. The fabric schema (v4) keeps a channel table (`ChannelDef`: field, interpolation, generated type ids, track phase), so the toolchain derives everything from the compiled schema.

**Assets (A0).** Blobs live in the fabric: each asset type's stream descriptor holds an index block (`(block, byte offset, elements, flags)` per id); blobs up to 16 KiB are packed into 64 KiB slabs of the new block kind `Asset`, larger ones get a block of their own (up to `max_order`). Replacing a blob frees its block or leaves dead slab space, compacted once it outweighs the live slab bytes. Snapshots carry the store as part of the arena; in-place reloads keep asset types whose layout is unchanged where they are (blocks re-stamped), copying migrations re-add their blobs, and dropped or changed types free their blocks. `Asset<T>` binds the type's index block and reads through the arena words (`fw`, as `Lookup<C>`), on the CPU and from the GPU mirror alike; an unknown id or an empty blob reads zero, element indices are clamped. Jobs depend on their asset types' streams, so an upload (which bumps the type's stream epoch) rebinds them. Host API: `Fabric::add_asset`, `set_asset`, `asset`, `asset_count`; `Runtime::add_asset`, `add_asset_of::<T>`, `set_asset`, `add_clip`, `add_clip_events`. Physics hulls use it (08 §14): a hull's points are one `HullPoint` blob shared by every body of that shape, at most 64 points (was 32 in the component); meshes and materials too (07 §7.1). Tests: `se-fabric/tests/assets.rs` (slabs and own blocks, replacement and compaction, snapshots, both reload paths, a dropped type freeing its blocks).

**Generated Slang** (`schema.slang`, per channel `n = C_f`): `anim_sample_n` (binary search, then the channel's interpolation: lerp, slerp or step), `anim_animator_n` / `anim_track_n` (advance `time` by `dt_of(clock) * speed`, wrap by loop, clamp or ping-pong, sample, events), `anim_blend_n(base, contributions)` (the library resolver), `anim_crossfade_n(animator, clip, fade)` and `CHANNEL_n`.

**Crossfades.** Setting an animator's `next` (with `fade` seconds of its clock; `anim_crossfade_n` from a gameplay job, or host writes) plays both clips: both advance at the animator's speed and wrap, and the value moves from the current clip's to the next one's by `fade_t / fade` (Step channels switch halfway); events come from the clip that dominates. When the fade completes, `next` becomes the clip (with its time) and `next` is cleared. Tracks fade by their weights. **Several channels per track**: a track instance carries one `Track_*` component per channel it animates (each with its own target, clip and timing), e.g. a UI tween moving a widget and fading a light. `fabric.slang` holds `Asset<T>`, `Contributions<E>`, the wrap and crossing helpers and quaternion slerp. For every channel whose `Track_n` some pattern stores, the toolchain writes the track sampler job `anim.track.C.f` (in the channel's `phase`) into `anim_tracks.slang` and compiles it with the project.

**Resolvers.** Any `[Job]` with a `Contributions<Anim_n>` parameter. The toolchain expands it into two jobs that call the same function: `<name>` (animator path: hidden parameters bind `Animator_n` read-write, the clip asset, the `Frame` and, with events, `[Handle]` and a `CommandBuffer<AnimEvent>`; one sampled contribution, Direct/Masked like any job) and, if the channel has tracks, `<name>.tracks` (routed contributions, Indexed over the targets, `[After]` the animator path, so tracks layer over an animator's value). **Coverage** is checked at build time: for every pattern with C and every presence of the optional components named by the resolvers' filters, exactly one resolver must match wherever animators (the pattern may hold `Animator_n`) or tracks (the channel has any) reach. Overlaps and gaps are errors naming the pattern and state. Jobs with disjoint filters (one requires what the other excludes) no longer conflict on their own columns in the solver (only through Lookup, RWLookup and `[Changed]`), so a `[With("Body")]` resolver may read `Transform.pos` while the `[Without("Body")]` one writes it.

**Blending** (`anim_blend_n`): layers apply in ascending `layer`. Within a layer, the `ANIM_BLEND` contributions' weighted average replaces the value by their total weight (at most 1), then `ANIM_ADD` contributions add their weighted values (rotations: applied as products of slerp(identity, q, w); blends are hemisphere-aligned and normalized). Step channels take the heaviest contribution once the layer weighs at least 0.5 and ignore additive ones. Inputs come in (target, record) order, so the result is deterministic. An animator contributes its `weight` (0 while its clip has no keys) on layer 0.

**Events**: keys with `event != 0` record `AnimEvent` (keyed by the animated instance; for tracks, their target) when the position moves across them within a frame, forward or backward. Ping-pong crosses inner keys twice per period; one frame's step must stay below one period.

**Host API** (`se_exec::Executor`): `add_clip(path, &[(t, value)])`, `add_clip_events(path, &[(t, value, event)])` (keys ascending, values of the field's size), `channel(path)`.

**Kinematic bodies in se-physics** (§5): the physics module's `Kinematic` tag marks bodies with zero inverse mass and inertia (`BodyDef { kinematic: true }`). They integrate their Body.state velocity without gravity, skip continuous collision, never sleep and never pair with statics or other kinematic bodies (`find_pairs` needs a body that responds). Contacts and joints read their velocity and motion but give them no impulse, so they push dynamic bodies and are never pushed; a moving one wakes the sleeping bodies it touches. A project's resolver sets the velocities with `physics_lib`'s `kinematic_velocity(pos, target, dt)` / `kinematic_spin(rot, target, dt)` and `dt = frame.dt_of(CLOCK_WORLD)`, so the body reaches its animated target in the next world step. `se-physics/tests/kinematic.rs`: a lift follows its clip exactly while carrying a box that slept on it and wakes when it starts; a slider resting on the ground keeps its game-clock path in bullet time and forms no contact with the ground; a turntable reaches 45° halfway and 90° at the end; a body moved by a track stops when the track is despawned; a ball on a 1 m rod hanging from a moving platform follows it with the rod stretched less than 2 cm. A kinematic body's velocity lasts one world step (`kinematic_settle`, in the sleep phase after the sleep timers saw it): whatever drives it sets it again before the next narrow phase, so it stops when nothing does. Where tracks may reach physics bodies that are not kinematic, a project covers them with a resolver that ignores the contributions (`[Without("Kinematic")]`, an empty body). `[After("r")]` on a resolver `r` orders after both of its jobs (`r` and `r.tracks`).

**Routing cost (TQ4)**, `cargo run -p se-exec --release --example anim_bench`: 100k animated `Transform.pos` values, ms per frame, 1 / 31 threads:

| Path | Frame | Animate (sample, gather, deliver) | Resolve |
|---|---|---|---|
| Animators | 1.4–1.6 / 0.13–0.2 | – | 1.4–1.6 / 0.13–0.2 |
| 1 track each (100k) | 2.9 / 1.5–2.0 | 2.0 / 1.2–1.5 | 0.9 / 0.3–0.5 |
| 2 tracks each (200k) | 5.5 / 2.2–3.0 | 4.4 / 1.9–2.3 | 1.1 / 0.35–0.7 |

(31-thread ranges over several runs on a busy machine; before the work below, 1 track each took 3.8 ms on 31 threads, with the resolve at 1.9 ms.)

Animators scale with the workers. For tracks: track samplers run one page per batch (`[BatchBytes]`), so 100k small slots spread over every worker. Keyed delivery counting-sorts dense targets: liveness checks and counts and the stable scatter (each worker walks the records in order and copies its own id range) run on the pool, the prefix over the id range on one thread. The link of the batches' record segments copies in parallel for large streams. A `Commands<E>` job (a resolver's track path) whose targets are the same as last frame's keeps its item lists and refreshes each item's first/count. The order of everything is the one the serial code produced. What remains serial (about 0.7 ms per 100k contributions) is the prefix, the item lists when targets change, and the pool's wake-ups between passes. Assumption confirmed: animators for one clip per value, tracks where values have several sources.

**Tests**: `se-exec/tests/anim.rs`: a job samples curves from a shared asset, and a replaced blob is seen next frame; a door (world clock), light (game) and UI widget (ui) animate at their clocks' rates, bullet time slows the door only, and pausing `game` stops door and light while the widget goes on; two half-weight tracks average, a base + additive + half-weight override stack, a quarter-weight track converging, tracks over an animator, orphaned tracks counted stale; a kinematic resolver gives bodies (by animator or track, on the game clock) the velocity to reach the target in the world step, so they keep full speed in bullet time; rotation slerp at 45° and stepped sprite frames; event keys crossed in loop and clamp; 3000 crates with two tracks each, 2000 animated bodies and 1000 ping-pong doors with events are bit-identical on 1, 4 and 16 threads; overlapping, missing and mistyped resolvers and assets are build errors. `se-schema/tests/load.rs`: generated types and the channel table; interpolation, field and name-clash errors.

Also tested: crossfades driven by a gameplay job (a quarter of the fade per frame, then the next clip) and by the host on a Step channel (switching halfway); one tween instance driving a widget and a light at half weight.

**Not yet**: skeletal animation (A2) and the bullet-time sample (A3).

## 5. Time and physics

**One clock per simulation.** Bodies that touch must step with the same time step, or momentum is not conserved at their contacts. In bullet time every dynamic body runs on `world`; actors that keep normal speed are **kinematic**: characters (the mover reads its own clock), animated bodies (a kinematic resolver), projectiles moved by their own jobs. A separate physics world per clock (its own contact set) is possible later.

## 6. Skeletal animation (A2)

Skeletons are a different scale: tens to hundreds of bones per character. Pose buffers per instance (LinearN spans), clips from the asset store, a pose blend and hierarchy pass, and GPU skinning in se-render. After channel animation.

## 7. Milestones

| Block | Content | Exit test |
|---|---|---|
| **T0** ✅ | Clocks: hierarchy, scale and pause, phase clocks, the clock table in `Frame`, physics on `world` | Bullet time slows physics while a character keeps full speed; pause skips phases — **done** 2026-11-29 (§3) |
| A0 ✅ (CPU) | Asset blobs for jobs (CPU, GPU mirror later) | A job samples a curve from a shared asset; hulls beyond 32 points — **done** 2026-11-29 (§4.6) |

| A1 ✅ | Channel animation: channels config, sampler, animators, tracks, resolvers, layers, events | Doors, lights and UI tweens on separate clocks; a blend of two tracks; a kinematic resolver for a body; deterministic on 1–16 threads — **done** 2026-11-29 (§4.6) |

| A2 | Skeletal animation and GPU skinning | A walking character mesh |
| A3 | Bullet-time sample | The world at 0.2 while the player moves, aims and animates at full speed |

## 8. Open questions

| Id | Question | Assumption |
|---|---|---|
| TQ1 | Should jobs control clocks? | Yes: `WorldCommands.set_clock_scale` / `pause_clock`, applied at the next frame start in record order (implemented, §3) |
| TQ2 | Fixed physics step with interpolation, or scaled variable steps | Scaled steps now (Soft Step tolerates them); fixed steps with interpolation when replays or networking need them |
| TQ3 | f32 clock time in `Frame` loses precision after hours | Animations keep their own local time; long-running clocks use `time_of` only for coarse needs; f64 on the host |
| TQ4 | Contribution routing cost for many tracks | Measured and parallelized in A1 (§4.6): 100k tracks about 1.5–2 ms per frame on 31 threads (3.8 before), animators 0.13 ms. Animators for the common case, tracks for blends |

