//! Frame loop (spec 03 §5, §6): phases → levels → batches on the worker pool, with a sync point
//! after every phase where queued structural commands are applied.
//!
//! **Affinity first**: a level's batches form one list; worker `w` owns the contiguous range
//! `[w·n/W, (w+1)·n/W)`. While the structure is unchanged the same worker runs the same blocks
//! every frame (they stay in its L2). Workers that finish early **steal** from the others'
//! ranges. No allocation per frame after warm-up.
use crate::game::{GameTables, field_ref, read_handle, write_bytes};
use crate::plan::{Plan, SolveOptions, solve};
use crate::pool::{Pool, cpu_for, pin_current_thread};
use crate::{BatchKind, Executor, Frame, JobId, MAX_COLORS, WorldCommand};
use se_fabric::{Fabric, FabricError, FieldRef, Handle};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

#[derive(Debug, Clone, Copy)]
pub struct RuntimeConfig {
    /// Total worker threads including the caller. 0 = logical CPUs minus `reserve`.
    pub threads: usize,
    pub reserve: usize,
    /// Pin workers (SMT-aware), including the calling thread as worker 0.
    pub pin: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig { threads: 0, reserve: 1, pin: false }
    }
}

/// Structural commands, applied at the next sync point: despawns, then component removals,
/// then component additions, then spawns; each kind in the order it was queued. Commands on a
/// handle that is stale by then (e.g. despawned first) are dropped.
/// Component addition: handle, component, optional value (payload words `(at, len)`).
type Add = (Handle, u32, Option<(u32, u32)>);

/// A LookupN list operation from `WorldCommands` (M4f).
#[derive(Clone, Copy, Debug)]
enum ListOp {
    Push(Option<(u32, u32)>),
    Clear,
    RemoveAt(u32),
}

#[derive(Default)]
pub struct Commands {
    despawns: Vec<Handle>,
    removes: Vec<(Handle, u32)>,
    adds: Vec<Add>,
    lists: Vec<(Handle, u32, ListOp)>,
    spawns: Vec<(u16, u32)>,
    /// Spawns recorded by jobs (WorldCommands.spawn / spawn_template), numbered by provisional
    /// handles: (pattern, template or `NO_TEMPLATE`).
    job_spawns: Vec<(u16, u32)>,
    /// Field sets (WorldCommands.set): handle, field id, payload words.
    sets: Vec<(Handle, u32, (u32, u32))>,
    /// Relation changes (WorldCommands.attach / detach): child, parent (NULL: detach), relation.
    links: Vec<(Handle, Handle, u32)>,
}

/// `job_spawns` entry of a plain pattern spawn.
const NO_TEMPLATE: u32 = u32::MAX;

impl Commands {
    pub fn despawn(&mut self, h: Handle) {
        self.despawns.push(h);
    }
    pub fn spawn(&mut self, pattern: u16, count: u32) {
        self.spawns.push((pattern, count));
    }
    /// Adds optional component `comp` (schema defaults).
    pub fn add_component(&mut self, h: Handle, comp: u32) {
        self.adds.push((h, comp, None));
    }
    /// Removes optional component `comp`.
    pub fn remove_component(&mut self, h: Handle, comp: u32) {
        self.removes.push((h, comp));
    }
    /// Attaches `child` to `parent` under relation `rel` (spec 10 §8.2).
    pub fn attach(&mut self, child: Handle, parent: Handle, rel: u32) {
        self.links.push((child, parent, rel));
    }
    pub fn detach(&mut self, child: Handle, rel: u32) {
        self.links.push((child, Handle::NULL, rel));
    }
    pub fn is_empty(&self) -> bool {
        self.despawns.is_empty()
            && self.spawns.is_empty()
            && self.job_spawns.is_empty()
            && self.adds.is_empty()
            && self.removes.is_empty()
            && self.lists.is_empty()
            && self.sets.is_empty()
            && self.links.is_empty()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub levels: u32,
    pub batches: u32,
    pub direct: u32,
    pub masked: u32,
    pub indexed: u32,
    pub stolen: u32,
    pub sync_points: u32,
    pub despawned: u32,
    pub spawned: u32,
    pub added: u32,
    pub removed: u32,
    /// Commands linked at sync points (M4c).
    pub records: u32,
    /// Commands dropped because a batch's record segment was full (`[PerSlot]` too small).
    pub records_overflow: u32,
    /// Keyed commands whose target was dead at delivery (end of frame).
    pub records_stale: u32,
    /// WorldCommands records dropped because a batch's segment was full (`[PerSlot]`).
    pub world_overflow: u32,
    /// LookupN list operations applied (push, clear, remove_at) (M4f).
    pub list_ops: u32,
    /// Instances put into spatial domain indexes this frame (M6a).
    pub spatial: u32,
    /// Wall time of the first 16 phases, sync points included (µs).
    pub phase_us: [u32; 16],
    /// Phases skipped because their clock did not advance (paused, scale 0) (spec 09 §3).
    pub phases_skipped: u32,
    /// Pooled instances added because a pool was empty, and spawns dropped at a pool's `max`
    /// (spec 10 §6.2).
    pub pool_grown: u32,
    pub pool_exhausted: u32,
    /// Despawns of global and team singletons, ignored (spec 10 §7.1).
    pub scope_despawn_ignored: u32,
    /// Relation attaches and detaches applied (spec 10 §8.2).
    pub links: u32,
    /// Field sets applied (`WorldCommands.set`, spec 10 §5.1).
    pub sets: u32,
    /// Children of despawned parents handed to the relation policy job (spec 14 P3).
    pub orphans: u32,
    /// Pooled instances released through the pool release job (spec 14 P4).
    pub released: u32,
}

/// Per-worker batch range, padded to a cache line.
#[repr(align(64))]
#[derive(Default)]
struct Range {
    head: AtomicUsize,
    end: AtomicUsize,
}

/// A solved executor waiting to be swapped in (`Runtime::prepare_swap`).
pub struct PreparedSwap {
    exec: Executor,
    plan: Plan,
    warnings: Vec<String>,
}

pub struct Runtime {
    fabric: Fabric,
    exec: Executor,
    plan: Plan,
    pool: Pool,
    commands: Commands,
    /// The host had `&mut Fabric` since the last frame (M6c: forces full index rebuilds).
    host_dirty: bool,
    /// Bumped whenever the host may have written the fabric untracked (`fabric_mut`, swaps).
    host_epoch: u64,
    /// WorldCommands gathered from the phase's jobs (applied with the host commands).
    world: Vec<WorldCommand>,
    /// Relation policy (spec 14 P3): `Orphaned` records posted this sync point, and the command
    /// type with its stride and the byte offsets of `target` and `relation` (None: no job handles
    /// it, the runtime applies the relations' policy itself).
    orphans: Vec<u8>,
    orphan_cmd: Option<(u32, usize, usize, usize)>,
    /// Pool releases (spec 14 P4): `Released` records posted this sync point, the command (stride,
    /// target and pattern offsets), and the released ids, freed at the end of the sync point.
    releases: Vec<u8>,
    release_cmd: Option<(u32, usize, usize, usize)>,
    releasing: Vec<u32>,
    /// The cell jobs to run before this phase's index builds (spec 14 S4).
    cell_jobs: Vec<JobId>,
    spawn_runs: Vec<std::ops::Range<u32>>,
    work: Vec<(JobId, u32)>,
    /// Jobs of the current level with their batch counts.
    prepared: Vec<(JobId, u32)>,
    /// Handles of the job spawns of the current sync point (provisional number -> handle).
    spawned: Vec<Handle>,
    /// `SE_TRACE_LEVELS` set: every level's batch count, time and jobs go to stderr.
    trace_levels: bool,
    ranges: Vec<Range>,
    frame_index: u32,
    clocks: crate::Clocks,
    /// The engine singleton's ClockControl (spec 14 P1): instance and fields `scale0..3`, `paused`.
    clock_control: Option<(u32, [FieldRef; 5])>,
    /// Templates, pools, relations, protected singletons (spec 10), from `set_game`.
    game: GameTables,
    /// Free (inactive) instances and total instances per pooled pattern.
    pool_free: Vec<Vec<u32>>,
    pool_total: Vec<u32>,
    pub warnings: Vec<String>,
}

impl Runtime {
    pub fn new(fabric: Fabric, exec: Executor, solve_opts: &SolveOptions, cfg: RuntimeConfig) -> Result<Runtime, Vec<String>> {
        let solved = solve(&exec, solve_opts)?;
        let logical = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1);
        let threads = if cfg.threads == 0 { logical.saturating_sub(cfg.reserve).max(1) } else { cfg.threads };
        if cfg.pin {
            pin_current_thread(cpu_for(0));
        }
        let pool = Pool::new(threads, cfg.pin);
        let ranges = (0..threads).map(|_| Range::default()).collect();
        Ok(Runtime {
            fabric,
            exec,
            plan: solved.plan,
            pool,
            commands: Commands::default(),
            host_dirty: true,
            host_epoch: 1,
            world: Vec::new(),
            spawn_runs: Vec::new(),
            work: Vec::new(),
            prepared: Vec::new(),
            orphans: Vec::new(),
            orphan_cmd: None,
            releases: Vec::new(),
            release_cmd: None,
            releasing: Vec::new(),
            cell_jobs: Vec::new(),
            spawned: Vec::new(),
            trace_levels: std::env::var_os("SE_TRACE_LEVELS").is_some(),
            ranges,
            frame_index: 0,
            clocks: crate::Clocks::new(&solve_opts.clocks).map_err(|e| vec![e])?,
            clock_control: None,
            game: GameTables::default(),
            pool_free: Vec::new(),
            pool_total: Vec::new(),
            warnings: solved.warnings,
        })
    }

