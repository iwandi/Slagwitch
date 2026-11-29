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

**Not yet**: jobs setting clock scales (a command the glue applies at the next frame start, so game code in Slang can trigger bullet time); fixed physics steps with render interpolation (today physics takes the scaled time step directly, which the Soft Step solver tolerates); rewinding.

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

**Config.** Schema files declare `assets` (struct types never stored in patterns, fabric flag `COMP_ASSET`) and `animation` channels (`"C.f": (interp: Linear | Rotation | Step, events: bool, phase: "animate")`). `Project::expand_animation` (run by `load_project`) generates per channel the command `Anim_C_f { target, value, weight, layer, mode }` keyed by `target`, the clip key asset `AnimKey_C_f { t, v, event }`, the components `Animator_C_f { clip, time, speed = 1, weight = 1, clock = game, wrap }` and `Track_C_f { target, clip, time, speed, weight, clock, wrap, layer, mode }`, and `AnimEvent { target, event, channel, time }` when a channel has events. `Linear` takes F32 scalars, vectors and matrices, `Rotation` F32x4, `Step` any type. The fabric schema (v4) keeps a channel table (`ChannelDef`: field, interpolation, generated type ids, track phase), so the toolchain derives everything from the compiled schema.

**Assets (A0).** `Asset<T>` job parameters read one store per asset type in the executor: elements back to back after a zero sentinel, and per id `(first, count)` plus a terminating `(0, 0)`, so a bad id or index never reads outside the store. The host uploads between frames (`Executor::add_asset`, `add_asset_of::<T>`, `set_asset`); jobs rebind at their next prepare; stores carry over hot swaps by name and layout (`adopt_assets`). Not yet: the GPU mirror, stores in fabric blocks, larger hulls through assets (08 §14).

**Generated Slang** (`schema.slang`, per channel `n = C_f`): `anim_sample_n` (binary search, then the channel's interpolation: lerp, slerp or step), `anim_animator_n` / `anim_track_n` (advance `time` by `dt_of(clock) * speed`, wrap by loop, clamp or ping-pong, sample, events), `anim_blend_n(base, contributions)` (the library resolver) and `CHANNEL_n`. `fabric.slang` holds `Asset<T>`, `Contributions<E>`, the wrap and crossing helpers and quaternion slerp. For every channel whose `Track_n` some pattern stores, the toolchain writes the track sampler job `anim.track.C.f` (in the channel's `phase`) into `anim_tracks.slang` and compiles it with the project.

