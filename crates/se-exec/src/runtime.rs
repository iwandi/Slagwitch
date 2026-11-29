//! Frame loop (spec 03 §5, §6): phases → levels → batches on the worker pool, with a sync point
//! after every phase where queued structural commands are applied.
//!
//! **Affinity first**: a level's batches form one list; worker `w` owns the contiguous range
//! `[w·n/W, (w+1)·n/W)`. While the structure is unchanged the same worker runs the same blocks
//! every frame (they stay in its L2). Workers that finish early **steal** from the others'
//! ranges. No allocation per frame after warm-up.
use crate::plan::{Plan, SolveOptions, solve};
use crate::pool::{Pool, cpu_for, pin_current_thread};
use crate::{BatchKind, Executor, Frame, JobId, MAX_COLORS, WorldCommand};
use se_fabric::{Fabric, FabricError, Handle};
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
    /// Spawns recorded by jobs (WorldCommands.spawn), numbered by provisional handles.
    job_spawns: Vec<u16>,
}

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
    pub fn is_empty(&self) -> bool {
        self.despawns.is_empty()
            && self.spawns.is_empty()
            && self.job_spawns.is_empty()
            && self.adds.is_empty()
            && self.removes.is_empty()
            && self.lists.is_empty()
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
    /// Wall time of the first 8 phases, sync points included (µs).
    pub phase_us: [u32; 8],
    /// Phases skipped because their clock did not advance (paused, scale 0) (spec 09 §3).
    pub phases_skipped: u32,
    /// Clock changes requested by jobs this frame (applied at the next frame start), and those
    /// ignored (the real clock, unknown clocks, invalid scales) (TQ1).
    pub clock_requests: u32,
    pub clock_ignored: u32,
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
    /// Clock changes recorded by jobs, applied at the start of the next frame in record order.
    clock_ops: Vec<WorldCommand>,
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
            spawned: Vec::new(),
            trace_levels: std::env::var_os("SE_TRACE_LEVELS").is_some(),
            ranges,
            frame_index: 0,
            clocks: crate::Clocks::new(&solve_opts.clocks).map_err(|e| vec![e])?,
            clock_ops: Vec::new(),
            warnings: solved.warnings,
        })
    }

    pub fn fabric(&self) -> &Fabric {
        &self.fabric
    }
    /// Direct fabric access between frames (host-side setup, tests).
    /// Mutable fabric access for the host. Writes through it are not change-tracked, so the next
    /// frame rebuilds spatial indexes from scratch.
    /// The clocks (spec 09 §3): scale or pause them between frames.
    pub fn clocks(&self) -> &crate::Clocks {
        &self.clocks
    }

    pub fn clocks_mut(&mut self) -> &mut crate::Clocks {
        &mut self.clocks
    }

    pub fn fabric_mut(&mut self) -> &mut Fabric {
        self.host_dirty = true;
        self.host_epoch += 1;
        &mut self.fabric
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

    pub fn run_frame(&mut self, dt: f32) -> Result<FrameStats, FabricError> {
        let mut st = FrameStats::default();
        // clock changes jobs recorded last frame (TQ1), in record order: deterministic
        for i in 0..self.clock_ops.len() {
            let ok = |c: u32| c != crate::CLOCK_REAL as u32 && (c as usize) < self.clocks.count();
            match self.clock_ops[i] {
                WorldCommand::ClockScale(c, s) if ok(c) && s >= 0.0 && s.is_finite() => self.clocks.set_scale(c as u8, s),
                WorldCommand::ClockPause(c, p) if ok(c) => self.clocks.set_paused(c as u8, p),
                _ => st.clock_ignored += 1,
            }
        }
        self.clock_ops.clear();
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
            // spatial indexes the phase queries, as of the last sync point (M6a)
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
            for &c in &self.world {
                match c {
                    WorldCommand::Despawn(h) => self.commands.despawns.push(h),
                    WorldCommand::Remove(h, comp) => self.commands.removes.push((h, comp)),
                    WorldCommand::Add(h, comp, p) => self.commands.adds.push((h, comp, p)),
                    WorldCommand::Push(h, comp, p) => self.commands.lists.push((h, comp, ListOp::Push(p))),
                    WorldCommand::Clear(h, comp) => self.commands.lists.push((h, comp, ListOp::Clear)),
                    WorldCommand::RemoveAt(h, comp, k) => self.commands.lists.push((h, comp, ListOp::RemoveAt(k))),
                    WorldCommand::Spawn(p) => self.commands.job_spawns.push(p),
                    WorldCommand::ClockScale(..) | WorldCommand::ClockPause(..) => {
                        st.clock_requests += 1;
                        self.clock_ops.push(c);
                    }
                }
            }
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
        for i in 0..self.commands.despawns.len() {
            if self.fabric.despawn(self.commands.despawns[i])? {
                st.despawned += 1;
            }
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
            let p = self.commands.job_spawns[i];
            let mut k = i + 1;
            while k < self.commands.job_spawns.len() && self.commands.job_spawns[k] == p {
                k += 1;
            }
            self.spawn_runs.clear();
            let runs = &mut self.spawn_runs;
            st.spawned += self.fabric.spawn(p, (k - i) as u32, |r| runs.push(r))?;
            for r in 0..self.spawn_runs.len() {
                let run = self.spawn_runs[r].clone();
                for id in run.clone() {
                    self.spawned.push(self.fabric.handle(id));
                }
                let comps = self.fabric.schema().pattern(p).comp_count;
                for c in 0..comps as usize {
                    let e = self.fabric.schema().pattern_entries(p).nth(c).unwrap();
                    if !e.optional() {
                        self.exec.mark_changed(e.comp, run.clone(), page_end(&self.fabric));
                    }
                }
            }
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
            self.spawn_runs.clear();
            let runs = &mut self.spawn_runs;
            st.spawned += self.fabric.spawn(p, c, |r| runs.push(r))?;
            // spawned instances count as changed for detectors watching their components
            for r in 0..self.spawn_runs.len() {
                let run = self.spawn_runs[r].clone();
                let comps = self.fabric.schema().pattern(p).comp_count;
                for k in 0..comps as usize {
                    let e = self.fabric.schema().pattern_entries(p).nth(k).unwrap();
                    if !e.optional() {
                        self.exec.mark_changed(e.comp, run.clone(), page_end(&self.fabric));
                    }
                }
            }
        }
        self.commands.despawns.clear();
        self.commands.removes.clear();
        self.commands.adds.clear();
        self.commands.lists.clear();
        self.commands.spawns.clear();
        self.commands.job_spawns.clear();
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