    pub fn fabric(&self) -> &Fabric {
        &self.fabric
    }
    /// The clocks (spec 09 §3): scale or pause them between frames.
    pub fn clocks(&self) -> &crate::Clocks {
        &self.clocks
    }

    /// The clocks. With clock control bound (`bind_clock_control`), scales and pauses come from
    /// the fabric at every frame start: change them there (`set_clock`).
    pub fn clocks_mut(&mut self) -> &mut crate::Clocks {
        &mut self.clocks
    }

    /// Clock scales and pauses become fabric data (spec 14 P1): the `ClockControl` of instance
    /// `h` (the core module's engine singleton) is applied at the start of every frame, and jobs
    /// reach it through `Global<ClockControl>`. False without the component.
    pub fn bind_clock_control(&mut self, h: Handle) -> bool {
        let f = &self.fabric;
        let names = ["scale0", "scale1", "scale2", "scale3", "paused"];
        let Some(fields) = names.iter().map(|n| f.field(&format!("ClockControl.{n}"))).collect::<Option<Vec<_>>>() else { return false };
        if !f.is_alive(h) || !f.has(h.id(), fields[0].comp) {
            return false;
        }
        self.exec.set_global(fields[0].comp, h);
        self.clock_control = Some((h.id(), fields.try_into().unwrap()));
        true
    }

    /// Sets clock `clock`'s scale and pause from the next frame on: in the fabric's ClockControl
    /// when bound, otherwise directly. The real clock follows the host and is left alone.
    pub fn set_clock(&mut self, clock: u8, scale: f32, paused: bool) {
        if clock == crate::CLOCK_REAL || clock as usize >= self.clocks.count() {
            return;
        }
        match self.clock_control {
            Some((id, f)) => {
                let (g, lane) = (clock as usize / 4, clock as usize % 4);
                let mut v = self.fabric.read::<[f32; 4]>(id, f[g]).unwrap_or([1.0; 4]);
                v[lane] = scale;
                self.write(id, f[g], v);
                let p = self.fabric.read::<u32>(id, f[4]).unwrap_or(0);
                self.write(id, f[4], if paused { p | 1 << clock } else { p & !(1 << clock) });
            }
            None => {
                self.clocks.set_scale(clock, scale);
                self.clocks.set_paused(clock, paused);
            }
        }
    }

    /// Direct fabric access between frames (host-side setup, tests). Writes through it are not
    /// change-tracked, so the next frame rebuilds spatial indexes and the GPU mirror from scratch;
    /// per-frame host data goes through [`Runtime::write`] instead.
    pub fn fabric_mut(&mut self) -> &mut Fabric {
        self.host_dirty = true;
        self.host_epoch += 1;
        &mut self.fabric
    }

    /// Writes field `field` of instance `id` between frames as a job would: the write is
    /// change-tracked (detectors, incremental spatial indexes, the GPU mirror) and rebuilds
    /// nothing from scratch. For per-frame host data such as player input (spec 10 §6.1).
    /// False if the instance does not have the field.
    pub fn write<T: Copy>(&mut self, id: u32, field: FieldRef, v: T) -> bool {
        let done = self.fabric.write(id, field, v);
        if done {
            let end = self.fabric.id_page_end();
            self.exec.mark_changed(field.comp, id..id + 1, end);
        }
        done
    }

    /// Installs the gameplay tables (spec 10): templates, pooled patterns, relations and the
    /// singletons that cannot be despawned. Pools start empty; `pool_prewarm` fills them.
    pub fn set_game(&mut self, tables: GameTables) {
        let n = self.fabric.schema().pattern_count() as usize;
        self.pool_free.resize_with(n, Vec::new);
        self.pool_total.resize(n, 0);
        for (p, spec) in tables.pools.iter().enumerate() {
            if let Some(spec) = spec {
                let free = &mut self.pool_free[p];
                free.reserve(spec.max as usize - free.len().min(spec.max as usize));
            }
        }
        self.game = tables;
    }

    pub fn game(&self) -> &GameTables {
        &self.game
    }

    /// Replaces only the templates (after tuning changes, spec 10 §4.3).
    pub fn set_game_templates(&mut self, templates: Vec<crate::game::Template>) {
        self.game.templates = templates;
    }