**Resolvers.** Any `[Job]` with a `Contributions<Anim_n>` parameter. The toolchain expands it into two jobs that call the same function: `<name>` (animator path: hidden parameters bind `Animator_n` read-write, the clip asset, the `Frame` and, with events, `[Handle]` and a `CommandBuffer<AnimEvent>`; one sampled contribution, Direct/Masked like any job) and, if the channel has tracks, `<name>.tracks` (routed contributions, Indexed over the targets, `[After]` the animator path, so tracks layer over an animator's value). **Coverage** is checked at build time: for every pattern with C and every presence of the optional components named by the resolvers' filters, exactly one resolver must match wherever animators (the pattern may hold `Animator_n`) or tracks (the channel has any) reach. Overlaps and gaps are errors naming the pattern and state. Jobs with disjoint filters (one requires what the other excludes) no longer conflict on their own columns in the solver (only through Lookup, RWLookup and `[Changed]`), so a `[With("Body")]` resolver may read `Transform.pos` while the `[Without("Body")]` one writes it.

**Blending** (`anim_blend_n`): layers apply in ascending `layer`. Within a layer, the `ANIM_BLEND` contributions' weighted average replaces the value by their total weight (at most 1), then `ANIM_ADD` contributions add their weighted values (rotations: applied as products of slerp(identity, q, w); blends are hemisphere-aligned and normalized). Step channels take the heaviest contribution once the layer weighs at least 0.5 and ignore additive ones. Inputs come in (target, record) order, so the result is deterministic. An animator contributes its `weight` (0 while its clip has no keys) on layer 0.

**Events**: keys with `event != 0` record `AnimEvent` (keyed by the animated instance; for tracks, their target) when the position moves across them within a frame, forward or backward. Ping-pong crosses inner keys twice per period; one frame's step must stay below one period.

**Host API** (`se_exec::Executor`): `add_clip(path, &[(t, value)])`, `add_clip_events(path, &[(t, value, event)])` (keys ascending, values of the field's size), `channel(path)`.

**Tests**: `se-exec/tests/anim.rs`: a job samples curves from a shared asset, and a replaced blob is seen next frame; a door (world clock), light (game) and UI widget (ui) animate at their clocks' rates, bullet time slows the door only, and pausing `game` stops door and light while the widget goes on; two half-weight tracks average, a base + additive + half-weight override stack, a quarter-weight track converging, tracks over an animator, orphaned tracks counted stale; a kinematic resolver gives bodies (by animator or track, on the game clock) the velocity to reach the target in the world step, so they keep full speed in bullet time; rotation slerp at 45° and stepped sprite frames; event keys crossed in loop and clamp; 3000 crates with two tracks each, 2000 animated bodies and 1000 ping-pong doors with events are bit-identical on 1, 4 and 16 threads; overlapping, missing and mistyped resolvers and assets are build errors. `se-schema/tests/load.rs`: generated types and the channel table; interpolation, field and name-clash errors.

**Not yet**: cubic interpolation; one clip per animator (no clip sets); one `Track_n` per channel (no multi-channel tracks); the 100k-track routing measurement (TQ4); kinematic resolvers for se-physics bodies (the test uses a mock body).

## 5. Time and physics

**One clock per simulation.** Bodies that touch must step with the same time step, or momentum is not conserved at their contacts. In bullet time every dynamic body runs on `world`; actors that keep normal speed are **kinematic**: characters (the mover reads its own clock), animated bodies (a kinematic resolver), projectiles moved by their own jobs. A separate physics world per clock (its own contact set) is possible later.

## 6. Skeletal animation (A2)

Skeletons are a different scale: tens to hundreds of bones per character. Pose buffers per instance (LinearN spans), clips from the asset store, a pose blend and hierarchy pass, and GPU skinning in se-render. After channel animation.

## 7. Milestones

| Block | Content | Exit test |
|---|---|---|
| **T0** ✅ | Clocks: hierarchy, scale and pause, phase clocks, the clock table in `Frame`, physics on `world` | Bullet time slows physics while a character keeps full speed; pause skips phases — **done** 2026-11-29 (§3) |
| A0 ✅ (CPU) | Asset blobs for jobs (CPU, GPU mirror later) | A job samples a curve from a shared asset — **done** 2026-11-29 (§4.6); hulls beyond 32 points still open |
| A1 ✅ | Channel animation: channels config, sampler, animators, tracks, resolvers, layers, events | Doors, lights and UI tweens on separate clocks; a blend of two tracks; a kinematic resolver for a body; deterministic on 1–16 threads — **done** 2026-11-29 (§4.6) |

| A2 | Skeletal animation and GPU skinning | A walking character mesh |
| A3 | Bullet-time sample | The world at 0.2 while the player moves, aims and animates at full speed |

## 8. Open questions

| Id | Question | Assumption |
|---|---|---|
| TQ1 | Should jobs control clocks? | Yes, by a command applied at the next frame start (deterministic) |
| TQ2 | Fixed physics step with interpolation, or scaled variable steps | Scaled steps now (Soft Step tolerates them); fixed steps with interpolation when replays or networking need them |
| TQ3 | f32 clock time in `Frame` loses precision after hours | Animations keep their own local time; long-running clocks use `time_of` only for coarse needs; f64 on the host |
| TQ4 | Contribution routing cost for many tracks | Animators avoid routing for the common case; measure with 100k tracks in A1 |