    /// Adds `n` inactive instances to pooled pattern `p` now (load time; capped at the pool's max).
    pub fn pool_prewarm(&mut self, p: u16, n: u32) -> Result<u32, FabricError> {
        let Some(spec) = self.game.pool(p) else { return Ok(0) };
        let n = n.min(spec.max.saturating_sub(self.pool_total[p as usize]));
        self.pool_grow(p, n)?;
        Ok(n)
    }

    /// Inactive instances ready in pooled pattern `p`.
    pub fn pool_free(&self, p: u16) -> usize {
        self.pool_free.get(p as usize).map_or(0, Vec::len)
    }

    /// Links `child` to `parent` through relation `rel` now, between frames, as an `attach`
    /// record would at the sync point (spec 10 §8): both sides are written and change-tracked.
    /// For host-built hierarchies such as UI screens (spec 11 §6.3).
    pub fn attach(&mut self, child: Handle, parent: Handle, rel: u32) -> Result<(), FabricError> {
        let mut st = FrameStats::default();
        self.link(child, parent, rel, &mut st)
    }

    /// [`Runtime::write`] of element `k` of a LinearN / LookupN field.
    pub fn write_at<T: Copy>(&mut self, id: u32, field: FieldRef, k: u32, v: T) -> bool {
        let done = self.fabric.write_at(id, field, k, v);
        if done {
            let end = self.fabric.id_page_end();
            self.exec.mark_changed(field.comp, id..id + 1, end);
        }
        done
    }
    /// The fabric (shared) and the executor (mutable) at once, e.g. to rebuild spatial indexes.
    /// Changes whenever the fabric may have been written without change stamps (`fabric_mut`,
    /// swaps). Consumers of change stamps (the GPU mirror, M8a) start over when it moves.
    pub fn host_epoch(&self) -> u64 {
        self.host_epoch
    }
    pub fn parts_mut(&mut self) -> (&Fabric, &mut Executor) {
        (&self.fabric, &mut self.exec)
    }
    pub fn executor_mut(&mut self) -> &mut Executor {
        &mut self.exec
    }
    pub fn executor(&self) -> &Executor {
        &self.exec
    }
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn threads(&self) -> usize {
        self.pool.threads()
    }
    /// Structural commands for the next sync point.
    /// This frame's commands of type `command` (valid until the next `run_frame`).
    pub fn stream(&self, command: u32) -> Option<&crate::CommandStream> {
        self.exec.stream(command)
    }

    pub fn commands(&mut self) -> &mut Commands {
        &mut self.commands
    }

    // ---- asset blobs (A0), stored in the fabric (spec 09 §4.4) ---------------------------------
    /// The schema id of asset type `name`.
    pub fn asset_type(&self, name: &str) -> Option<u32> {
        let s = self.fabric.schema();
        s.find_component(name).filter(|&c| s.is_asset(c))
    }

    /// Uploads a blob of asset type `asset` (whole elements, C layout) into the fabric; jobs read
    /// it through `Asset<T>` from the next frame on, the GPU mirror after its next sync.
    pub fn add_asset(&mut self, asset: u32, bytes: &[u8]) -> Result<u32, crate::ExecError> {
        self.fabric_mut().add_asset(asset, bytes).map_err(|e| crate::ExecError::Asset(format!("{e:?}")))
    }

    /// Replaces blob `id` of asset type `asset`.
    pub fn set_asset(&mut self, asset: u32, id: u32, bytes: &[u8]) -> Result<(), crate::ExecError> {
        self.fabric_mut().set_asset(asset, id, bytes).map_err(|e| crate::ExecError::Asset(format!("{e:?}")))
    }

    /// Replaces blob `id` of asset type `asset` without a host write (tuning, spec 10 §4): the jobs
    /// that read the type rebind next frame, nothing else is rebuilt and the GPU mirror does not
    /// sync fully (it keeps its copy of the blob until its next full sync).
    pub fn update_asset(&mut self, asset: u32, id: u32, bytes: &[u8]) -> Result<(), crate::ExecError> {
        self.fabric.set_asset(asset, id, bytes).map_err(|e| crate::ExecError::Asset(format!("{e:?}")))
    }

    /// Uploads `elems` as a blob of asset type `name`; `T` must have its C layout.
    pub fn add_asset_of<T: Copy>(&mut self, name: &str, elems: &[T]) -> Result<u32, crate::ExecError> {
        let a = self.asset_type(name).ok_or_else(|| crate::ExecError::Asset(format!("no asset type {name}")))?;
        let stride = self.fabric.asset_stride(a);
        if size_of::<T>() != stride {
            return Err(crate::ExecError::Asset(format!("{name}: elements are {stride} bytes, not {}", size_of::<T>())));
        }
        let bytes = unsafe { std::slice::from_raw_parts(elems.as_ptr() as *const u8, size_of_val(elems)) };
        self.add_asset(a, bytes)
    }

    /// Uploads a clip of animation channel `path`: keys `(time, value)` sorted by time; `T` has the
    /// field's size. The clip id goes into `Animator_<C>_<f>.clip` / `Track_<C>_<f>.clip`.
    pub fn add_clip<T: Copy>(&mut self, path: &str, keys: &[(f32, T)]) -> Result<u32, crate::ExecError> {
        let keys: Vec<(f32, T, u32)> = keys.iter().map(|&(t, v)| (t, v, 0)).collect();
        self.add_clip_events(path, &keys)
    }

    /// Like `add_clip`, with an event id per key (0: none).
    pub fn add_clip_events<T: Copy>(&mut self, path: &str, keys: &[(f32, T, u32)]) -> Result<u32, crate::ExecError> {
        let (asset, bytes) = self.exec.clip_bytes(path, keys)?;
        self.add_asset(asset, &bytes)
    }

    /// Runs one frame: every phase's levels in parallel, a sync point after each phase.
    /// Hot swap (M5a): replaces the executor (and, for a config reload, the fabric) after
    /// solving the new plan. Transactional: if the plan does not solve, nothing changes. The new
    /// executor adopts the uniform values of the old one; queued host commands are dropped when
    /// the fabric changes (component ids may differ); detectors see every page once.
    pub fn swap(&mut self, fabric: Option<Fabric>, exec: Executor, opts: &SolveOptions) -> Result<(), Vec<String>> {
        let changed = fabric.is_some();
        let prepared = self.prepare_swap(exec, opts)?;
        if let Some(f) = fabric {
            self.fabric = f;
        }
        self.commit_swap(prepared, changed);
        Ok(())
    }

    /// First half of a swap (M5c): solves the plan for `exec`. Changes nothing; dropping the
    /// result abandons the swap. Lets a host migrate the fabric in place between the two halves.
    pub fn prepare_swap(&self, exec: Executor, opts: &SolveOptions) -> Result<PreparedSwap, Vec<String>> {
        let solved = solve(&exec, opts)?;
        Ok(PreparedSwap { exec, plan: solved.plan, warnings: solved.warnings })
    }

    /// Second half of a swap; cannot fail. `schema_changed`: the fabric now has another schema
    /// (migrated in place or replaced), so queued host commands are dropped (component ids may
    /// differ). Uniforms carry over, detectors see every page once.
    pub fn commit_swap(&mut self, p: PreparedSwap, schema_changed: bool) {
        let mut exec = p.exec;
        exec.adopt_uniforms(&self.exec);
        if schema_changed {
            self.commands = Commands::default();
        }
        self.exec = exec;
        self.plan = p.plan;
        self.orphan_cmd = None;
        self.release_cmd = None;
        self.warnings = p.warnings;
        self.exec.advance_tick();
        let end = self.fabric.id_page_end();
        self.exec.mark_all_changed(end);
        self.host_dirty = true;
        self.host_epoch += 1;
    }

    /// Sets how often phase `phase` runs per frame (substeps, spec 08 §4.1). Phases planned with
    /// one iteration may not repeat if their jobs record commands (checked at solve time), so
    /// only phases that were solved as repeated can change their count.
    pub fn set_repeat(&mut self, phase: &str, n: u32) -> Result<(), String> {
        let p = self.plan.phases.iter_mut().find(|p| p.name == phase).ok_or_else(|| format!("no phase \"{phase}\""))?;
        if p.repeat <= 1 {
            return Err(format!("phase \"{phase}\" is not a repeated phase (pipeline repeat)"));
        }
        if n == 0 {
            return Err("a repeated phase runs at least once".into());
        }
        p.repeat = n;
        Ok(())
    }

    /// Marks instances `ids` as changed in component `comp` for `[Changed]` detectors (host
    /// writes through `fabric_mut` are not tracked otherwise).
    pub fn mark_changed(&mut self, comp: u32, ids: std::ops::Range<u32>) {
        let end = self.fabric.id_page_end();
        self.exec.mark_changed(comp, ids, end);
    }

    /// Structural commands gathered from jobs (`self.world`) join the host's.
    fn take_world(&mut self) {
        for i in 0..self.world.len() {
            let c = self.world[i];
            match c {
                WorldCommand::Despawn(h) => self.commands.despawns.push(h),
                WorldCommand::Remove(h, comp) => self.commands.removes.push((h, comp)),
                WorldCommand::Add(h, comp, p) => self.commands.adds.push((h, comp, p)),
                WorldCommand::Push(h, comp, p) => self.commands.lists.push((h, comp, ListOp::Push(p))),
                WorldCommand::Clear(h, comp) => self.commands.lists.push((h, comp, ListOp::Clear)),
                WorldCommand::RemoveAt(h, comp, k) => self.commands.lists.push((h, comp, ListOp::RemoveAt(k))),
                WorldCommand::Spawn(p) => self.commands.job_spawns.push((p, NO_TEMPLATE)),
                WorldCommand::SpawnTemplate(t) => {
                    // an unknown template keeps its provisional number and spawns nothing
                    let p = self.game.templates.get(t as usize).map_or(se_fabric::PATTERN_NONE, |x| x.pattern);
                    self.commands.job_spawns.push((p, t));
                }
                WorldCommand::Set(h, field, p) => self.commands.sets.push((h, field, p)),
                WorldCommand::Attach(child, parent, r) => self.commands.links.push((child, parent, r)),
            }
        }
    }

    /// Runs the sync-phase jobs on this sync point's `Orphaned` commands (spec 14 P3): the
    /// relation policy records cascaded despawns and detaches, which join the queue.
    fn run_relation_policy(&mut self, st: &mut FrameStats) {
        if let Some((c, stride, ..)) = self.orphan_cmd {
            st.orphans += (self.orphans.len() / stride) as u32;
            self.exec.post_commands(c, &self.orphans, &self.fabric);
            self.orphans.clear();
        }
        if let Some((c, stride, ..)) = self.release_cmd {
            st.released += (self.releases.len() / stride) as u32;
            self.exec.post_commands(c, &self.releases, &self.fabric);
            self.releases.clear();
        }
        self.exec.advance_tick();
        self.work.clear();
        for k in 0..self.plan.sync.len() {
            let j = self.plan.sync[k];
            let n = self.exec.prepare(j, &self.fabric);
            self.work.extend((0..n as u32).map(|b| (j, b)));
        }
        if !self.work.is_empty() {
            self.run_level(st, false);
        }
        self.world.clear();
        st.world_overflow += self.exec.gather_world_more(self.plan.sync.iter().copied(), &mut self.world);
        self.take_world();
    }

    /// A child of a despawning parent under relation `ri`: an `Orphaned` record for the policy
    /// job, or (without it) the relation's policy applied here.
    fn orphan(&mut self, c: Handle, ri: usize, r: &crate::game::Relation, end: u32) {
        match self.orphan_cmd {
            Some((_, stride, key, rel)) => {
                let at = self.orphans.len();
                self.orphans.resize(at + stride, 0);
                self.orphans[at + key..at + key + 8].copy_from_slice(&c.0.to_ne_bytes());
                self.orphans[at + rel..at + rel + 4].copy_from_slice(&(ri as u32).to_ne_bytes());
            }
            None => self.drop_child(c, r, end),
        }
    }

    /// The relation policy job's command (spec 14 P3), if a sync-phase job consumes `Orphaned`.
    fn resolve_sync(&mut self) {
        self.orphan_cmd = self.sync_command("Orphaned", "relation");
        self.release_cmd = self.sync_command("Released", "pattern");
        for (cmd, buf) in [(self.orphan_cmd, &mut self.orphans), (self.release_cmd, &mut self.releases)] {
            if let Some((_, stride, ..)) = cmd {
                buf.reserve(256 * stride);
            }
        }
        self.releasing.reserve(256);
    }

    /// A command a sync-phase job consumes: (type, stride, target offset, offset of `field`).
    fn sync_command(&self, name: &str, field: &str) -> Option<(u32, usize, usize, usize)> {
        let c = self.exec.command_id(name)?;
        if !self.plan.sync.iter().any(|&j| self.exec.job(j).queue.as_ref().is_some_and(|q| q.command == c)) {
            return None;
        }
        let l = &self.exec.stream(c)?.layout;
        let off = l.fields.iter().find(|f| f.0 == field)?.1;
        Some((c, l.stride, l.key?, off))
    }

    pub fn run_frame(&mut self, dt: f32) -> Result<FrameStats, FabricError> {
        if self.orphan_cmd.is_none() && self.release_cmd.is_none() && !self.plan.sync.is_empty() {
            self.resolve_sync();
        }
        let mut st = FrameStats::default();
        // clock control (spec 14 P1): the engine's ClockControl as jobs and the host left it
        if let Some((id, f)) = self.clock_control {
            let fab = &self.fabric;
            let mut scale = [1.0f32; 16];
            for (g, fr) in f[..4].iter().enumerate() {
                if let Some(v) = fab.read::<[f32; 4]>(id, *fr) {
                    scale[g * 4..g * 4 + 4].copy_from_slice(&v);
                }
            }
            let paused = fab.read::<u32>(id, f[4]).unwrap_or(0);
            let n = self.clocks.count();
            for (c, &sc) in scale.iter().enumerate().take(n).skip(1) {
                if sc >= 0.0 && sc.is_finite() {
                    self.clocks.set_scale(c as u8, sc);
                }
                self.clocks.set_paused(c as u8, paused >> c & 1 != 0);
            }
        }
        // clocks (spec 09 §3): every clock's step from the host's; each phase sees its own
        self.clocks.advance(dt);
        let (clock_dt, clock_time) = self.clocks.table();
        let base = Frame { dt, index: self.frame_index, step: 0, steps: 1, clock: 0, time: clock_time[0], clock_dt, clock_time };
        if self.host_dirty {
            self.exec.invalidate_colors(); // handles may have been retargeted
        }
        self.exec.clear_streams();
        self.frame_index = self.frame_index.wrapping_add(1);
        for pi in 0..self.plan.phases.len() {
            let c = self.plan.phases[pi].clock as usize;
            if clock_dt[c] <= 0.0 {
                st.phases_skipped += 1; // paused: the phase's world stands still
                continue;
            }
            let frame = Frame { dt: clock_dt[c], clock: c as u32, time: clock_time[c], ..base };
            self.exec.set_frame(frame);
            let phase_t0 = std::time::Instant::now();
            // spatial indexes the phase queries, as of the last sync point (M6a); first the cell
            // jobs of the indexes that will be rebuilt or updated (spec 14 S4: the cells come from
            // Slang)
            if !self.plan.spatial.is_empty() {
                self.cell_jobs.clear();
                for k in 0..self.plan.spatial.len() {
                    let j = self.plan.spatial[k];
                    let jobs = self.plan.phases[pi].levels.iter().flatten().copied();
                    if let Some(d) = self.exec.cell_job_domain(j)
                        && self.exec.index_needs_cells(jobs, d, &self.fabric, self.host_dirty)
                    {
                        self.cell_jobs.push(j);
                    }
                }
                if !self.cell_jobs.is_empty() {
                    self.exec.advance_tick();
                    self.work.clear();
                    for k in 0..self.cell_jobs.len() {
                        let j = self.cell_jobs[k];
                        let n = self.exec.prepare(j, &self.fabric);
                        self.work.extend((0..n as u32).map(|b| (j, b)));
                    }
                    if !self.work.is_empty() {
                        self.run_level(&mut st, false);
                    }
                }
            }
            let pool = &self.pool;
            let par = |task: &(dyn Fn(usize) + Sync)| pool.run(task);
            let jobs = self.plan.phases[pi].levels.iter().flatten().copied();
            st.spatial += self.exec.build_indexes_par(jobs, &self.fabric, pool.threads(), Some(&par), self.host_dirty);
            self.host_dirty = false;
            // repeated phases (substeps, spec 08 §4.1): the levels run `repeat` times, jobs see
            // the iteration in Frame.step / Frame.steps; one sync point after the last
            let steps = self.plan.phases[pi].repeat.max(1);
            for step in 0..steps {
                if steps > 1 {
                    self.exec.set_frame(Frame { step, steps, ..frame });
                }
                for li in 0..self.plan.phases[pi].levels.len() {
                    self.exec.advance_tick();
                    self.prepared.clear();
                    let mut colored = false;
                    for &j in &self.plan.phases[pi].levels[li] {
                        let n = self.exec.prepare(j, &self.fabric);
                        self.prepared.push((j, n as u32));
                        colored |= self.exec.color_ranges(j).is_some();
                    }
                    // [Colored] jobs (spec 08 §4.2): one sub-level per graph color, the other jobs of
                    // the level run with the first color; the overflow color runs sequentially
                    let colors = if colored { MAX_COLORS } else { 1 };
                    for c in 0..colors {
                        self.work.clear();
                        for &(j, n) in &self.prepared {
                            match self.exec.color_ranges(j) {
                                Some(r) => self.work.extend((r[c]..r[c + 1]).map(|b| (j, b))),
                                None if c == 0 => self.work.extend((0..n).map(|b| (j, b))),
                                None => {}
                            }
                        }
                        if self.work.is_empty() {
                            continue;
                        }
                        st.levels += 1;
                        let tl = std::time::Instant::now();
                        let nb = self.work.len();
                        self.run_level(&mut st, colored && c == MAX_COLORS - 1);
                        if self.trace_levels {
                            let names: Vec<&str> = self.prepared.iter().map(|&(j, _)| self.exec.job(j).name()).collect();
                            eprintln!("TRACE {pi} {li} {c} {nb} {:.1} {}", tl.elapsed().as_secs_f64() * 1e6, names.join(","));
                        }
                    }
                }
            }
            if steps > 1 {
                self.exec.set_frame(frame);
            }
            // structural commands recorded by this phase's jobs join the host's
            self.world.clear();
            st.world_overflow += self.exec.gather_world(self.plan.phases[pi].levels.iter().flatten().copied(), &mut self.world);
            self.take_world();
            self.exec.advance_tick();
            self.sync_point(&mut st)?;
            // typed command buffers of this phase reach later phases (and the host) after it
            let pool = &self.pool;
            let par = |task: &(dyn Fn(usize) + Sync)| pool.run(task);
            let jobs = self.plan.phases[pi].levels.iter().flatten().copied();
            let g = self.exec.gather_commands_par(jobs, &self.fabric, Some((&par, pool.threads())));
            st.records += g.records;
            st.records_overflow += g.overflow;
            if pi < st.phase_us.len() {
                st.phase_us[pi] = phase_t0.elapsed().as_micros() as u32;
            }
        }
        st.records_stale = self.exec.command_streams().map(|s| s.stale()).sum();
        Ok(st)
    }

    /// Runs `self.work` on the pool; `sequential`: in order on one worker (overflow color).
    fn run_level(&mut self, st: &mut FrameStats, sequential: bool) {
        let n = self.work.len();
        let w_count = if sequential { 1 } else { self.pool.threads().min(n) };
        for (w, r) in self.ranges.iter().enumerate() {
            let (a, b) = if w < w_count { (w * n / w_count, (w + 1) * n / w_count) } else { (0, 0) };
            r.head.store(a, Ordering::Relaxed);
            r.end.store(b, Ordering::Relaxed);
        }
        let direct = AtomicU32::new(0);
        let indexed = AtomicU32::new(0);
        let stolen = AtomicU32::new(0);
        let (exec, work, ranges) = (&self.exec, &self.work, &self.ranges);
        let run = |w: usize| {
            let (mut d, mut x, mut s) = (0, 0, 0);
            // own range first, then steal from the others
            for k in 0..ranges.len() {
                let v = (w + k) % ranges.len();
                let r = &ranges[v];
                loop {
                    let i = r.head.fetch_add(1, Ordering::Relaxed);
                    if i >= r.end.load(Ordering::Relaxed) {
                        break;
                    }
                    let (j, b) = work[i];
                    // Safety: prepared this frame; the plan puts only non-conflicting jobs into
                    // a level, and batches of one job cover disjoint slots.
                    match unsafe { exec.dispatch_batch(j, b as usize) } {
                        BatchKind::Direct => d += 1,
                        BatchKind::Indexed => x += 1,
                        BatchKind::Masked => {}
                    }
                    if k > 0 {
                        s += 1;
                    }
                }
            }
            direct.fetch_add(d, Ordering::Relaxed);
            indexed.fetch_add(x, Ordering::Relaxed);
            stolen.fetch_add(s, Ordering::Relaxed);
        };
        if w_count <= 1 {
            run(0);
        } else {
            self.pool.run(&run);
        }
        st.batches += n as u32;
        let (d, x) = (direct.load(Ordering::Relaxed), indexed.load(Ordering::Relaxed));
        st.direct += d;
        st.indexed += x;
        st.masked += n as u32 - d - x;
        st.stolen += stolen.load(Ordering::Relaxed);
    }

    fn sync_point(&mut self, st: &mut FrameStats) -> Result<(), FabricError> {
        st.sync_points += 1;
        if self.commands.is_empty() {
            return Ok(());
        }
        // despawns; relations may queue cascaded ones while we go (spec 10 §8.2): their policy
        // job runs on the orphaned children, round after round until nothing more cascades
        let mut i = 0;
        loop {
            while i < self.commands.despawns.len() {
                let h = self.commands.despawns[i];
                i += 1;
                if !self.fabric.is_alive(h) {
                    continue;
                }
                let p = self.fabric.pattern_of(h.id());
                if self.game.is_protected(p) {
                    st.scope_despawn_ignored += 1;
                    continue;
                }
                self.unlink_despawned(h)?;
                if self.game.pool(p).is_some() {
                    if !self.post_release(h) {
                        self.pool_release(h)?;
                    }
                    st.despawned += 1;
                } else if self.fabric.despawn(h)? {
                    st.despawned += 1;
                }
            }
            if self.orphans.is_empty() && self.releases.is_empty() {
                break;
            }
            self.run_relation_policy(st);
        }
        for i in 0..self.commands.removes.len() {
            let (h, c) = self.commands.removes[i];
            if self.fabric.remove_component(h, c)? {
                st.removed += 1;
            }
        }
        let page_end = |f: &Fabric| f.id_page_end();
        // spawns recorded by jobs, before the commands that name them by provisional handle
        self.spawned.clear();
        let mut i = 0;
        while i < self.commands.job_spawns.len() {
            let (p, t) = self.commands.job_spawns[i];
            let mut k = i + 1;
            while k < self.commands.job_spawns.len() && self.commands.job_spawns[k] == (p, t) {
                k += 1;
            }
            self.spawn_of(p, t, (k - i) as u32, true, st)?;
            i = k;
        }
        let spawned = &self.spawned;
        let real = |h: Handle| {
            if h.id() == crate::PROVISIONAL_ID { spawned.get(h.generation() as usize).copied().unwrap_or(Handle::NULL) } else { h }
        };
        for a in &mut self.commands.adds {
            a.0 = real(a.0);
        }
        for l in &mut self.commands.lists {
            l.0 = real(l.0);
        }
        for x in &mut self.commands.sets {
            x.0 = real(x.0);
        }
        for x in &mut self.commands.links {
            x.0 = real(x.0);
            x.1 = real(x.1);
        }
        // handles in values (InstanceRef fields set or pushed in the frame that spawned their
        // instance, e.g. a prefab's parts naming each other, spec 14 K4): every 2-word value whose
        // low word is the provisional id
        if !self.spawned.is_empty() {
            let (spawned, payload) = (&self.spawned, self.exec.payload_mut());
            let mut resolve = |(at, n): (u32, u32)| {
                if !n.is_multiple_of(2) {
                    return;
                }
                for k in (at as usize..(at + n) as usize).step_by(2) {
                    if k + 1 < payload.len() && payload[k] == crate::PROVISIONAL_ID {
                        let h = spawned.get(payload[k + 1] as usize).copied().unwrap_or(Handle::NULL);
                        payload[k] = h.0 as u32;
                        payload[k + 1] = (h.0 >> 32) as u32;
                    }
                }
            };
            for x in &self.commands.sets {
                resolve(x.2);
            }
            for l in &self.commands.lists {
                if let ListOp::Push(Some(v)) = l.2 {
                    resolve(v);
                }
            }
        }
        for i in 0..self.commands.adds.len() {
            let (h, c, value) = self.commands.adds[i];
            // add_value on a component the instance already has (e.g. a non-optional component of a
            // job spawn) only sets the value
            let present = self.fabric.is_alive(h) && self.fabric.has(h.id(), c);
            if !present && self.fabric.add_component(h, c)? {
                st.added += 1;
                self.exec.mark_changed(c, h.id()..h.id() + 1, page_end(&self.fabric));
            }
            // a value (WorldCommands.add_value) is set whenever the instance has the component
            if let Some((at, n)) = value
                && self.fabric.is_alive(h)
                && self.fabric.has(h.id(), c)
            {
                write_value(&mut self.fabric, h.id(), c, &self.exec.payload()[at as usize..(at + n) as usize]);
                self.exec.mark_changed(c, h.id()..h.id() + 1, page_end(&self.fabric));
            }
        }
        // field sets (spawn overrides), in record order after additions
        for i in 0..self.commands.sets.len() {
            let (h, field, (at, n)) = self.commands.sets[i];
            let Some(fr) = field_ref(&self.fabric, field) else { continue };
            if !self.fabric.is_alive(h) || n as usize * 4 < fr.size as usize {
                continue;
            }
            let words = &self.exec.payload()[at as usize..(at + n) as usize];
            let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 4) };
            if write_bytes(&mut self.fabric, h.id(), fr, bytes) {
                self.exec.mark_changed(fr.comp, h.id()..h.id() + 1, page_end(&self.fabric));
                st.sets += 1;
            }
        }
        // relation changes, in record order
        for i in 0..self.commands.links.len() {
            let (child, parent, r) = self.commands.links[i];
            self.link(child, parent, r, st)?;
        }
        // list operations (LookupN), in record order, after additions so a new list can be filled
        for i in 0..self.commands.lists.len() {
            let (h, c, op) = self.commands.lists[i];
            if !self.fabric.is_alive(h) {
                continue;
            }
            let id = h.id();
            let done = match op {
                ListOp::Push(value) => match self.fabric.list_push(id, c)? {
                    Some(k) => {
                        if let Some((at, n)) = value {
                            write_element(&mut self.fabric, id, c, k, &self.exec.payload()[at as usize..(at + n) as usize]);
                        }
                        true
                    }
                    None => false,
                },
                ListOp::Clear => self.fabric.list_clear(id, c),
                ListOp::RemoveAt(k) => self.fabric.list_remove(id, c, k),
            };
            if done {
                st.list_ops += 1;
                self.exec.mark_changed(c, id..id + 1, page_end(&self.fabric));
            }
        }
        for i in 0..self.commands.spawns.len() {
            let (p, c) = self.commands.spawns[i];
            self.spawn_of(p, NO_TEMPLATE, c, false, st)?;
        }
        // released pooled instances become spares once their inactive values are written
        for k in 0..self.releasing.len() {
            let id = self.releasing[k];
            let p = self.fabric.pattern_of(id);
            self.pool_free[p as usize].push(id);
        }
        self.releasing.clear();
        self.commands.despawns.clear();
        self.commands.removes.clear();
        self.commands.adds.clear();
        self.commands.lists.clear();
        self.commands.spawns.clear();
        self.commands.job_spawns.clear();
        self.commands.sets.clear();
        self.commands.links.clear();
        Ok(())
    }

    /// Spawns `n` instances of pattern `p` (from template `t` unless `NO_TEMPLATE`): taken from
    /// the pool if `p` is pooled, else spawned. `record`: push their handles to `spawned` (job
    /// spawns, numbered by provisional handles; NULL for spawns that could not happen).
    fn spawn_of(&mut self, p: u16, t: u32, n: u32, record: bool, st: &mut FrameStats) -> Result<(), FabricError> {
        let page_end = |f: &Fabric| f.id_page_end();
        if p == se_fabric::PATTERN_NONE || (p as u32) >= self.fabric.schema().pattern_count() {
            if record {
                for _ in 0..n {
                    self.spawned.push(Handle::NULL);
                }
            }
            return Ok(());
        }
        if self.game.pool(p).is_some() {
            for _ in 0..n {
                match self.pool_acquire(p, st)? {
                    Some(id) => {
                        self.apply_template(t, id);
                        self.mark_spawned(p, id..id + 1);
                        st.spawned += 1;
                        if record {
                            self.spawned.push(self.fabric.handle(id));
                        }
                    }
                    None if record => self.spawned.push(Handle::NULL),
                    None => {}
                }
            }
            return Ok(());
        }
        self.spawn_runs.clear();
        let runs = &mut self.spawn_runs;
        st.spawned += self.fabric.spawn(p, n, |r| runs.push(r))?;
        for r in 0..self.spawn_runs.len() {
            let run = self.spawn_runs[r].clone();
            for id in run.clone() {
                self.apply_template(t, id);
                if record {
                    self.spawned.push(self.fabric.handle(id));
                }
            }
            // spawned instances count as changed for detectors watching their components
            let comps = self.fabric.schema().pattern(p).comp_count;
            for c in 0..comps as usize {
                let e = self.fabric.schema().pattern_entries(p).nth(c).unwrap();
                if !e.optional() {
                    self.exec.mark_changed(e.comp, run.clone(), page_end(&self.fabric));
                }
            }
        }
        Ok(())
    }

    /// Stamps every required component of pattern `p` over `ids` as changed.
    fn mark_spawned(&mut self, p: u16, ids: std::ops::Range<u32>) {
        let end = self.fabric.id_page_end();
        let comps = self.fabric.schema().pattern(p).comp_count;
        for c in 0..comps as usize {
            let e = self.fabric.schema().pattern_entries(p).nth(c).unwrap();
            if !e.optional() {
                self.exec.mark_changed(e.comp, ids.clone(), end);
            }
        }
    }

    // ---- pooled patterns (spec 10 §6.2) ---------------------------------------------------------
    /// Spawns `n` instances of pooled pattern `p`, inactive, into its free list.
    fn pool_grow(&mut self, p: u16, n: u32) -> Result<(), FabricError> {
        if n == 0 {
            return Ok(());
        }
        self.spawn_runs.clear();
        let runs = &mut self.spawn_runs;
        self.fabric.spawn(p, n, |r| runs.push(r))?;
        for r in 0..self.spawn_runs.len() {
            // pushed in reverse, so the lowest ids are reused first
            for id in self.spawn_runs[r].clone().rev() {
                self.deactivate(id)?;
                self.pool_free[p as usize].push(id);
            }
        }
        self.pool_free[p as usize][..].sort_unstable_by(|a, b| b.cmp(a));
        self.pool_total[p as usize] += n;
        Ok(())
    }

    /// A free instance of pooled pattern `p`, active and reset to the schema defaults; the pool
    /// grows when empty. None at the pool's max.
    fn pool_acquire(&mut self, p: u16, st: &mut FrameStats) -> Result<Option<u32>, FabricError> {
        if self.pool_free[p as usize].is_empty() {
            let spec = self.game.pool(p).unwrap();
            let n = spec.grow.max(1).min(spec.max.saturating_sub(self.pool_total[p as usize]));
            if n == 0 {
                st.pool_exhausted += 1;
                return Ok(None);
            }
            self.pool_grow(p, n)?;
            st.pool_grown += n;
        }
        let id = self.pool_free[p as usize].pop().unwrap();
        if let Some(c) = self.game.inactive {
            let h = self.fabric.handle(id);
            self.fabric.remove_component(h, c)?;
        }
        self.fabric.reset_defaults(id);
        Ok(Some(id))
    }

    /// Returns a live pooled instance to its pool: inactive, the inactive values written, a new
    /// generation (handles to it go stale).
    /// Writes template `t`'s values into `id`: from its fabric blob (spec 14 P4) when the
    /// templates are uploaded, otherwise from the host's table.
    fn apply_template(&mut self, t: u32, id: u32) {
        if t == NO_TEMPLATE {
            return;
        }
        if let Some(c) = self.game.template_values
            && crate::game::apply_rows(&mut self.fabric, c, t, id)
        {
            return;
        }
        if let Some(tp) = self.game.templates.get(t as usize) {
            tp.apply(&mut self.fabric, id);
        }
    }

    /// Releases a pooled instance through the pool release job (spec 14 P4): the generation is
    /// bumped now (old handles go stale), the job tags it inactive and writes the inactive values
    /// at this sync point, and it joins the free list at the end of the sync point.
    fn post_release(&mut self, h: Handle) -> bool {
        let Some((_, stride, key, pat)) = self.release_cmd else { return false };
        let id = h.id();
        let p = self.fabric.pattern_of(id);
        self.fabric.bump_generation(id);
        let h = self.fabric.handle(id);
        let at = self.releases.len();
        self.releases.resize(at + stride, 0);
        self.releases[at + key..at + key + 8].copy_from_slice(&h.0.to_ne_bytes());
        self.releases[at + pat..at + pat + 4].copy_from_slice(&(p as u32).to_ne_bytes());
        self.releasing.push(id);
        true
    }

    fn pool_release(&mut self, h: Handle) -> Result<(), FabricError> {
        let id = h.id();
        let p = self.fabric.pattern_of(id);
        self.deactivate(id)?;
        self.fabric.bump_generation(id);
        self.pool_free[p as usize].push(id);
        Ok(())
    }

    fn deactivate(&mut self, id: u32) -> Result<(), FabricError> {
        let p = self.fabric.pattern_of(id);
        if let Some(c) = self.game.inactive {
            let h = self.fabric.handle(id);
            self.fabric.add_component(h, c)?;
        }
        let end = self.fabric.id_page_end();
        if let Some(spec) = self.game.pools.get(p as usize).and_then(Option::as_ref) {
            spec.inactive.apply(&mut self.fabric, id);
            for c in spec.inactive.components() {
                self.exec.mark_changed(c, id..id + 1, end);
            }
        }
        Ok(())
    }

    // ---- relations (spec 10 §8.2) ----------------------------------------------------------------
    /// Before `h` is despawned: it leaves its parents' lists, and its children are despawned
    /// (cascade) or detached.
    fn unlink_despawned(&mut self, h: Handle) -> Result<(), FabricError> {
        let id = h.id();
        let end = self.fabric.id_page_end();
        for ri in 0..self.game.relations.len() {
            let r = self.game.relations[ri];
            if self.fabric.has(id, r.child.comp) {
                let parent = read_handle(&self.fabric, id, r.child);
                if parent != h && self.fabric.is_alive(parent) {
                    self.unlink_parent_side(parent, h, &r);
                }
            }
            if let Some(list) = r.parent_list
                && self.fabric.has(id, list.comp)
            {
                let n = self.fabric.get(id, list).map_or(0, |b| b.len() / 8);
                for k in 0..n {
                    let c = self.fabric.get(id, list).map(|b| Handle(u64::from_ne_bytes(b[k * 8..k * 8 + 8].try_into().unwrap())));
                    let Some(c) = c.filter(|&c| c != h && self.fabric.is_alive(c)) else { continue };
                    self.orphan(c, ri, &r, end);
                }
            }
            if let Some(one) = r.parent_one
                && self.fabric.has(id, one.comp)
            {
                let c = read_handle(&self.fabric, id, one);
                if c != h && self.fabric.is_alive(c) {
                    self.orphan(c, ri, &r, end);
                }
            }
        }
        Ok(())
    }

    fn drop_child(&mut self, c: Handle, r: &crate::game::Relation, end: u32) {
        if r.cascade {
            self.commands.despawns.push(c);
        } else if write_bytes(&mut self.fabric, c.id(), r.child, &Handle::NULL.0.to_ne_bytes()) {
            self.exec.mark_changed(r.child.comp, c.id()..c.id() + 1, end);
        }
    }

    /// Removes `child` from `parent`'s side of relation `r`.
    fn unlink_parent_side(&mut self, parent: Handle, child: Handle, r: &crate::game::Relation) {
        let (pid, end) = (parent.id(), self.fabric.id_page_end());
        if let Some(list) = r.parent_list {
            let k = self.fabric.get(pid, list).and_then(|b| b.as_chunks::<8>().0.iter().position(|c| u64::from_ne_bytes(*c) == child.0));
            if let Some(k) = k
                && self.fabric.list_remove(pid, list.comp, k as u32)
            {
                self.exec.mark_changed(list.comp, pid..pid + 1, end);
            }
        }
        if let Some(one) = r.parent_one
            && read_handle(&self.fabric, pid, one) == child
            && write_bytes(&mut self.fabric, pid, one, &Handle::NULL.0.to_ne_bytes())
        {
            self.exec.mark_changed(one.comp, pid..pid + 1, end);
        }
    }

    /// Attaches `child` to `parent` under relation `r`, or detaches it (`parent` NULL).
    fn link(&mut self, child: Handle, parent: Handle, r: u32, st: &mut FrameStats) -> Result<(), FabricError> {
        let Some(&rel) = self.game.relations.get(r as usize) else { return Ok(()) };
        let cid = child.id();
        if !self.fabric.is_alive(child) || !self.fabric.has(cid, rel.child.comp) {
            return Ok(());
        }
        let end = self.fabric.id_page_end();
        let old = read_handle(&self.fabric, cid, rel.child);
        if old == parent {
            return Ok(());
        }
        if self.fabric.is_alive(old) {
            self.unlink_parent_side(old, child, &rel);
        }
        let attach = self.fabric.is_alive(parent);
        if attach {
            let pid = parent.id();
            if let Some(one) = rel.parent_one
                && self.fabric.has(pid, one.comp)
            {
                // 1:1: the parent's previous child leaves
                let prev = read_handle(&self.fabric, pid, one);
                if prev != child
                    && self.fabric.is_alive(prev)
                    && write_bytes(&mut self.fabric, prev.id(), rel.child, &Handle::NULL.0.to_ne_bytes())
                {
                    self.exec.mark_changed(rel.child.comp, prev.id()..prev.id() + 1, end);
                }
                write_bytes(&mut self.fabric, pid, one, &child.0.to_ne_bytes());
                self.exec.mark_changed(one.comp, pid..pid + 1, end);
            }
            if let Some(list) = rel.parent_list
                && let Some(k) = self.fabric.list_push(pid, list.comp)?
            {
                if let Some(dst) = self.fabric.get_mut(pid, list)
                    && let Some(e) = dst.get_mut(k as usize * 8..k as usize * 8 + 8)
                {
                    e.copy_from_slice(&child.0.to_ne_bytes());
                }
                self.exec.mark_changed(list.comp, pid..pid + 1, end);
            }
        }
        let to = if attach { parent } else { Handle::NULL };
        write_bytes(&mut self.fabric, cid, rel.child, &to.0.to_ne_bytes());
        self.exec.mark_changed(rel.child.comp, cid..cid + 1, end);
        st.links += 1;
        Ok(())
    }
}

/// Copies a C-layout component value (WorldCommands payload words) into instance `id`.
fn write_value(f: &mut Fabric, id: u32, c: u32, words: &[u32]) {
    let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 4) };
    let n = f.schema().component(c).field_count as u32;
    let mut off = 0usize;
    for i in 0..n {
        let fd = f.schema().component_field(c, i);
        let Some(scalar) = se_fabric::Scalar::from_u8(fd.scalar) else { return };
        off = off.next_multiple_of(scalar.size());
        let fr = se_fabric::FieldRef { comp: c, index: i as u16, size: fd.size, scalar, lanes: fd.lanes };
        if let Some(dst) = f.get_mut(id, fr) {
            // LinearN: the value initializes every element
            for e in dst.chunks_exact_mut(fd.size as usize) {
                e.copy_from_slice(&bytes[off..off + fd.size as usize]);
            }
        }
        off += fd.size as usize;
    }
}

/// Copies a C-layout component value (payload words) into element `k` of a LookupN list.
fn write_element(f: &mut Fabric, id: u32, c: u32, k: u32, words: &[u32]) {
    let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 4) };
    let n = f.schema().component(c).field_count as u32;
    let mut off = 0usize;
    for i in 0..n {
        let fd = f.schema().component_field(c, i);
        let Some(scalar) = se_fabric::Scalar::from_u8(fd.scalar) else { return };
        off = off.next_multiple_of(scalar.size());
        let size = fd.size as usize;
        let fr = se_fabric::FieldRef { comp: c, index: i as u16, size: fd.size, scalar, lanes: fd.lanes };
        if let Some(dst) = f.get_mut(id, fr)
            && let Some(e) = dst.get_mut(k as usize * size..(k as usize + 1) * size)
        {
            e.copy_from_slice(&bytes[off..off + size]);
        }
        off += size;
    }
}
