//! Slang-Eng execution, milestone M2: runs generated job entries over real fabric blocks.
//!
//! - **Segments** (spec 03 §2.2): id pages are walked in order. A page takes part when every
//!   required component (column components + `[With]`) has a block for it; its 256-slot mask is
//!   the AND of their presence bitmaps, minus `[Without]` components. Consecutive pages merge
//!   into one segment while every column component stays in the same block.
//! - **Batches** (03 §3): a segment is cut into whole pages (`[BatchBytes]`). A batch whose mask
//!   is all ones runs the `Direct` entry, otherwise `Masked`.
//! - **Indexed** (03 §2.2, M4): a page where some required component lives in a Lookup1 block
//!   joins an indexed segment instead. Its items are the ids present in every required
//!   component; per column component the glue writes the element index (`x<j>`: LF1 slot or
//!   Lookup1 position) and the id (`ids`). Consecutive pages share a segment while every column
//!   component stays in the same block; batches cut the item list.
//! - **Binding plans** (03 §3): per entry, a parameter-block template plus the offsets of every
//!   argument, resolved once from reflection. Dispatch copies the template, writes pointers and
//!   counts, and calls the entry. No name lookups, no allocation after warm-up.
//!
//! `prepare` (main thread) builds a job's batch list; `dispatch_batch` (any thread) runs one
//! batch. `run` does both on the calling thread. Parallel frames: `runtime`, `plan`, `pool`.
pub mod clock;
pub mod game;
pub mod pacing;
pub mod plan;
pub mod pool;
pub mod runtime;

pub use clock::{CLOCK_GAME, CLOCK_REAL, CLOCK_UI, CLOCK_WORLD, Clocks, MAX_CLOCKS};

use se_fabric::{BlockRef, Fabric, PAGE, PAGE_BITS, PageLoc};
use se_slang::abi::{ComputeFn, Library, VaryingInput};
use se_slang::codegen::{self, Strategy};
use se_slang::{ChannelInfo, CommandLayout, EntryLayout, Job, JobModule};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

/// Mirror of the engine uniform `Frame` in `fabric.slang` (C layout).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    /// Time step of the phase's clock (spec 09 §3).
    pub dt: f32,
    pub index: u32,
    /// Iteration of a repeated phase (0 otherwise) and the phase's iteration count (1
    /// otherwise): a substep's time step is `dt / steps` (spec 08 §4.1).
    pub step: u32,
    pub steps: u32,
    /// The phase's clock and its time.
    pub clock: u32,
    pub time: f32,
    /// Every clock's time step and time (instances on their own clock read theirs).
    pub clock_dt: [f32; MAX_CLOCKS],
    pub clock_time: [f32; MAX_CLOCKS],
}

// parameter blocks: the Frame uniform alone is 152 bytes since the clock table (spec 09 §3);
// dispatch copies only the layout's size
const PARAM_BLOCK: usize = 2048;
const WORDS_PER_PAGE: usize = (PAGE / 64) as usize;

#[repr(C, align(16))]
struct ParamBlock([u8; PARAM_BLOCK]);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecError {
    MissingEntry(String),
    ParamBlockTooLarge(String),
    UnknownJob(String),
    UnknownUniform(String),
    Load(String),
    /// Asset uploads (A0): unknown type or id, or bytes that do not fit its layout.
    Asset(String),
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Words per component in the fabric table (`ftab`, fabric.slang `FAB_TABLE_WORDS`).
const TABLE_WORDS: usize = 5;

/// Binding plan of one generated entry.
struct Entry {
    f: ComputeFn,
    template: Box<[u8; PARAM_BLOCK]>,
    columns: Vec<usize>, // offset of c<k>
    /// Span columns (M4e/M4f): offsets of `sn<k>`, `su<k>`, `sc<k>`, `sr<k>`, parallel to `columns`.
    spans: Vec<Option<[usize; 4]>>,
    mask: Option<usize>,
    xs: Vec<usize>,     // offset of x<j> (Indexed)
    ids: Option<usize>, // offset of ids (Indexed, when the job takes [InstanceId])
    count: usize,
    id_start: usize,
    /// Offset of the job's `Frame` uniform, if it takes one (set every frame by the runtime).
    frame: Option<usize>,
    /// The fabric view (spec 02 §5, spec 14 §8 B0): offsets of `fw`, `fshift`, `fgen`, `ftab`.
    /// `Lookup<C>`, `RWLookup<C>` and `Asset<T>` read their L1 block, epoch and index block from
    /// the table.
    fabric: Option<[usize; 4]>,
    /// The fabric table `ftab` points at: per component, (L1 block, structural epoch, asset index,
    /// handle of the global singleton holding it: low, high word).
    table: Vec<u32>,
    /// `RWLookup<C>` (spec 08 §4.2): offset of `fwr`.
    fabric_rw: Option<usize>,
    /// `CommandBuffer<E>`: offsets of `b_`, `bn_`, `bc_` per record parameter (M4c).
    buffers: Vec<[usize; 3]>,
    /// `WorldCommands`: offsets of `w_`, `wn_`, `wc_` (M4d).
    world: Option<[usize; 3]>,
    /// `Region_<domain>` (M6a/M6b): (domain, offsets of `rg_`, `rgi_`, `rgn_`, `rgd_`, `rgdn_`,
    /// then every `rgc<i>_`).
    regions: Vec<(u32, [usize; 6], Vec<usize>)>,
    /// `Commands<E>`: offsets of `q_`, `qf_`, `qc_`.
    queue: Option<[usize; 3]>,
    layout: EntryLayout,
}

impl Entry {
    fn new(lib: &Library, job: &Job, s: Strategy, layouts: &std::collections::BTreeMap<String, EntryLayout>) -> Result<Entry, ExecError> {
        let name = codegen::entry_name(&job.decl, s);
        let f = lib.entry(&name).ok_or_else(|| ExecError::MissingEntry(name.clone()))?;
        let layout = layouts.get(&name).ok_or_else(|| ExecError::MissingEntry(name.clone()))?.clone();
        if layout.size > PARAM_BLOCK {
            return Err(ExecError::ParamBlockTooLarge(name));
        }
        let off = |p: &str| layout.params.get(p).map(|l| l.offset).ok_or_else(|| ExecError::MissingEntry(format!("{name}: parameter {p}")));
        let columns = (0..job.columns.len()).map(|k| off(&format!("c{k}"))).collect::<Result<_, _>>()?;
        let spans = job
            .decl
            .columns
            .iter()
            .enumerate()
            .map(|(k, c)| {
                if c.span {
                    Ok(Some([off(&format!("sn{k}"))?, off(&format!("su{k}"))?, off(&format!("sc{k}"))?, off(&format!("sr{k}"))?]))
                } else {
                    Ok(None)
                }
            })
            .collect::<Result<_, ExecError>>()?;
        let mask = if s == Strategy::Masked { Some(off("mask")?) } else { None };
        let (xs, ids) = if s == Strategy::Indexed {
            let xs = (0..job.column_comps.len()).map(|j| off(&format!("x{j}"))).collect::<Result<_, _>>()?;
            (xs, if job.decl.needs_ids() { Some(off("ids")?) } else { None })
        } else {
            (Vec::new(), None)
        };
        let regions = job
            .regions
            .iter()
            .map(|(p, d, n)| {
                let cols = (0..*n).map(|i| off(&format!("rgc{i}_{p}"))).collect::<Result<_, _>>()?;
                Ok((
                    *d,
                    [
                        off(&format!("rg_{p}"))?,
                        off(&format!("rgi_{p}"))?,
                        off(&format!("rgn_{p}"))?,
                        off(&format!("rgd_{p}"))?,
                        off(&format!("rgdn_{p}"))?,
                        off(&format!("rgne_{p}"))?,
                    ],
                    cols,
                ))
            })
            .collect::<Result<_, ExecError>>()?;
        let world = match &job.world {
            Some((p, _)) => Some([off(&format!("w_{p}"))?, off(&format!("wn_{p}"))?, off(&format!("wc_{p}"))?]),
            None => None,
        };
        let fabric = if job.needs_fabric_view() { Some([off("fw")?, off("fshift")?, off("fgen")?, off("ftab")?]) } else { None };
        let fabric_rw = if job.rw_lookups.is_empty() { None } else { Some(off("fwr")?) };
        // one table slot per component the job reaches (sized once: no allocation when rebinding)
        let ncomp =
            job.lookups.iter().chain(&job.rw_lookups).map(|l| l.comp).chain(job.assets.iter().map(|a| a.asset)).max().map_or(0, |c| c + 1);
        let buffers = job
            .buffers
            .iter()
            .map(|e| Ok([off(&format!("b_{}", e.param))?, off(&format!("bn_{}", e.param))?, off(&format!("bc_{}", e.param))?]))
            .collect::<Result<_, ExecError>>()?;
        let queue = match &job.queue {
            Some(ib) => Some([off(&format!("q_{}", ib.param))?, off(&format!("qf_{}", ib.param))?, off(&format!("qc_{}", ib.param))?]),
            None => None,
        };
        let frame = job.decl.params.iter().find_map(|p| match &p.kind {
            se_slang::ParamKind::Uniform { ty } if ty == "Frame" => layout.params.get(&format!("u_{}", p.name)),
            _ => None,
        });
        if let Some(l) = frame
            && l.size != size_of::<Frame>()
        {
            return Err(ExecError::Load(format!(
                "job {}: the Frame uniform is {} bytes in Slang, {} in Rust (fabric.slang and se_exec::Frame differ)",
                job.decl.name,
                l.size,
                size_of::<Frame>()
            )));
        }
        let frame = frame.map(|l| l.offset);
        Ok(Entry {
            f,
            template: Box::new([0; PARAM_BLOCK]),
            columns,
            spans,
            mask,
            xs,
            ids,
            count: off("count")?,
            id_start: off("id_start")?,
            frame,
            fabric,
            table: vec![0; TABLE_WORDS * ncomp.max(1) as usize],
            fabric_rw,
            buffers,
            queue,
            world,
            regions,
            layout,
        })
    }

    /// Writes the fabric view of `Lookup<C>` parameters into the template. Valid until the
    /// next structural change (block refs, arena size).
    fn bind_lookups(&mut self, job: &Job, f: &Fabric, globals: &[u64]) {
        let Some([fw, fshift, fgen, ftab]) = self.fabric else { return };
        let v = f.lookup_view().expect("arena too large for Lookup<C> (32-bit word index)");
        // the table: L1 block and structural epoch of every looked-up component, the index block
        // of every asset type (it moves when it grows; uploads bump the asset type's stream epoch,
        // a dependency of the job, so this is rebound in time)
        for l in job.lookups.iter().chain(&job.rw_lookups) {
            let k = TABLE_WORDS * l.comp as usize;
            self.table[k] = f.stream_l1(l.comp);
            self.table[k + 1] = f.stream_epoch(l.comp);
            // the global singleton holding the component (`Global<C>`, the player and team tables)
            let g = globals.get(l.comp as usize).copied().unwrap_or(u64::MAX);
            self.table[k + 3] = g as u32;
            self.table[k + 4] = (g >> 32) as u32;
        }
        for a in &job.assets {
            self.table[TABLE_WORDS * a.asset as usize + 2] = f.asset_index(a.asset);
        }
        let t = &mut self.template;
        let mut set = |off: usize, bytes: &[u8]| t[off..off + bytes.len()].copy_from_slice(bytes);
        set(fw, &(v.words as usize).to_ne_bytes());
        set(fw + 8, &v.word_count.to_ne_bytes());
        set(fshift, &v.block_shift.to_ne_bytes());
        set(fgen, &v.generation_l1.to_ne_bytes());
        set(ftab, &(self.table.as_ptr() as usize).to_ne_bytes());
        set(ftab + 8, &(self.table.len() as u64).to_ne_bytes());
        // RWLookup: the same arena, writable (colored jobs only: no two slots of one dispatch
        // reach the same instance, spec 08 §4.2)
        if let Some(fwr) = self.fabric_rw {
            set(fwr, &(v.words as usize).to_ne_bytes());
            set(fwr + 8, &v.word_count.to_ne_bytes());
        }
    }

    /// Writes `bytes` at uniform `path` (`"param"` or `"param.field"`).
    fn set_uniform(&mut self, path: &str, bytes: &[u8]) -> Result<(), ExecError> {
        let (p, field) = path.split_once('.').map_or((path, None), |(a, b)| (a, Some(b)));
        // parameters are reflected as `u_<name>`: build the key on the stack (per-frame callers
        // such as input and tuning must not allocate)
        let mut key = [0u8; 128];
        let pl = if p.len() + 2 <= key.len() {
            key[..2].copy_from_slice(b"u_");
            key[2..2 + p.len()].copy_from_slice(p.as_bytes());
            self.layout.params.get(std::str::from_utf8(&key[..2 + p.len()]).unwrap())
        } else {
            self.layout.params.get(&format!("u_{p}"))
        };
        let pl = pl.ok_or_else(|| ExecError::UnknownUniform(path.into()))?;
        let off = match field {
            Some(f) => *pl.fields.get(f).ok_or_else(|| ExecError::UnknownUniform(path.into()))?,
            None => pl.offset,
        };
        if off + bytes.len() > pl.offset + pl.size {
            return Err(ExecError::UnknownUniform(format!("{path}: value of {} bytes does not fit", bytes.len())));
        }
        self.template[off..off + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

/// 8-byte aligned byte buffer (command structs may hold f64/u64 fields).
#[derive(Default)]
struct Bytes {
    words: Vec<u64>,
    len: usize,
}

impl Bytes {
    fn clear(&mut self) {
        self.words.clear();
        self.len = 0;
    }
    fn resize(&mut self, len: usize) {
        self.words.clear();
        self.words.resize(len.div_ceil(8), 0);
        self.len = len;
    }
    /// Sets the length to `len` bytes, keeping (not zeroing) existing contents: for buffers that
    /// are overwritten completely afterwards.
    fn set_len(&mut self, len: usize) {
        if len.div_ceil(8) > self.words.len() {
            self.words.resize(len.div_ceil(8), 0);
        }
        self.len = len;
    }
    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.words.as_ptr() as *const u8, self.len) }
    }
    fn extend(&mut self, b: &[u8]) {
        let new = self.len + b.len();
        if new.div_ceil(8) > self.words.len() {
            self.words.resize(new.div_ceil(8), 0);
        }
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), (self.words.as_mut_ptr() as *mut u8).add(self.len), b.len()) };
        self.len = new;
    }
}

/// Per-batch record segments of one record parameter of one job (spec 14 §8, B1): `CommandBuffer<E>`
/// (units: commands of `stride` bytes, one counter per batch) and `WorldCommands` (units: 32-bit
/// words, two counters per batch: words used, records dropped) share it. Per batch a slice of
/// `data` (`base`, `cap` units) and its counters; sized when the batch list is rebuilt, counters
/// reset by `prepare`.
#[derive(Default)]
struct Segments {
    /// Bytes per unit.
    stride: usize,
    /// Units per slot (`[PerSlot]`, `[Spawns]`, record words).
    per_slot: u32,
    /// Counters per batch.
    counters: usize,
    data: Bytes,
    base: Vec<u32>,
    cap: Vec<u32>,
    counts: Vec<u32>,
    data_ptr: usize, // *mut u8, refreshed by prepare
    counts_ptr: usize,
}

impl Segments {
    /// Sizes the segments for a batch list (`slots` per batch).
    fn size(&mut self, slots: impl Iterator<Item = u32>) {
        self.base.clear();
        self.cap.clear();
        let mut total = 0u32;
        for n in slots {
            let cap = n * self.per_slot;
            self.base.push(total);
            self.cap.push(cap);
            total += cap;
        }
        if self.data.len < total as usize * self.stride {
            self.data.resize(total as usize * self.stride);
        }
        let batches = self.base.len();
        self.counts.clear();
        self.counts.resize(self.counters * batches, 0);
    }
    /// Zeroes the counters and refreshes the pointers the parameter blocks take.
    fn reset(&mut self) {
        self.counts.fill(0);
        self.data_ptr = self.data.words.as_mut_ptr() as usize;
        self.counts_ptr = self.counts.as_mut_ptr() as usize;
    }
    /// Binds batch `b`'s segment: data (pointer, units), counters (pointer, count), capacity.
    unsafe fn bind(&self, pb: &mut ParamBlock, [d, n, c]: [usize; 3], b: usize) {
        unsafe {
            put(pb, d, (self.data_ptr as *mut u8).add(self.base[b] as usize * self.stride));
            put(pb, d + 8, self.cap[b] as usize);
            put(pb, n, (self.counts_ptr as *mut u32).add(self.counters * b));
            put(pb, n + 8, self.counters);
            put(pb, c, self.cap[b]);
        }
    }
    /// Batch `b`'s data as 32-bit words.
    fn words(&self, b: usize, n: usize) -> &[u32] {
        let at = self.base[b] as usize * self.stride / 4;
        unsafe { std::slice::from_raw_parts((self.data.words.as_ptr() as *const u32).add(at), n) }
    }
}

/// A `CommandBuffer<E>` parameter's segments and its command type.
struct RecordBuf {
    command: u32,
    seg: Segments,
}

/// Commands of one type recorded this frame (spec 02 §6.2, M4c). `data` holds them in gather
/// order `(phase, job, batch, record)`. Keyed types also keep `sorted`: the commands whose target is
/// alive, stably sorted by target id, with per-target ranges (`keys`, `first`, `count`).
pub struct CommandStream {
    pub command: u32,
    pub layout: CommandLayout,
    data: Bytes,
    sorted: Bytes,
    order: Vec<(u32, u32)>,
    /// Counting-sort delivery (dense targets): per command its target (u32::MAX: stale), and per
    /// instance id its count, then its next position.
    record_targets: Vec<u32>,
    slots: Vec<u32>,
    /// Per worker's id range: (record offset, key offset).
    chunks: Vec<[u32; 2]>,
    keys: Vec<u32>,
    first: Vec<u32>,
    count: Vec<u32>,
    stale: u32,
}

impl CommandStream {
    /// Number of commands recorded this frame (gather order).
    pub fn len(&self) -> usize {
        self.data.len / self.layout.stride
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Raw bytes of command `i` (C layout, `layout`).
    pub fn get(&self, i: usize) -> &[u8] {
        let s = self.layout.stride;
        &self.data.as_slice()[i * s..(i + 1) * s]
    }
    /// Field `name` of command `i`; `T` must have the field's size.
    pub fn read<T: Copy>(&self, i: usize, name: &str) -> T {
        let (off, size) = self.layout.field(name).expect("unknown command field");
        assert_eq!(size, size_of::<T>(), "type size does not match the command field");
        unsafe { (self.get(i).as_ptr().add(off) as *const T).read_unaligned() }
    }
    /// Keyed commands whose target was not alive at delivery (dropped from queues).
    pub fn stale(&self) -> u32 {
        self.stale
    }
    /// Targets with at least one delivered command, ascending.
    pub fn targets(&self) -> &[u32] {
        &self.keys
    }
    fn clear(&mut self) {
        self.data.clear();
        self.sorted.clear();
        self.keys.clear();
        self.first.clear();
        self.count.clear();
        self.stale = 0;
    }
    /// Rebuilds the per-target delivery order of a keyed stream: stable by record order within a
    /// target. Many commands over a dense id range are counting-sorted (linear, TQ4: 100k track
    /// contributions); few over a large range are sorted. No allocation once warm.
    fn deliver(&mut self, f: &Fabric, par: Option<(Par, usize)>) {
        let Some(key) = self.layout.key else { return };
        let s = self.layout.stride;
        let n = self.data.len / s;
        let range = (f.id_page_end() as usize) << PAGE_BITS;
        if range <= 8 * n + 4096 {
            self.deliver_counting(f, key, n, range, par);
            return;
        }
        self.order.clear();
        self.stale = 0;
        let bytes = self.data.as_slice();
        for i in 0..self.data.len / s {
            let h = unsafe { (bytes.as_ptr().add(i * s + key) as *const u64).read_unaligned() };
            let h = se_fabric::Handle(h);
            if f.is_alive(h) {
                self.order.push((h.id(), i as u32));
            } else {
                self.stale += 1;
            }
        }
        self.order.sort_unstable();
        self.sorted.clear();
        self.keys.clear();
        self.first.clear();
        self.count.clear();
        for (k, &(id, i)) in self.order.iter().enumerate() {
            let e = &self.data.as_slice()[i as usize * s..(i as usize + 1) * s];
            let e = unsafe { std::slice::from_raw_parts(e.as_ptr(), e.len()) };
            self.sorted.extend(e);
            if self.keys.last() != Some(&id) {
                self.keys.push(id);
                self.first.push(k as u32);
                self.count.push(0);
            }
            *self.count.last_mut().unwrap() += 1;
        }
    }

    /// `deliver` by counting sort over instance ids `0..range`: the same order as the sort. The
    /// liveness checks and counts run on the workers (`par`: the pool and its size, TQ4); the
    /// prefix and the stable scatter stay in record order.
    fn deliver_counting(&mut self, f: &Fabric, key: usize, n: usize, range: usize, par: Option<(Par, usize)>) {
        let s = self.layout.stride;
        self.record_targets.clear();
        self.record_targets.resize(n, u32::MAX);
        self.slots.clear();
        self.slots.resize(range, 0);
        let stale = AtomicU32::new(0);
        {
            let (bytes, targets, slots) =
                (self.data.words.as_ptr() as usize, self.record_targets.as_mut_ptr() as usize, self.slots.as_ptr() as usize);
            let fr = SyncRef(f);
            let chunk = |w: usize, t: usize| {
                let f = fr.get();
                let mut lost = 0;
                for i in w * n / t..(w + 1) * n / t {
                    let h = se_fabric::Handle(unsafe { ((bytes as *const u8).add(i * s + key) as *const u64).read_unaligned() });
                    if f.is_alive(h) && (h.id() as usize) < range {
                        // counts only: their order does not matter
                        unsafe { (*(slots as *const AtomicU32).add(h.id() as usize)).fetch_add(1, Ordering::Relaxed) };
                        unsafe { *(targets as *mut u32).add(i) = h.id() };
                    } else {
                        lost += 1;
                    }
                }
                stale.fetch_add(lost, Ordering::Relaxed);
            };
            run(par, n, &|w: usize, t: usize| chunk(w, t));
        }
        self.stale = stale.into_inner();
        // per id-range chunk: records and targets, then each chunk's ids in order (keys, first,
        // count, and every target's next record slot) from the chunk's offsets
        // (a cheap pass over the id range: on one thread, waking the workers costs more)
        let t = 1;
        self.chunks.clear();
        self.chunks.resize(t, [0, 0]);
        {
            let (slots, chunks) = (self.slots.as_ptr() as usize, self.chunks.as_mut_ptr() as usize);
            run(None, n, &|w: usize, t: usize| {
                let (mut recs, mut ids) = (0u32, 0u32);
                for id in w * range / t..(w + 1) * range / t {
                    let c = unsafe { *(slots as *const u32).add(id) };
                    recs += c;
                    ids += (c > 0) as u32;
                }
                unsafe { *(chunks as *mut [u32; 2]).add(w) = [recs, ids] };
            });
        }
        let (mut at, mut nk) = (0u32, 0u32);
        for c in &mut self.chunks {
            let [r, k] = *c;
            *c = [at, nk];
            at += r;
            nk += k;
        }
        self.keys.resize(nk as usize, 0);
        self.first.resize(nk as usize, 0);
        self.count.resize(nk as usize, 0);
        self.sorted.set_len(at as usize * s);
        {
            let (slots, chunks) = (self.slots.as_mut_ptr() as usize, self.chunks.as_ptr() as usize);
            let (keys, first, count) =
                (self.keys.as_mut_ptr() as usize, self.first.as_mut_ptr() as usize, self.count.as_mut_ptr() as usize);
            run(None, n, &|w: usize, t: usize| {
                let [mut at, mut k] = unsafe { *(chunks as *const [u32; 2]).add(w) };
                for id in w * range / t..(w + 1) * range / t {
                    let slot = unsafe { &mut *(slots as *mut u32).add(id) };
                    let c = *slot;
                    if c > 0 {
                        unsafe {
                            *(keys as *mut u32).add(k as usize) = id as u32;
                            *(first as *mut u32).add(k as usize) = at;
                            *(count as *mut u32).add(k as usize) = c;
                        }
                        *slot = at;
                        at += c;
                        k += 1;
                    }
                }
            });
            // stable scatter: every worker walks the records in order and copies its own targets
            let (src, dst, targets) =
                (self.data.words.as_ptr() as usize, self.sorted.words.as_mut_ptr() as usize, self.record_targets.as_ptr() as usize);
            run(par, n, &|w: usize, t: usize| {
                let (lo, hi) = ((w * range / t) as u32, ((w + 1) * range / t) as u32);
                for i in 0..n {
                    let id = unsafe { *(targets as *const u32).add(i) };
                    if id >= lo && id < hi {
                        let slot = unsafe { &mut *(slots as *mut u32).add(id as usize) };
                        let p = *slot as usize;
                        *slot += 1;
                        unsafe { std::ptr::copy_nonoverlapping((src as *const u8).add(i * s), (dst as *mut u8).add(p * s), s) };
                    }
                }
            });
        }
    }
}

/// Runs `f(worker, workers)` on the pool's workers for `n` items worth sharing (4096 and more),
/// else `f(0, 1)` on the calling thread.
fn run(par: Option<(Par, usize)>, n: usize, f: &(dyn Fn(usize, usize) + Sync)) {
    match par {
        Some((p, t)) if t > 1 && n >= 4096 => p(&|w: usize| {
            if w < t {
                f(w, t)
            }
        }),
        _ => f(0, 1),
    }
}

/// Result of linking record segments at a sync point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GatherStats {
    pub records: u32,
    /// Commands beyond a batch's record segment (`[PerSlot]` too small), dropped.
    pub overflow: u32,
}

/// Cell-sorted snapshot of one spatial domain (M6a, spec 01 §5.5 / 02 §5): built by the glue
/// at the start of every phase with a job that queries the domain; read by `Region_<domain>`.
struct DomainIndex {
    info: se_slang::DomainInfo,
    inv: f32,
    cells: Vec<[u32; 4]>,
    ids: Vec<u32>,
    cols: Vec<Bytes>,
    entries: Vec<(u64, u32, u32)>,
    sorted: Vec<(u64, u32, u32)>,
    /// Dense prefix table: (first, count) per cell (row-major), if the grid is small enough.
    dense: Vec<[u32; 2]>,
    /// Id pages of the domain's patterns, and per-worker gather output (M6b: parallel build).
    pages: Vec<u32>,
    parts: Vec<std::sync::Mutex<Part>>,
    /// Field byte addresses of every part (scatter sources).
    srcs: Vec<usize>,
    ranges: Vec<(u32, u32)>,
    /// Significant bits of a cell key (radix passes).
    key_bits: u32,
    stats: IndexStats,
    /// Entry of every indexed id (u32::MAX = none), for in-place updates (M6c).
    pos: Vec<u32>,
    /// Change columns of the snapshot fields (parallel to `info.fields`), and what the last build saw.
    watch: Vec<usize>,
    /// `Fabric::epoch_of(deps)` of the last build: the indexed components' streams.
    built_epoch: Option<u64>,
    deps: Vec<u32>,
    /// Instances carrying this (tag) component are left out: inactive pooled instances (spec 10 §6.2).
    exclude: Option<u32>,
    built_tick: u32,
    /// Per-worker radix histograms (parallel sort).
    hist: Vec<[usize; 256]>,
}

/// How the last index build went (M6c).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IndexMode {
    /// Rebuilt from scratch (structure changed, an instance crossed a cell, or forced).
    #[default]
    Full,
    /// Snapshot values of changed pages updated in place; no instance changed cell.
    Updated,
    /// Nothing the index holds changed since the last build.
    Reused,
}

/// Gather output of one worker: entries (key, id, local index), linear cells, field bytes.
#[derive(Default)]
struct Part {
    entries: Vec<(u64, u32, u32)>,
    tmp: Vec<Bytes>,
}

/// Runs a task once per worker index (`Pool::run`); used to parallelize index builds.
pub type Par<'a> = &'a dyn Fn(&(dyn Fn(usize) + Sync));

/// Shares a reference with worker tasks. Sound for the fabric and index buffers used here:
/// workers only read through it, or write disjoint ranges through raw addresses.
struct SyncRef<'a, T>(&'a T);
unsafe impl<T> Sync for SyncRef<'_, T> {}
impl<'a, T> SyncRef<'a, T> {
    // a method, so closures capture the wrapper rather than the bare field
    fn get(&self) -> &'a T {
        self.0
    }
}

/// Gathers the present key slots of `pages` (in id order) into `part`.
fn gather_pages(info: &se_slang::DomainInfo, inv: f32, f: &Fabric, pages: &[u32], exclude: Option<u32>, part: &mut Part) {
    let nf = info.fields.len().min(16);
    let mut bases: [(*const u8, *const u64); 16] = [(std::ptr::null(), std::ptr::null()); 16];
    // room for every slot of the pages up front: plain writes in the loop, trimmed at the end
    let most = pages.len() * PAGE as usize;
    part.entries.reserve(most);
    let mut dst = [0usize; 16];
    for (i, &(_, _, size)) in info.fields.iter().take(nf).enumerate() {
        part.tmp[i].set_len(most * size);
        dst[i] = part.tmp[i].words.as_mut_ptr() as usize;
    }
    for &page in pages {
        for (i, &(c, fld, size)) in info.fields.iter().take(nf).enumerate() {
            bases[i] = match f.page_loc(c, page) {
                Some(PageLoc::Linear { block, slot }) => unsafe {
                    (f.column_raw(block, fld).0.add(slot as usize * size) as *const u8, f.presence_raw(block).add(slot as usize / 64))
                },
                _ => (std::ptr::null(), std::ptr::null()),
            };
        }
        let (key_base, key_bits) = bases[0];
        if key_base.is_null() {
            continue;
        }
        let skip = exclude.and_then(|c| match f.page_loc(c, page) {
            Some(PageLoc::Linear { block, slot }) => Some(unsafe { f.presence_raw(block).add(slot as usize / 64) }),
            _ => None,
        });
        // the cells the domain's cell job wrote (spec 14 S4)
        let cells = info.cell.and_then(|c| match f.page_loc(c, page) {
            Some(PageLoc::Linear { block, slot }) => Some(unsafe { (f.column_raw(block, 0).0 as *const u64).add(slot as usize) }),
            _ => None,
        });
        for bit in 0..PAGE as usize {
            if unsafe { *key_bits.add(bit / 64) } >> (bit % 64) & 1 == 0 {
                continue;
            }
            if let Some(sk) = skip
                && unsafe { *sk.add(bit / 64) } >> (bit % 64) & 1 == 1
            {
                continue;
            }
            let id = page << PAGE_BITS | bit as u32;
            let cell = match cells {
                Some(cs) => unsafe { cs.add(bit).read_unaligned() },
                None => key_cell(info, inv, key_base, bit),
            };
            let idx = part.entries.len() as u32;
            part.entries.push((cell, id, idx));
            for (i, &(_, _, size)) in info.fields.iter().take(nf).enumerate() {
                let (b, bits) = bases[i];
                let out = unsafe { (dst[i] as *mut u8).add(idx as usize * size) };
                if !b.is_null() && unsafe { *bits.add(bit / 64) } >> (bit % 64) & 1 == 1 {
                    unsafe { std::ptr::copy_nonoverlapping(b.add(bit * size), out, size) };
                } else {
                    unsafe { std::ptr::write_bytes(out, 0, size) };
                }
            }
        }
    }
    let n = part.entries.len();
    for (i, &(_, _, size)) in info.fields.iter().take(nf).enumerate() {
        part.tmp[i].set_len(n * size);
    }
}

/// Timings of the last build of a spatial domain index (M6b).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IndexStats {
    pub mode: IndexMode,
    /// Pages updated in place (`IndexMode::Updated`).
    pub pages: u32,
    pub entries: u32,
    pub cells: u32,
    pub gather_us: f64,
    pub sort_us: f64,
    pub scatter_us: f64,
}

/// Cell of the key at slot `bit` of a key column computed here: for schemas without the cell
/// column (built without se-schema), the same as `region_cell` in fabric.slang.
fn key_cell(info: &se_slang::DomainInfo, inv: f32, key_base: *const u8, bit: usize) -> u64 {
    let mut c = [0u32; 3];
    for (a, ca) in c.iter_mut().enumerate().take(info.dims as usize) {
        let v = unsafe { (key_base.add(bit * info.fields[0].2 + a * 4) as *const f32).read_unaligned() };
        *ca = cell_coord(v, info.min[a], inv, info.cells[a]);
    }
    cell_index(&info.cells, c)
}

/// Cell coordinate exactly as `fab_cell_coord` in fabric.slang.
pub fn cell_coord(v: f32, lo: f32, inv: f32, cells: u32) -> u32 {
    let t = ((v - lo) * inv).floor();
    if t < 0.0 {
        0
    } else if t >= cells as f32 {
        cells - 1
    } else {
        t as u32
    }
}

/// Row-major cell index `x + nx * (y + ny * z)` (as the generated `Region_<domain>.index`): the
/// sort key of a domain index, so the x-cells of one (y, z) row are contiguous entries.
pub fn cell_index(cells: &[u32; 3], c: [u32; 3]) -> u64 {
    c[0] as u64 + cells[0] as u64 * (c[1] as u64 + cells[1] as u64 * c[2] as u64)
}

impl DomainIndex {
    fn new(info: se_slang::DomainInfo) -> DomainIndex {
        let n = info.fields.len();
        let total: u64 = (0..info.dims as usize).map(|a| info.cells[a] as u64).product();
        let key_bits = 64 - total.max(2).saturating_sub(1).leading_zeros();
        let dense = info.dense as usize;
        let mut deps: Vec<u32> = info.fields.iter().map(|f| f.0).collect();
        deps.sort_unstable();
        deps.dedup();
        DomainIndex {
            deps,
            exclude: None,
            inv: 1.0 / info.cell_size,
            info,
            cells: Vec::new(),
            ids: Vec::new(),
            cols: (0..n).map(|_| Bytes::default()).collect(),
            key_bits,
            stats: IndexStats::default(),
            entries: Vec::new(),
            sorted: Vec::new(),
            dense: vec![[0, 0]; dense],
            pages: Vec::new(),
            parts: Vec::new(),
            srcs: Vec::new(),
            pos: Vec::new(),
            watch: Vec::new(),
            built_epoch: None,
            built_tick: 0,
            hist: Vec::new(),
            ranges: Vec::new(),
        }
    }

    /// Stable LSD radix sort by cell key, 8 bits per pass, on `t` workers (M6c). The first pass
    /// reads the worker parts in order (ids ascending), one part per worker, and tags each entry
    /// with its part (`part << 24 | local`); later passes split the array into `t` chunks. Every
    /// worker counts its share, offsets are laid out bucket by bucket and worker by worker, so
    /// the result is the stable order by (key, id) for any `t`.
    fn sort(&mut self, t: usize, par: Option<Par>) {
        let n: usize = self.parts[..t].iter().map(|p| p.lock().unwrap().entries.len()).sum();
        // every slot is overwritten: resize without clearing (no zero-fill once warm)
        self.entries.resize(n, (0, 0, 0));
        self.sorted.resize(n, (0, 0, 0));
        self.hist.resize(t, [0; 256]);
        // the pool runs a task on every thread; workers beyond `t` have no share
        let run = |f: &(dyn Fn(usize) + Sync)| match par {
            Some(p) if t > 1 => p(&|w: usize| {
                if w < t {
                    f(w)
                }
            }),
            _ => (0..t).for_each(f),
        };
        // offsets from per-worker histograms: bucket-major, worker-minor
        let offsets = |hist: &mut [[usize; 256]]| {
            let mut at = 0;
            for b in 0..256 {
                for h in hist.iter_mut() {
                    let c = h[b];
                    h[b] = at;
                    at += c;
                }
            }
        };
        // pass 1: from the parts
        {
            let (parts, hist) = (SyncRef(&self.parts), self.hist.as_mut_ptr() as usize);
            run(&|w: usize| {
                let h = unsafe { &mut *(hist as *mut [usize; 256]).add(w) };
                *h = [0; 256];
                for e in &parts.get()[w].lock().unwrap().entries {
                    h[(e.0 & 0xFF) as usize] += 1;
                }
            });
            offsets(&mut self.hist);
            let (parts, hist, out) = (SyncRef(&self.parts), SyncRef(&self.hist), self.entries.as_mut_ptr() as usize);
            run(&|w: usize| {
                let mut h = hist.get()[w];
                for e in &parts.get()[w].lock().unwrap().entries {
                    let b = (e.0 & 0xFF) as usize;
                    unsafe { *(out as *mut (u64, u32, u32)).add(h[b]) = (e.0, e.1, (w as u32) << 24 | e.2) };
                    h[b] += 1;
                }
            });
        }
        // further passes: chunks of the array
        let mut shift = 8;
        while shift < self.key_bits {
            {
                let (src, hist) = (SyncRef(&self.entries), self.hist.as_mut_ptr() as usize);
                run(&|w: usize| {
                    let h = unsafe { &mut *(hist as *mut [usize; 256]).add(w) };
                    *h = [0; 256];
                    for e in &src.get()[w * n / t..(w + 1) * n / t] {
                        h[((e.0 >> shift) & 0xFF) as usize] += 1;
                    }
                });
            }
            offsets(&mut self.hist);
            {
                let (src, hist, out) = (SyncRef(&self.entries), SyncRef(&self.hist), self.sorted.as_mut_ptr() as usize);
                run(&|w: usize| {
                    let mut h = hist.get()[w];
                    for e in &src.get()[w * n / t..(w + 1) * n / t] {
                        let b = ((e.0 >> shift) & 0xFF) as usize;
                        unsafe { *(out as *mut (u64, u32, u32)).add(h[b]) = *e };
                        h[b] += 1;
                    }
                });
            }
            std::mem::swap(&mut self.entries, &mut self.sorted);
            shift += 8;
        }
    }

    /// Updates the snapshot values of `pages` in place if no instance on them changed cell;
    /// false if a full rebuild is needed. Pages are split over `t` workers (M6c).
    fn update(&mut self, f: &Fabric, pages: &[u32], t: usize, par: Option<Par>) -> bool {
        let t = t.clamp(1, pages.len().max(1));
        let run = |g: &(dyn Fn(usize) + Sync)| match par {
            Some(p) if t > 1 => p(&|w: usize| {
                if w < t {
                    g(w)
                }
            }),
            _ => (0..t).for_each(g),
        };
        let nf = self.info.fields.len().min(16);
        let key = self.info.fields[0];
        // pass 1: every live slot still indexed and still in its cell
        let crossed = std::sync::atomic::AtomicBool::new(false);
        {
            let (me, fr) = (SyncRef(&*self), SyncRef(f));
            run(&|w: usize| {
                let (me, f) = (me.get(), fr.get());
                for &page in &pages[w * pages.len() / t..(w + 1) * pages.len() / t] {
                    if crossed.load(Ordering::Relaxed) {
                        return;
                    }
                    let (b, bits) = match f.page_loc(key.0, page) {
                        Some(PageLoc::Linear { block, slot }) => unsafe {
                            (
                                f.column_raw(block, key.1).0.add(slot as usize * key.2) as *const u8,
                                f.presence_raw(block).add(slot as usize / 64),
                            )
                        },
                        _ => continue,
                    };
                    let cells = me.info.cell.and_then(|c| match f.page_loc(c, page) {
                        Some(PageLoc::Linear { block, slot }) => {
                            Some(unsafe { (f.column_raw(block, 0).0 as *const u64).add(slot as usize) })
                        }
                        _ => None,
                    });
                    for bit in 0..PAGE as usize {
                        if unsafe { *bits.add(bit / 64) } >> (bit % 64) & 1 == 0 {
                            continue;
                        }
                        let id = (page << PAGE_BITS) as usize | bit;
                        let k = me.pos.get(id).copied().unwrap_or(u32::MAX);
                        if k == u32::MAX {
                            crossed.store(true, Ordering::Relaxed);
                            return;
                        }
                        let cell = match cells {
                            Some(cs) => unsafe { cs.add(bit).read_unaligned() },
                            None => key_cell(&me.info, me.inv, b, bit),
                        };
                        if cell != me.entries[k as usize].0 {
                            crossed.store(true, Ordering::Relaxed); // crossed a cell: the order changes
                            return;
                        }
                    }
                }
            });
        }
        if crossed.load(Ordering::Relaxed) {
            return false;
        }
        // pass 2: copy the snapshot fields (every id has its own entry: disjoint writes)
        let mut cols = [0usize; 16];
        for (i, c) in cols.iter_mut().enumerate().take(nf) {
            *c = self.cols[i].words.as_mut_ptr() as usize;
        }
        let (me, fr) = (SyncRef(&*self), SyncRef(f));
        run(&|w: usize| {
            let (me, f) = (me.get(), fr.get());
            let mut bases: [(*const u8, *const u64); 16] = [(std::ptr::null(), std::ptr::null()); 16];
            for &page in &pages[w * pages.len() / t..(w + 1) * pages.len() / t] {
                for (i, &(c, fld, size)) in me.info.fields.iter().take(nf).enumerate() {
                    bases[i] = match f.page_loc(c, page) {
                        Some(PageLoc::Linear { block, slot }) => unsafe {
                            (
                                f.column_raw(block, fld).0.add(slot as usize * size) as *const u8,
                                f.presence_raw(block).add(slot as usize / 64),
                            )
                        },
                        _ => (std::ptr::null(), std::ptr::null()),
                    };
                }
                let (_, key_bits) = bases[0];
                if key_bits.is_null() {
                    continue;
                }
                for bit in 0..PAGE as usize {
                    if unsafe { *key_bits.add(bit / 64) } >> (bit % 64) & 1 == 0 {
                        continue;
                    }
                    let k = me.pos[(page << PAGE_BITS) as usize | bit] as usize;
                    for (i, &(_, _, size)) in me.info.fields.iter().take(nf).enumerate() {
                        let (b, _) = bases[i];
                        if !b.is_null() {
                            unsafe { std::ptr::copy_nonoverlapping(b.add(bit * size), (cols[i] as *mut u8).add(k * size), size) };
                        }
                    }
                }
            }
        });
        true
    }

    /// Rebuilds the snapshot from the fabric; with `par`, gather and scatter run on `workers`
    /// threads (the result is the same: gather order is id order either way). No allocation
    /// once warm.
    fn build(&mut self, f: &Fabric, workers: usize, par: Option<Par>) {
        let t0 = std::time::Instant::now();
        self.ranges.clear();
        self.pages.clear();
        let pats = &self.info.patterns;
        let ranges = &mut self.ranges;
        f.for_each_extent(|p, start, pages| {
            if pats.contains(&p) {
                ranges.push((start, pages));
            }
        });
        for &(start, n) in &self.ranges {
            self.pages.extend(start..start + n);
        }
        let np = self.pages.len();
        let t = if par.is_some() { workers.clamp(1, np.max(1)) } else { 1 };
        let nf = self.info.fields.len();
        while self.parts.len() < t {
            self.parts.push(std::sync::Mutex::new(Part { tmp: (0..nf).map(|_| Bytes::default()).collect(), ..Default::default() }));
        }
        for part in &self.parts[..t] {
            let mut p = part.lock().unwrap();
            p.entries.clear();
            p.tmp.iter_mut().for_each(Bytes::clear);
        }
        let (info, inv, pages, parts, fr, exclude) = (&self.info, self.inv, &self.pages, &self.parts, SyncRef(f), self.exclude);
        let gather = |w: usize| {
            if w < t {
                let mut part = parts[w].lock().unwrap();
                gather_pages(info, inv, fr.get(), &pages[w * np / t..(w + 1) * np / t], exclude, &mut part);
            }
        };
        match par {
            Some(run) if t > 1 => run(&gather),
            _ => gather(0),
        }
        let t1 = std::time::Instant::now();
        self.sort(t, par);
        let t2 = std::time::Instant::now();
        // entry of every id: clear the previous build's (before its id list goes), the scatter sets
        // the new ones; an id left out this time (e.g. an inactive pool member) must not keep one
        for &id in &self.ids {
            self.pos[id as usize] = u32::MAX;
        }
        self.ids.clear();
        self.cells.clear();
        let n = self.entries.len();
        let nf = nf.min(16);
        let mut cols: [(usize, usize); 16] = [(0, 0); 16]; // (dst address, size)
        for (i, &(_, _, size)) in self.info.fields.iter().enumerate().take(nf) {
            self.cols[i].set_len(n * size);
            cols[i] = (self.cols[i].words.as_mut_ptr() as usize, size);
        }
        self.srcs.clear();
        for part in &self.parts[..t] {
            let p = part.lock().unwrap();
            self.srcs.extend(p.tmp.iter().take(nf).map(|b| b.as_slice().as_ptr() as usize));
        }
        let id_end = (f.id_page_end() << PAGE_BITS) as usize;
        if self.pos.len() < id_end {
            self.pos.resize(id_end, u32::MAX);
        }
        self.ids.resize(n, 0);
        let (entries, srcs, ids, pos) =
            (SyncRef(&self.entries), SyncRef(&self.srcs), self.ids.as_mut_ptr() as usize, self.pos.as_mut_ptr() as usize);
        let scatter = |w: usize| {
            if w >= t {
                return;
            }
            let (entries, srcs) = (entries.get(), srcs.get());
            let k0 = w * n / t;
            for (k, &e) in entries.iter().enumerate().take((w + 1) * n / t).skip(k0) {
                let (part, local) = ((e.2 >> 24) as usize, (e.2 & 0xFF_FFFF) as usize);
                unsafe { *(ids as *mut u32).add(k) = e.1 };
                unsafe { *(pos as *mut u32).add(e.1 as usize) = k as u32 };
                for (i, &(dst, size)) in cols[..nf].iter().enumerate() {
                    let src = srcs[part * nf + i] as *const u8;
                    unsafe { std::ptr::copy_nonoverlapping(src.add(local * size), (dst as *mut u8).add(k * size), size) };
                }
            }
        };
        match par {
            Some(run) if t > 1 => run(&scatter),
            _ => scatter(0),
        }
        self.cells.clear();
        for (k, &(key, _, _)) in self.entries.iter().enumerate() {
            match self.cells.last_mut() {
                Some(c) if (c[1] as u64) << 32 | c[0] as u64 == key => c[3] += 1,
                _ => self.cells.push([key as u32, (key >> 32) as u32, k as u32, 1]),
            }
        }
        // dense directory: clear what the last build filled, fill this build's cells
        // dense prefix table: (first, count) for every cell; an empty cell's `first` is where its
        // entries would start, so a row of cells is the range dense[xlo].first .. dense[xhi] end
        if !self.dense.is_empty() {
            let mut next = 0usize;
            for c in &self.cells {
                let l = ((c[1] as u64) << 32 | c[0] as u64) as usize;
                for e in &mut self.dense[next..l] {
                    *e = [c[2], 0];
                }
                self.dense[l] = [c[2], c[3]];
                next = l + 1;
            }
            let n = self.ids.len() as u32;
            for e in &mut self.dense[next..] {
                *e = [n, 0];
            }
        }
        let us = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f64() * 1e6;
        self.stats = IndexStats {
            mode: IndexMode::Full,
            pages: 0,
            entries: self.ids.len() as u32,
            cells: self.cells.len() as u32,
            gather_us: us(t0, t1),
            sort_us: us(t1, t2),
            scatter_us: us(t2, std::time::Instant::now()),
        };
    }
}

/// One structural command recorded by a job (M4d). `payload` indexes `Executor::payload`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WorldCommand {
    Despawn(se_fabric::Handle),
    Remove(se_fabric::Handle, u32),
    /// Add component (defaults), then copy the C-layout value at `payload` (words), if any.
    Add(se_fabric::Handle, u32, Option<(u32, u32)>),
    /// LookupN (M4f): append an element (defaults, then the value at `payload` if any).
    Push(se_fabric::Handle, u32, Option<(u32, u32)>),
    Clear(se_fabric::Handle, u32),
    RemoveAt(se_fabric::Handle, u32, u32),
    /// Spawn one instance of a pattern (P1). Spawns are numbered in gather order; later commands
    /// name the k-th spawn through `provisional(k)` handles.
    Spawn(u16),
    /// Spawn one instance from template `t` (spec 10 §5.1); numbered with `Spawn`.
    SpawnTemplate(u32),
    /// Set one field (`comp << 16 | field index`) to the value at `payload` (words), after spawns.
    Set(se_fabric::Handle, u32, (u32, u32)),
    /// Attach child to parent under relation `r` (spec 10 §8.2); `Detach` when the parent is NULL.
    Attach(se_fabric::Handle, se_fabric::Handle, u32),
}

/// The record opcodes of `WorldCommands` and the provisional handle id, generated from
/// fabric.slang (one table, spec 14 §5).
pub mod abi {
    include!(concat!(env!("OUT_DIR"), "/abi.rs"));
}

/// Id of provisional handles (`WorldCommands.spawn`, fabric.slang `FAB_PROVISIONAL_ID`).
pub const PROVISIONAL_ID: u32 = abi::FAB_PROVISIONAL_ID;

/// Provisional handles in a value (2-word aligned InstanceRef fields): from the segment offset
/// of their spawn record (what `WorldCommands.spawn` returns) to the gather's spawn number, which
/// the sync point resolves (spec 14 K4: prefab parts naming each other).
fn renumber_handles(words: &mut [u32], seg_spawns: &[(u32, u32)]) {
    if !words.len().is_multiple_of(2) {
        return;
    }
    for w in words.as_chunks_mut::<2>().0 {
        if w[0] == PROVISIONAL_ID {
            w[1] = match seg_spawns.binary_search_by_key(&w[1], |s| s.0) {
                Ok(k) => seg_spawns[k].1,
                Err(_) => u32::MAX,
            };
        }
    }
}

/// The handle naming the k-th spawn of a gather (resolved at the sync point).
pub fn provisional(k: u32) -> se_fabric::Handle {
    se_fabric::Handle((k as u64) << 32 | PROVISIONAL_ID as u64)
}

/// Change stamps of one watched column (M4d): per id page, the tick of the last level whose
/// batch wrote it (or the sync point that gave instances on the page the component).
struct ChangeCol {
    comp: u32,
    field: u16,
    stamps: Vec<AtomicU32>,
}

struct ExecJob {
    job: Job,
    direct: Entry,
    masked: Entry,
    indexed: Entry,
    batch_pages: u32,
    buffers: Vec<RecordBuf>,
    world: Option<Segments>,
    /// Written columns that some detector watches: (column k, change column).
    stamp_cols: Vec<(usize, usize)>,
    /// `[Changed]` columns of this job (change column indices) and the tick it last ran at.
    watch: Vec<usize>,
    last_run: u32,
    /// Segments of this job, valid while the fabric's structural epoch is unchanged
    /// (block pointers inside stay valid until a spawn/despawn).
    scratch: Scratch,
    /// `Fabric::epoch_of(deps)` the segments were built at.
    built_epoch: Option<u64>,
    /// Segment rebuilds so far (diagnostics: structural churn elsewhere must not rebuild a job).
    rebuilds: u32,
    /// Streams the segments, bindings and coloring depend on: required, excluded, Lookup and
    /// RWLookup components and the core streams.
    deps: Vec<u32>,
    /// `[Colored]` jobs: the shared coloring and this job's batch ranges (spec 08 §4.2).
    coloring: Option<Coloring>,
    /// Queue jobs: the command targets the item lists were built for, and each item's index into
    /// them. Unchanged targets keep the lists; only the items' first/count are refreshed (TQ4).
    queue_keys: Vec<u32>,
    queue_kidx: Vec<u32>,
}

/// Colors per `[Colored]` job, the last one being the overflow color (run sequentially).
pub const MAX_COLORS: usize = 24;
/// Items per batch of a colored job: colors are small, batches must spread over the workers.
const COLOR_BATCH_ITEMS: u32 = 256;

/// A `[Colored]` job's view of its coloring.
#[derive(Default)]
struct Coloring {
    /// Index into `Executor::colors` (shared by jobs with the same colored instances).
    shared: usize,
    /// `Colors::version` the batches were built for.
    version: u64,
    /// First batch of each color (`MAX_COLORS + 1` entries).
    batch_starts: Vec<u32>,
    /// Indexed segments per color (end index), filled while building segments.
    iseg_ends: Vec<usize>,
}

/// Graph coloring of `[Colored]` instances (spec 08 §4.2): within one color no two instances
/// reach the same target through the colored fields, so the color's batches may run in parallel.
/// Shared by every job with the same colored fields, RWLookup components and filters (a solver's
/// warm start, solve and relax color once).
#[derive(Default)]
struct Colors {
    colored: Vec<(u32, u16)>,
    rw: Vec<u32>,
    required: Vec<u32>,
    without: Vec<u32>,
    /// Streams the coloring depends on (the colored instances' required and excluded components).
    deps: Vec<u32>,
    epoch: Option<u64>,
    /// `Fabric::epoch_of(rw)` at the last coloring: when it changes, everything is recolored.
    rw_epoch: Option<u64>,
    /// Per instance id: its color (UNCOLORED: none), its handles and the targets that count.
    assigned: Vec<u8>,
    handles: Vec<u64>,
    targets: Vec<u32>,
    /// Bumped by every recoloring.
    version: u64,
    /// Instance ids per color, ascending; `colors[MAX_COLORS - 1]` is the overflow color.
    colors: Vec<Vec<u32>>,
    /// Per color: the targets taken so far (bitset over ids).
    bits: Vec<Vec<u64>>,
    /// Id pages of all targets: RWLookup writes there (stamped for watched columns).
    target_pages: Vec<u32>,
    /// Recolor at the next prepare (host writes may have retargeted handles).
    stale: bool,
}

const UNCOLORED: u8 = u8::MAX;

/// Greedy coloring in id order (deterministic for a given history). A handle counts if its target
/// has every component the jobs write through `RWLookup` (a stale handle whose id was reused counts
/// too: harmless); instances without such targets go to color 0.
///
/// Incremental like box3d's persistent graph colors: instances keep their color while their
/// handles are unchanged; removed instances free their targets, new or retargeted ones are colored
/// against the current colors in id order. `full`: start over (the written components' streams
/// changed, so which handles count may have changed, or the host wrote the fabric).
fn color_job(f: &Fabric, c: &mut Colors, full: bool) {
    let ncol = MAX_COLORS - 1;
    let k = c.colored.len();
    let cap = (f.id_page_end() as usize) << PAGE_BITS;
    if full {
        c.assigned.clear();
        c.handles.clear();
        c.targets.clear();
        c.bits.iter_mut().for_each(|b| b.clear());
    }
    c.assigned.resize(cap, UNCOLORED);
    c.handles.resize(cap * k, u64::MAX);
    c.targets.resize(cap * k, u32::MAX);
    c.bits.resize_with(ncol, Vec::new);
    for b in &mut c.bits {
        b.resize(cap / 64, 0);
    }
    c.stale = false;
    let comp = c.colored[0].0;
    let refs: Vec<se_fabric::FieldRef> = c
        .colored
        .iter()
        .map(|&(cc, index)| se_fabric::FieldRef { comp: cc, index, size: 8, scalar: se_fabric::Scalar::U64, lanes: 1 })
        .collect();
    let mut hs = vec![0u64; k];
    let mut t: Vec<u32> = Vec::with_capacity(k);
    let mut cols: Vec<*const u64> = vec![std::ptr::null(); k];
    // frees the targets an instance holds in its color
    let release = |c: &mut Colors, id: usize| {
        let col = c.assigned[id];
        if col != UNCOLORED && (col as usize) < ncol {
            for x in &c.targets[id * k..id * k + k] {
                if *x != u32::MAX {
                    c.bits[col as usize][*x as usize / 64] &= !(1 << (x % 64));
                }
            }
        }
        c.assigned[id] = UNCOLORED;
        c.targets[id * k..id * k + k].fill(u32::MAX);
    };
    for page in 0..f.id_page_end() {
        let mask = match f.page_loc(comp, page) {
            Some(PageLoc::Linear { block, slot }) => {
                let p = f.presence_raw(block);
                let mut m = [0u64; WORDS_PER_PAGE];
                for (w, x) in m.iter_mut().enumerate() {
                    *x = unsafe { *p.add(slot as usize / 64 + w) };
                }
                // excluded instances ([Without]) take no color
                for &wc in &c.without {
                    match f.page_loc(wc, page) {
                        Some(PageLoc::Linear { block, slot }) => {
                            let p = f.presence_raw(block);
                            for (w, x) in m.iter_mut().enumerate() {
                                *x &= !unsafe { *p.add(slot as usize / 64 + w) };
                            }
                        }
                        Some(PageLoc::Lookup { block }) => {
                            let (wm, _) = lookup_page_mask(f, block, page);
                            for (x, y) in m.iter_mut().zip(wm) {
                                *x &= !y;
                            }
                        }
                        None => {}
                    }
                }
                for (q, r) in refs.iter().enumerate() {
                    cols[q] = match f.page_loc(r.comp, page) {
                        Some(PageLoc::Linear { block, slot }) => unsafe {
                            (f.column_raw(block, r.index).0 as *const u64).add(slot as usize)
                        },
                        _ => std::ptr::null(),
                    };
                }
                m
            }
            Some(PageLoc::Lookup { block }) => {
                cols.iter_mut().for_each(|x| *x = std::ptr::null());
                lookup_page_mask(f, block, page).0
            }
            None => [0u64; WORDS_PER_PAGE],
        };
        for bit in 0..PAGE as usize {
            let id = ((page as usize) << PAGE_BITS) + bit;
            if mask[bit / 64] >> (bit % 64) & 1 == 0 {
                if c.assigned[id] != UNCOLORED {
                    release(c, id); // gone
                }
                continue;
            }
            for (q, r) in refs.iter().enumerate() {
                hs[q] = if cols[q].is_null() {
                    f.read::<u64>(id as u32, *r).unwrap_or(u64::MAX)
                } else {
                    unsafe { cols[q].add(bit).read_unaligned() }
                };
            }
            if c.assigned[id] != UNCOLORED && c.handles[id * k..id * k + k] == hs[..] {
                continue; // unchanged: keeps its color
            }
            release(c, id);
            t.clear();
            for &h in &hs {
                let h = se_fabric::Handle(h);
                if h != se_fabric::Handle::NULL && c.rw.iter().all(|&rc| f.has(h.id(), rc)) && !t.contains(&h.id()) {
                    t.push(h.id());
                }
            }
            let free = |b: &Vec<u64>| t.iter().all(|&x| b[x as usize / 64] >> (x % 64) & 1 == 0);
            let col = (0..ncol).find(|&q| free(&c.bits[q])).unwrap_or(ncol);
            if col < ncol {
                for &x in &t {
                    c.bits[col][x as usize / 64] |= 1 << (x % 64);
                }
            }
            c.assigned[id] = col as u8;
            c.handles[id * k..id * k + k].copy_from_slice(&hs);
            for (q, &x) in t.iter().enumerate() {
                c.targets[id * k + q] = x;
            }
        }
    }
    // color lists in id order, and the pages of all targets
    c.colors.resize_with(MAX_COLORS, Vec::new);
    c.colors.iter_mut().for_each(|v| v.clear());
    let mut pages = vec![false; f.id_page_end() as usize];
    for (id, &col) in c.assigned.iter().enumerate() {
        if col != UNCOLORED {
            c.colors[col as usize].push(id as u32);
            for &x in &c.targets[id * k..id * k + k] {
                if x != u32::MAX {
                    pages[(x >> PAGE_BITS) as usize] = true;
                }
            }
        }
    }
    c.target_pages.clear();
    c.target_pages.extend(pages.iter().enumerate().filter(|p| *p.1).map(|p| p.0 as u32));
}

/// One segment: consecutive pages whose column components stay in the same blocks.
#[derive(Clone, Copy)]
struct Segment {
    page: u32,
    pages: u32,
    mask_start: usize, // into Scratch::mask (WORDS_PER_PAGE per page)
    cols_start: usize, // into Scratch::cols (one base pointer per column)
}

/// One indexed segment: `n` items; `x<j>` arrays then `ids` at `xs_start` (comp-major, `n`
/// each); column base pointers (slot 0 of each block) and element capacities at `cols_start`.
#[derive(Clone, Copy)]
struct ISegment {
    n: u32,
    xs_start: usize,
    cols_start: usize,
}

/// Entry strategy a batch ran with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchKind {
    Direct,
    Masked,
    Indexed,
}

/// One batch. Direct/Masked: whole pages `[first, first + n)` of segment `seg`.
/// Indexed: items `[first, first + n)` of indexed segment `seg`.
#[derive(Clone, Copy, Debug)]
struct Batch {
    kind: BatchKind,
    seg: u32,
    first: u32,
    n: u32,
}

#[derive(Default)]
struct Scratch {
    segments: Vec<Segment>,
    isegments: Vec<ISegment>,
    batches: Vec<Batch>,
    mask: Vec<u64>,
    cols: Vec<*mut u8>,
    caps: Vec<u32>,                   // parallel to `cols` (element capacity, Indexed only)
    reps: Vec<u32>,                   // parallel to `cols`: elements per instance (LinearN)
    used: Vec<*mut u8>,               // parallel to `cols`: `used` column at the segment's first slot
    ranges: Vec<(*const u32, usize)>, // parallel to `cols`: LookupN range column (words), Indexed only
    xs: Vec<u32>,                     // indexed segment item arrays
    tmp: Vec<Vec<u32>>,               // per column component + ids, current indexed segment
    blocks: Vec<(BlockRef, u32)>,     // per required component, current page (block, slot or cursor)
    lookup: Vec<bool>,                // per required component: Lookup1 on the current page
    prev: Vec<(BlockRef, u32)>,       // per column component, previous page (linear segment)
    iprev: Vec<BlockRef>,             // per column component, current indexed segment
    iseg_ends: Vec<usize>,            // uncolored jobs: indexed segment count per pass (one pass)
    batch_starts: Vec<u32>,           // uncolored jobs: first batch per pass
}

/// Per-run statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunStats {
    pub segments: u32,
    pub direct_batches: u32,
    pub masked_batches: u32,
    pub indexed_batches: u32,
    /// Pages in linear segments.
    pub pages: u32,
    /// Items (instances) in indexed segments.
    pub indexed_items: u32,
}

/// 256-bit mask of the ids of page `page` present in Lookup1 block `b`, and the index of the
/// first key at or after the page.
fn lookup_page_mask(f: &Fabric, b: BlockRef, page: u32) -> ([u64; WORDS_PER_PAGE], u32) {
    let (keys, count) = f.lookup_keys(b);
    let lo = page << PAGE_BITS;
    let first = f.lookup_lower_bound(b, lo);
    let mut m = [0u64; WORDS_PER_PAGE];
    let mut i = first;
    while i < count {
        let k = unsafe { *keys.add(i as usize) };
        if k >= lo + PAGE {
            break;
        }
        let bit = k - lo;
        m[(bit / 64) as usize] |= 1 << (bit % 64);
        i += 1;
    }
    (m, first)
}

/// Closes the open indexed segment (moves its item arrays into `xs`).
fn close_indexed(s: &mut Scratch, open: &mut bool, cols_start: usize) {
    if !*open {
        return;
    }
    *open = false;
    let n = s.tmp.last().map_or(0, |t| t.len()) as u32;
    let xs_start = s.xs.len();
    for t in &mut s.tmp {
        s.xs.extend_from_slice(t);
        t.clear();
    }
    s.isegments.push(ISegment { n, xs_start, cols_start });
}

pub struct Executor {
    jobs: Vec<ExecJob>,
    /// `[GpuJob]` jobs of the module (spec 12): the renderer runs them.
    gpu_jobs: se_slang::GpuJobSet,
    /// One stream per command type some job buffers or consumes, ordered by command id.
    streams: Vec<CommandStream>,
    command_names: Vec<(u32, String)>,
    changes: Vec<ChangeCol>,
    /// Advanced once per level and sync point; stamps and detector runs compare against it.
    tick: u32,
    /// Payload words of the WorldCommands gathered at the last sync point.
    payload: Vec<u32>,
    /// `gather_world` scratch: (record offset, spawn number) of one segment's spawns.
    seg_spawns: Vec<(u32, u32)>,
    /// Spatial domain indexes some job queries (M6a).
    indexes: Vec<DomainIndex>,
    /// Per component: the handle of the global singleton holding it (`set_global`), for the
    /// fabric table (spec 14 §7: scopes are fabric data).
    globals: Vec<u64>,
    /// Graph colorings of `[Colored]` jobs, shared between jobs (spec 08 §4.2).
    colors: Vec<Colors>,
    /// Gather scratch: segment copies (stream, source address, bytes, offset) and stream lengths.
    copies: Vec<(usize, usize, usize, usize)>,
    grown: Vec<usize>,
    bases: Vec<usize>,
    /// Animation channels (A1).
    channels: Vec<ChannelInfo>,
    _lib: Library, // keep entries valid
}

/// Default batch target: ~256 KiB of touched data (fits a 1 MiB L2), and never fewer than
/// 16 pages (4096 slots): a kernel call costs ~50-60 ns (spike S4).
const DEFAULT_BATCH_BYTES: usize = 256 * 1024;
const MIN_BATCH_PAGES: usize = 16;
const MAX_BATCH_PAGES: usize = 64;

/// Job handle (index), resolved once by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobId(pub usize);

impl Executor {
    pub fn load(module: JobModule) -> Result<Executor, ExecError> {
        let lib = Library::load(&module.dll).map_err(ExecError::Load)?;
        let gpu_jobs_of_module = module.gpu.clone();
        let mut jobs = Vec::new();
        for job in module.jobs {
            let direct = Entry::new(&lib, &job, Strategy::Direct, &module.entries)?;
            let masked = Entry::new(&lib, &job, Strategy::Masked, &module.entries)?;
            let indexed = Entry::new(&lib, &job, Strategy::Indexed, &module.entries)?;
            let per_slot = job.decl.bytes_per_slot().max(1);
            let batch_pages = match job.decl.batch_bytes {
                Some(b) => (b / per_slot / PAGE as usize).clamp(1, MAX_BATCH_PAGES),
                None => (DEFAULT_BATCH_BYTES / per_slot / PAGE as usize).clamp(MIN_BATCH_PAGES, MAX_BATCH_PAGES),
            } as u32;
            let buffers = job
                .buffers
                .iter()
                .map(|e| RecordBuf {
                    command: e.command,
                    seg: Segments { stride: e.layout.stride, per_slot: e.per_slot, counters: 1, ..Default::default() },
                })
                .collect();
            let world = job.world.as_ref().map(|(_, w)| Segments { stride: 4, per_slot: *w, counters: 2, ..Default::default() });
            let coloring = (!job.colored.is_empty()).then(Coloring::default);
            let mut deps: Vec<u32> = job.required().chain(job.without.iter().copied()).collect();
            deps.extend(job.lookups.iter().map(|l| l.comp).chain(job.rw_lookups.iter().map(|l| l.comp)));
            deps.extend(job.assets.iter().map(|a| a.asset)); // uploads rebind Asset<T>
            deps.extend([se_fabric::CORE_GENERATION, se_fabric::CORE_PATTERN]);
            deps.sort_unstable();
            deps.dedup();
            jobs.push(ExecJob {
                deps,
                coloring,
                job,
                direct,
                masked,
                indexed,
                batch_pages,
                buffers,
                world,
                stamp_cols: Vec::new(),
                watch: Vec::new(),
                last_run: 0,
                scratch: Scratch::default(),
                built_epoch: None,
                rebuilds: 0,
                queue_keys: Vec::new(),
                queue_kidx: Vec::new(),
            });
        }
        // change tracking only for watched columns: writers of anything else pay nothing
        let mut changes: Vec<ChangeCol> = Vec::new();
        for j in &mut jobs {
            for &(comp, field) in &j.job.changed {
                let ci = match changes.iter().position(|c| c.comp == comp && c.field == field) {
                    Some(ci) => ci,
                    None => {
                        changes.push(ChangeCol { comp, field, stamps: Vec::new() });
                        changes.len() - 1
                    }
                };
                j.watch.push(ci);
            }
        }
        // spatial indexes watch their snapshot fields (M6c: incremental rebuilds)
        for j in &jobs {
            for &(_, d, _) in &j.job.regions {
                for &(comp, field, _) in module.domains.iter().find(|x| x.domain == d).map(|x| x.fields.as_slice()).unwrap_or(&[]) {
                    if !changes.iter().any(|c| c.comp == comp && c.field == field) {
                        changes.push(ChangeCol { comp, field, stamps: Vec::new() });
                    }
                }
            }
        }
        for j in &mut jobs {
            for (k, c) in j.job.columns.iter().enumerate() {
                if let Some(ci) = changes.iter().position(|x| x.comp == c.comp && x.field == c.field && c.access.writes()) {
                    j.stamp_cols.push((k, ci));
                }
            }
        }
        let mut streams: Vec<CommandStream> = Vec::new();
        for j in &jobs {
            let used = j.job.buffers.iter().map(|e| (e.command, &e.layout)).chain(j.job.queue.iter().map(|i| (i.command, &i.layout)));
            for (command, layout) in used {
                if !streams.iter().any(|s| s.command == command) {
                    streams.push(CommandStream {
                        command,
                        layout: layout.clone(),
                        data: Bytes::default(),
                        sorted: Bytes::default(),
                        order: Vec::new(),
                        record_targets: Vec::new(),
                        slots: Vec::new(),
                        chunks: Vec::new(),

                        keys: Vec::new(),
                        first: Vec::new(),
                        count: Vec::new(),
                        stale: 0,
                    });
                }
            }
        }
        streams.sort_by_key(|s| s.command);
        let command_names = module.command_names.clone();
        let mut indexes: Vec<DomainIndex> = Vec::new();
        for j in &jobs {
            for &(_, d, _) in &j.job.regions {
                if !indexes.iter().any(|x| x.info.domain == d) {
                    let info = module
                        .domains
                        .iter()
                        .find(|x| x.domain == d)
                        .cloned()
                        .ok_or_else(|| ExecError::Load(format!("domain {d} missing")))?;
                    let mut ix = DomainIndex::new(info);
                    ix.watch = ix
                        .info
                        .fields
                        .iter()
                        .map(|&(c, fl, _)| changes.iter().position(|x| x.comp == c && x.field == fl).unwrap())
                        .collect();
                    indexes.push(ix);
                }
            }
        }
        // [Colored] jobs with the same colored instances share one coloring (spec 08 §4.2)
        let mut colors: Vec<Colors> = Vec::new();
        for j in &mut jobs {
            let Some(c) = &mut j.coloring else { continue };
            let mut rw: Vec<u32> = j.job.rw_lookups.iter().map(|l| l.comp).collect();
            rw.sort_unstable();
            let mut required: Vec<u32> = j.job.required().collect();
            required.sort_unstable();
            let mut without = j.job.without.clone();
            without.sort_unstable();
            let same = |x: &Colors| x.colored == j.job.colored && x.rw == rw && x.required == required && x.without == without;
            c.shared = match colors.iter().position(same) {
                Some(k) => k,
                None => {
                    let mut deps: Vec<u32> = required.iter().chain(&without).copied().collect();
                    deps.sort_unstable();
                    deps.dedup();
                    colors.push(Colors { colored: j.job.colored.clone(), rw, required, without, deps, ..Default::default() });
                    colors.len() - 1
                }
            };
        }
        Ok(Executor {
            jobs,
            gpu_jobs: gpu_jobs_of_module,
            streams,
            command_names,
            changes,
            tick: 1,
            payload: Vec::new(),
            seg_spawns: Vec::new(),
            indexes,
            globals: Vec::new(),
            colors,
            copies: Vec::new(),
            grown: Vec::new(),
            bases: Vec::new(),
            channels: module.channels.clone(),
            _lib: lib,
        })
    }

    /// Animation channel `path` (`"Component.field"`, A1).
    pub fn channel(&self, path: &str) -> Option<&ChannelInfo> {
        self.channels.iter().find(|c| c.path == path)
    }

    /// The clip key blob of channel `path` for keys `(time, value, event)`: the `AnimKey_<C>_<f>`
    /// asset type and its bytes (`Runtime::add_clip` uploads them). Keys must be ascending, values of
    /// the field's size.
    pub fn clip_bytes<T: Copy>(&self, path: &str, keys: &[(f32, T, u32)]) -> Result<(u32, Vec<u8>), ExecError> {
        let ch = self.channel(path).ok_or_else(|| ExecError::Asset(format!("no animation channel {path}")))?;
        let l = &ch.key_layout;
        let ((to, _), (vo, vs), (eo, _)) = (l.field("t").unwrap(), l.field("v").unwrap(), l.field("event").unwrap());
        if vs != size_of::<T>() {
            return Err(ExecError::Asset(format!("channel {path}: values are {vs} bytes, not {}", size_of::<T>())));
        }
        if keys.windows(2).any(|w| w[0].0 > w[1].0) || keys.iter().any(|k| !k.0.is_finite()) {
            return Err(ExecError::Asset(format!("channel {path}: key times must be finite and ascending")));
        }
        let stride = l.stride;
        let mut bytes = vec![0u8; keys.len() * stride];
        for (i, (t, v, e)) in keys.iter().enumerate() {
            let k = &mut bytes[i * stride..(i + 1) * stride];
            k[to..to + 4].copy_from_slice(&t.to_ne_bytes());
            k[vo..vo + vs].copy_from_slice(unsafe { std::slice::from_raw_parts(v as *const T as *const u8, vs) });
            k[eo..eo + 4].copy_from_slice(&e.to_ne_bytes());
        }
        Ok((ch.keys, bytes))
    }

    /// Copies the uniform values set on `old` (by job and parameter name, where the size is the
    /// same) into this executor: a hot-swapped module keeps its tuning (M5a).
    pub fn adopt_uniforms(&mut self, old: &Executor) {
        // the scope singletons stay (a config reload keeps ids and generations)
        self.globals = old.globals.clone();
        for j in &mut self.jobs {
            let Some(o) = old.jobs.iter().find(|o| o.job.name() == j.job.name()) else { continue };
            for (e, oe) in [(&mut j.direct, &o.direct), (&mut j.masked, &o.masked), (&mut j.indexed, &o.indexed)] {
                for (name, pl) in &e.layout.params {
                    if !name.starts_with("u_") {
                        continue;
                    }
                    if let Some(opl) = oe.layout.params.get(name).filter(|x| x.size == pl.size) {
                        let src = oe.template[opl.offset..opl.offset + pl.size].to_vec();
                        e.template[pl.offset..pl.offset + pl.size].copy_from_slice(&src);
                    }
                }
            }
        }
    }

    /// Marks every id page changed in every watched column (after a reload).
    pub fn mark_all_changed(&mut self, page_end: u32) {
        self.grow_stamps(page_end);
        let tick = self.tick;
        for c in &self.changes {
            for s in &c.stamps[..page_end as usize] {
                s.store(tick, Ordering::Relaxed);
            }
        }
    }

    /// Rebuilds the spatial indexes the given jobs query and binds them into those jobs'
    /// entries (M6a). Returns the number of indexed instances. The runtime calls it at the start
    /// of every phase; neighbors are therefore as of the last sync point.
    pub fn build_indexes(&mut self, jobs: impl Iterator<Item = JobId> + Clone, f: &Fabric) -> u32 {
        self.build_indexes_par(jobs, f, 1, None, true)
    }

    /// [`Executor::build_indexes`] with gather and scatter on `workers` threads through `par`
    /// (the runtime passes its worker pool).
    /// `force`: rebuild from scratch even if nothing tracked changed (the host wrote through
    /// `&mut Fabric`, which change stamps do not see).
    /// Whether the index of `domain`, queried by one of `jobs`, will be rebuilt or updated by the
    /// next `build_indexes_par` (spec 14 S4: then its cell job runs first).
    pub fn index_needs_cells(&self, jobs: impl Iterator<Item = JobId>, domain: u32, f: &Fabric, force: bool) -> bool {
        let mut jobs = jobs;
        if !jobs.any(|j| self.jobs[j.0].job.regions.iter().any(|r| r.1 == domain)) {
            return false;
        }
        let Some(ix) = self.indexes.iter().find(|x| x.info.domain == domain) else { return false };
        if force || ix.built_epoch != Some(f.epoch_of(&ix.deps)) {
            return true;
        }
        let since = ix.built_tick;
        ix.pages.iter().any(|&pg| {
            ix.watch.iter().any(|&ci| self.changes[ci].stamps.get(pg as usize).is_some_and(|s| s.load(Ordering::Relaxed) > since))
        })
    }

    /// The domain a generated cell job (`spatial.<domain>.cells`) writes the cells of.
    pub fn cell_job_domain(&self, j: JobId) -> Option<u32> {
        let name = self.jobs[j.0].job.name().strip_prefix("spatial.")?.strip_suffix(".cells")?;
        self.indexes.iter().find(|x| x.info.name == name).map(|x| x.info.domain)
    }

    pub fn build_indexes_par(
        &mut self,
        jobs: impl Iterator<Item = JobId> + Clone,
        f: &Fabric,
        workers: usize,
        par: Option<Par>,
        force: bool,
    ) -> u32 {
        let mut n = 0;
        let page_end = f.id_page_end();
        self.grow_stamps(page_end);
        for di in 0..self.indexes.len() {
            let d = self.indexes[di].info.domain;
            if !jobs.clone().any(|j| self.jobs[j.0].job.regions.iter().any(|r| r.1 == d)) {
                continue;
            }
            // M6c: rebuild only what changed since the last build
            let (tick, changes) = (self.tick, &self.changes);
            let ix = &mut self.indexes[di];
            let since = ix.built_tick;
            let full = force || ix.built_epoch != Some(f.epoch_of(&ix.deps));
            let mut mode = IndexMode::Full;
            let t0 = std::time::Instant::now();
            if !full {
                let changed: Vec<u32> = ix
                    .pages
                    .iter()
                    .copied()
                    .filter(|&pg| {
                        ix.watch.iter().any(|&ci| changes[ci].stamps.get(pg as usize).is_some_and(|s| s.load(Ordering::Relaxed) > since))
                    })
                    .collect();
                if changed.is_empty() {
                    mode = IndexMode::Reused;
                } else if ix.update(f, &changed, workers, par) {
                    mode = IndexMode::Updated;
                    ix.stats.pages = changed.len() as u32;
                }
            }
            ix.built_epoch = Some(f.epoch_of(&ix.deps));
            ix.built_tick = tick;
            if mode != IndexMode::Full {
                // the check (and in-place update) is the whole cost of this build
                ix.stats = IndexStats { mode, gather_us: t0.elapsed().as_secs_f64() * 1e6, sort_us: 0.0, scatter_us: 0.0, ..ix.stats };
                if mode == IndexMode::Reused {
                    ix.stats.pages = 0;
                }
                n += ix.ids.len() as u32;
                continue; // same buffers: the bound templates stay valid
            }
            self.indexes[di].build(f, workers, par);
            let ix = &self.indexes[di];
            n += ix.ids.len() as u32;
            for ej in &mut self.jobs {
                for e in [&mut ej.direct, &mut ej.masked, &mut ej.indexed] {
                    for (rd, [co, io, no, dno, dnn, neo], cols) in &e.regions {
                        if *rd != d {
                            continue;
                        }
                        let t = &mut e.template;
                        let mut set = |off: usize, bytes: &[u8]| t[off..off + bytes.len()].copy_from_slice(bytes);
                        set(*co, &(ix.cells.as_ptr() as usize).to_ne_bytes());
                        set(co + 8, &ix.cells.len().to_ne_bytes());
                        set(*io, &(ix.ids.as_ptr() as usize).to_ne_bytes());
                        set(io + 8, &ix.ids.len().to_ne_bytes());
                        set(*no, &(ix.cells.len() as u32).to_ne_bytes());
                        set(*neo, &(ix.ids.len() as u32).to_ne_bytes());
                        let dense = if ix.dense.is_empty() { ix.cells.as_ptr() as usize } else { ix.dense.as_ptr() as usize };
                        set(*dno, &dense.to_ne_bytes());
                        set(dno + 8, &ix.dense.len().to_ne_bytes());
                        set(*dnn, &(ix.dense.len() as u32).to_ne_bytes());
                        for (i, &off) in cols.iter().enumerate() {
                            set(off, &(ix.cols[i].words.as_ptr() as usize).to_ne_bytes());
                            set(off + 8, &ix.ids.len().to_ne_bytes());
                        }
                    }
                }
            }
        }
        n
    }

    /// Timings of the last build of spatial domain `domain`'s index.
    pub fn index_stats(&self, domain: u32) -> Option<IndexStats> {
        self.indexes.iter().find(|x| x.info.domain == domain).map(|x| x.stats)
    }

    /// Change-tracks column `field` of component `comp` for a host-side consumer (M8a: the GPU
    /// mirror uploads only pages written since its last upload). Idempotent; returns the change
    /// column for [`Executor::changed_pages`]. Jobs writing the column stamp it from now on.
    pub fn watch(&mut self, comp: u32, field: u16) -> usize {
        if let Some(ci) = self.changes.iter().position(|c| c.comp == comp && c.field == field) {
            return ci;
        }
        self.changes.push(ChangeCol { comp, field, stamps: Vec::new() });
        let ci = self.changes.len() - 1;
        for j in &mut self.jobs {
            for (k, c) in j.job.columns.iter().enumerate() {
                if c.comp == comp && c.field == field && c.access.writes() && !j.stamp_cols.contains(&(k, ci)) {
                    j.stamp_cols.push((k, ci));
                }
            }
        }
        ci
    }

    /// The current change tick: pages written later carry a larger stamp.
    pub fn tick(&self) -> u32 {
        self.tick
    }

    /// Appends the id pages below `page_end` whose stamp in change column `ci` is newer than
    /// `since` (ascending).
    pub fn changed_pages(&self, ci: usize, since: u32, page_end: u32, out: &mut Vec<u32>) {
        let st = &self.changes[ci].stamps;
        for (pg, s) in st.iter().enumerate().take(page_end as usize) {
            if s.load(Ordering::Relaxed) > since {
                out.push(pg as u32);
            }
        }
    }

    /// Batch ranges of a `[Colored]` job after `prepare` (spec 08 §4.2): color `k` is batches
    /// `[r[k], r[k + 1])`; the last color is the overflow color, whose batches must run one
    /// after another. `None` for other jobs.
    pub fn color_ranges(&self, id: JobId) -> Option<&[u32]> {
        self.jobs[id.0].coloring.as_ref().map(|c| c.batch_starts.as_slice())
    }

    /// Instances per color of a `[Colored]` job (diagnostics, tests).
    pub fn color_sizes(&self, id: JobId) -> Option<Vec<usize>> {
        self.jobs[id.0].coloring.as_ref().map(|c| self.colors[c.shared].colors.iter().map(|v| v.len()).collect())
    }

    /// Recolors every `[Colored]` job at its next prepare (the host may have retargeted handles).
    pub fn invalidate_colors(&mut self) {
        for c in &mut self.colors {
            c.stale = true;
        }
    }

    /// Advances the change tick. The runtime calls it before every level and sync point.
    pub fn advance_tick(&mut self) {
        self.tick += 1;
    }

    fn grow_stamps(&mut self, pages: u32) {
        for c in &mut self.changes {
            if c.stamps.len() < pages as usize {
                c.stamps.resize_with(pages as usize, || AtomicU32::new(0));
            }
        }
    }

    /// Marks ids `ids` as changed in every watched column of component `comp` (spawns, added
    /// components, host writes). Detectors see them on their next run.
    pub fn mark_changed(&mut self, comp: u32, ids: std::ops::Range<u32>, page_end: u32) {
        if ids.is_empty() || !self.changes.iter().any(|c| c.comp == comp) {
            return;
        }
        self.grow_stamps(page_end);
        let tick = self.tick;
        for c in self.changes.iter().filter(|c| c.comp == comp) {
            for page in ids.start >> PAGE_BITS..=(ids.end - 1) >> PAGE_BITS {
                c.stamps[page as usize].store(tick, Ordering::Relaxed);
            }
        }
    }

    /// Links the WorldCommands segments of `jobs` (in order, then batch order) into `out`
    /// (payload words in `payload()`). Returns the number of records dropped because a segment
    /// was full.
    pub fn gather_world(&mut self, jobs: impl Iterator<Item = JobId>, out: &mut Vec<WorldCommand>) -> u32 {
        self.payload.clear();
        self.gather_world_more(jobs, out)
    }

    /// `gather_world` keeping the payload of the sync point's earlier gathers (the relation
    /// policy jobs' commands join the phase's, spec 14 P3).
    pub fn gather_world_more(&mut self, jobs: impl Iterator<Item = JobId>, out: &mut Vec<WorldCommand>) -> u32 {
        let mut dropped = 0;
        let mut spawns = 0u32;
        let mut seg_spawns = std::mem::take(&mut self.seg_spawns);
        for id in jobs {
            let Some(wb) = &mut self.jobs[id.0].world else { continue };
            for b in 0..wb.base.len() {
                let (used, lost) = (wb.counts[2 * b], wb.counts[2 * b + 1]);
                dropped += lost;
                let seg = wb.words(b, used as usize);
                let mut i = 0;
                seg_spawns.clear();
                while i + 4 <= seg.len() {
                    let (op, n) = (seg[i] & 0xFF, seg[i] >> 8);
                    let mut h = se_fabric::Handle(seg[i + 2] as u64 | (seg[i + 3] as u64) << 32);
                    // provisional handles name a spawn earlier in the same segment (recorded in
                    // increasing offset order, so a binary search finds it)
                    if h.id() == PROVISIONAL_ID {
                        h = match seg_spawns.binary_search_by_key(&h.generation(), |s| s.0) {
                            Ok(k) => provisional(seg_spawns[k].1),
                            Err(_) => se_fabric::Handle::NULL,
                        };
                    }
                    use abi::*;
                    match op {
                        WCMD_SPAWN => {
                            seg_spawns.push((i as u32, spawns));
                            spawns += 1;
                            out.push(WorldCommand::Spawn(seg[i + 1] as u16));
                        }
                        WCMD_DESPAWN => out.push(WorldCommand::Despawn(h)),
                        WCMD_REMOVE => out.push(WorldCommand::Remove(h, seg[i + 1])),
                        WCMD_CLEAR => out.push(WorldCommand::Clear(h, seg[i + 1])),
                        WCMD_REMOVE_AT => out.push(WorldCommand::RemoveAt(h, seg[i + 1], seg[i + 4])),
                        WCMD_SPAWN_TEMPLATE => {
                            seg_spawns.push((i as u32, spawns));
                            spawns += 1;
                            out.push(WorldCommand::SpawnTemplate(seg[i + 1]));
                        }
                        WCMD_SET => {
                            let at = self.payload.len() as u32;
                            self.payload.extend_from_slice(&seg[i + 4..i + 4 + n as usize]);
                            renumber_handles(&mut self.payload[at as usize..], &seg_spawns);
                            out.push(WorldCommand::Set(h, seg[i + 1], (at, n)));
                        }
                        WCMD_ATTACH | WCMD_DETACH => {
                            let mut parent = if op == WCMD_ATTACH {
                                se_fabric::Handle(seg[i + 4] as u64 | (seg[i + 5] as u64) << 32)
                            } else {
                                se_fabric::Handle::NULL
                            };
                            if parent.id() == PROVISIONAL_ID {
                                parent = match seg_spawns.binary_search_by_key(&parent.generation(), |s| s.0) {
                                    Ok(k) => provisional(seg_spawns[k].1),
                                    Err(_) => se_fabric::Handle::NULL,
                                };
                            }
                            out.push(WorldCommand::Attach(h, parent, seg[i + 1]));
                        }
                        WCMD_ADD | WCMD_PUSH => {
                            let p = (n > 0).then(|| {
                                let at = self.payload.len() as u32;
                                self.payload.extend_from_slice(&seg[i + 4..i + 4 + n as usize]);
                                renumber_handles(&mut self.payload[at as usize..], &seg_spawns);
                                (at, n)
                            });
                            out.push(if op == WCMD_PUSH {
                                WorldCommand::Push(h, seg[i + 1], p)
                            } else {
                                WorldCommand::Add(h, seg[i + 1], p)
                            });
                        }
                        // an opcode this glue does not know (a newer fabric.slang): skipped
                        _ => {}
                    }
                    i += 4 + n as usize;
                }
                wb.counts[2 * b] = 0;
                wb.counts[2 * b + 1] = 0;
            }
        }
        self.seg_spawns = seg_spawns;
        dropped
    }

    /// Payload words of the last `gather_world`.
    pub fn payload(&self) -> &[u32] {
        &self.payload
    }

    /// The payload words, writable: the sync point resolves provisional handles in values.
    pub fn payload_mut(&mut self) -> &mut [u32] {
        &mut self.payload
    }

    /// Name of command type `command` (for diagnostics).
    pub fn command_name(&self, command: u32) -> String {
        self.command_names.iter().find(|(e, _)| *e == command).map_or_else(|| format!("#{command}"), |(_, n)| n.clone())
    }

    /// The command type named `name`, if a job buffers or consumes it.
    pub fn command_id(&self, name: &str) -> Option<u32> {
        self.command_names.iter().find(|(_, n)| n == name).map(|&(e, _)| e)
    }

    /// Commands the runtime posts itself (spec 14 P3: `Orphaned` for the relation policy job):
    /// forgets the stream's commands, appends `records` (C layout, the stream's stride each) and
    /// delivers them to their targets. False if no job consumes the type.
    pub fn post_commands(&mut self, command: u32, records: &[u8], f: &Fabric) -> bool {
        let Some(s) = self.streams.iter_mut().find(|s| s.command == command) else { return false };
        s.clear();
        s.data.extend(records);
        s.deliver(f, None);
        true
    }

    /// This frame's commands of type `command`, if a job buffers or consumes it.
    pub fn stream(&self, command: u32) -> Option<&CommandStream> {
        self.streams.iter().find(|s| s.command == command)
    }

    /// Every command stream.
    pub fn command_streams(&self) -> impl Iterator<Item = &CommandStream> {
        self.streams.iter()
    }

    /// Forgets the previous frame's commands (commands live one frame).
    pub fn clear_streams(&mut self) {
        for s in &mut self.streams {
            s.clear();
        }
    }

    /// Links the record segments of `jobs` (in the given order, then batch order) into the command
    /// streams and rebuilds the per-target delivery of every keyed stream that grew. Called at a
    /// sync point, after structural commands, so stale targets are already dead.
    pub fn gather_commands(&mut self, jobs: impl Iterator<Item = JobId>, f: &Fabric) -> GatherStats {
        self.gather_commands_par(jobs, f, None)
    }

    /// `gather_commands` with delivery work on the pool (`par`: run on every worker, and the
    /// worker count). The result is the same.
    pub fn gather_commands_par(&mut self, jobs: impl Iterator<Item = JobId>, f: &Fabric, par: Option<(Par, usize)>) -> GatherStats {
        let mut st = GatherStats::default();
        let mut grew = 0u64; // bit per stream (index)
        // where every batch segment goes: (stream, source, bytes, offset in the stream), in
        // gather order; then the copies run on the workers (TQ4)
        self.copies.clear();
        self.grown.clear();
        self.grown.extend(self.streams.iter().map(|s| s.data.len));
        for id in jobs {
            let ej = &mut self.jobs[id.0];
            for rb in &mut ej.buffers {
                let si = self.streams.iter().position(|s| s.command == rb.command).unwrap();
                let eb = &mut rb.seg;
                for b in 0..eb.counts.len() {
                    let n = eb.counts[b];
                    let k = n.min(eb.cap[b]);
                    st.overflow += n - k;
                    st.records += k;
                    if k > 0 {
                        let (at, len) = (eb.base[b] as usize * eb.stride, k as usize * eb.stride);
                        self.copies.push((si, eb.data.words.as_ptr() as usize + at, len, self.grown[si]));
                        self.grown[si] += len;
                        grew |= 1 << si.min(63);
                    }
                    eb.counts[b] = 0;
                }
            }
        }
        for (si, s) in self.streams.iter_mut().enumerate() {
            s.data.set_len(self.grown[si]);
        }
        {
            self.bases.clear();
            self.bases.extend(self.streams.iter_mut().map(|s| s.data.words.as_mut_ptr() as usize));
            let (copies, bases) = (SyncRef(&self.copies), SyncRef(&self.bases));
            let bytes = self.copies.iter().map(|c| c.2).sum::<usize>();
            run(par, bytes / 1024, &|w: usize, t: usize| {
                let c = copies.get();
                for &(si, src, len, off) in &c[w * c.len() / t..(w + 1) * c.len() / t] {
                    unsafe { std::ptr::copy_nonoverlapping(src as *const u8, (bases.get()[si] as *mut u8).add(off), len) };
                }
            });
        }
        for (si, s) in self.streams.iter_mut().enumerate() {
            if grew & (1 << si.min(63)) != 0 {
                s.deliver(f, par);
            }
        }
        st
    }

    /// The module's GPU jobs (spec 12 §3), for `se_render::Renderer::load_gpu_jobs`.
    pub fn gpu_jobs(&self) -> &se_slang::GpuJobSet {
        &self.gpu_jobs
    }

    pub fn job_id(&self, name: &str) -> Result<JobId, ExecError> {
        self.jobs.iter().position(|j| j.job.name() == name).map(JobId).ok_or_else(|| ExecError::UnknownJob(name.into()))
    }

    pub fn job(&self, id: JobId) -> &Job {
        &self.jobs[id.0].job
    }

    /// Sets a uniform parameter (`"k"`, `"frame.dt"`) of a job from raw bytes.
    pub fn set_uniform_bytes(&mut self, id: JobId, path: &str, bytes: &[u8]) -> Result<(), ExecError> {
        let j = &mut self.jobs[id.0];
        j.direct.set_uniform(path, bytes)?;
        j.masked.set_uniform(path, bytes)?;
        j.indexed.set_uniform(path, bytes)
    }

    pub fn set_uniform<T: Copy>(&mut self, id: JobId, path: &str, v: T) -> Result<(), ExecError> {
        let bytes = unsafe { std::slice::from_raw_parts(&v as *const T as *const u8, size_of::<T>()) };
        self.set_uniform_bytes(id, path, bytes)
    }

    /// Builds the job's segments over the current fabric state.
    // one pass per color indexes the shared coloring (borrowed beside the job)
    #[allow(clippy::needless_range_loop)]
    fn build_segments(&mut self, id: JobId, f: &Fabric) {
        let ej = &mut self.jobs[id.0];
        // colored jobs: recolor (once for all jobs sharing the coloring) when its streams change
        // or after host writes (spec 08 §4.2)
        if let Some(c) = &ej.coloring {
            let sh = &mut self.colors[c.shared];
            let e = f.epoch_of(&sh.deps);
            let rw = f.epoch_of(&sh.rw);
            if sh.stale || sh.epoch != Some(e) || sh.rw_epoch != Some(rw) {
                // the written components' structure decides which handles count: start over
                color_job(f, sh, sh.stale || sh.rw_epoch != Some(rw));
                sh.epoch = Some(e);
                sh.rw_epoch = Some(rw);
                sh.version += 1;
            }
        }
        let recolored = ej.coloring.as_ref().is_some_and(|c| c.version != self.colors[c.shared].version);
        // rebuilt when a stream the job depends on changed; queue jobs follow this frame's
        // command targets and detectors their change stamps: rebuilt on every prepare
        let epoch = f.epoch_of(&ej.deps);
        if ej.built_epoch == Some(epoch) && ej.job.queue.is_none() && ej.watch.is_empty() && !recolored {
            return;
        }
        // queue jobs whose targets are this frame's again (long-running tracks): same items, same
        // batches; only where each item's commands start and how many there are moved
        if let Some(ib) = &ej.job.queue
            && ej.built_epoch == Some(epoch)
            && ej.watch.is_empty()
            && ej.coloring.is_none()
        {
            let st = self.streams.iter().find(|s| s.command == ib.command).unwrap();
            if ej.queue_keys == st.keys {
                let ncomp = ej.job.column_comps.len();
                let (s, kidx) = (&mut ej.scratch, &ej.queue_kidx);
                let mut g = 0usize;
                for seg in &s.isegments {
                    let n = seg.n as usize;
                    let (fo, co) = (seg.xs_start + (ncomp + 1) * n, seg.xs_start + (ncomp + 2) * n);
                    for i in 0..n {
                        let k = kidx[g] as usize;
                        s.xs[fo + i] = st.first[k];
                        s.xs[co + i] = st.count[k];
                        g += 1;
                    }
                }
                return;
            }
        }
        ej.queue_kidx.clear();
        // colored jobs keep these per coloring, others in their scratch (no allocation per rebuild)
        let mut iseg_ends = std::mem::take(ej.coloring.as_mut().map_or(&mut ej.scratch.iseg_ends, |c| &mut c.iseg_ends));
        iseg_ends.clear();
        let passes = ej.coloring.as_ref().map_or(1, |c| self.colors[c.shared].colors.len());
        let (changes, since) = (&self.changes, ej.last_run);
        let changed =
            |page: u32| ej.watch.iter().any(|&ci| changes[ci].stamps.get(page as usize).is_some_and(|s| s.load(Ordering::Relaxed) > since));
        let queue = ej.job.queue.as_ref().map(|ib| self.streams.iter().find(|s| s.command == ib.command).unwrap());
        ej.built_epoch = Some(epoch);
        ej.rebuilds += 1;
        for e in [&mut ej.direct, &mut ej.masked, &mut ej.indexed] {
            e.bind_lookups(&ej.job, f, &self.globals);
        }
        let job = &ej.job;
        let s = &mut ej.scratch;
        s.segments.clear();
        s.isegments.clear();
        s.mask.clear();
        s.cols.clear();
        s.caps.clear();
        s.reps.clear();
        s.used.clear();
        s.ranges.clear();
        s.xs.clear();
        let ncomp = job.column_comps.len();
        let required: usize = job.required().count();
        s.blocks.clear();
        s.blocks.resize(required, (BlockRef::NONE, 0));
        s.lookup.clear();
        s.lookup.resize(required, false);
        s.prev.clear();
        s.prev.resize(ncomp, (BlockRef::NONE, 0));
        s.iprev.clear();
        s.iprev.resize(ncomp, BlockRef::NONE);
        // per item: x<j> for each column component, the id, and (queue jobs) first/count
        let extra = if queue.is_some() { 3 } else { 1 };
        s.tmp.resize_with(ncomp + extra, Vec::new);
        for t in &mut s.tmp {
            t.clear();
        }
        let (mut iopen, mut icols) = (false, 0usize);
        let mut open;
        let mut kcur = 0usize; // queue: first command target at or after the current page
        // one pass per color for colored jobs (their batches must not mix colors), else one
        for pass in 0..passes {
            let filter: Option<&[u32]> = ej.coloring.as_ref().map(|c| self.colors[c.shared].colors[pass].as_slice());
            let mut fcur = 0usize;
            open = false;
            for page in 0..f.id_page_end() {
                let mut words = [u64::MAX; WORDS_PER_PAGE];
                let mut ok = true;
                let mut indexed = false;
                if let Some(keys) = filter {
                    // only the color's instances, as items (like command targets)
                    let lo = page << PAGE_BITS;
                    while fcur < keys.len() && keys[fcur] < lo {
                        fcur += 1;
                    }
                    if fcur == keys.len() {
                        break;
                    }
                    words = [0; WORDS_PER_PAGE];
                    let mut k = fcur;
                    while k < keys.len() && keys[k] < lo + PAGE {
                        let bit = keys[k] - lo;
                        words[(bit / 64) as usize] |= 1 << (bit % 64);
                        k += 1;
                    }
                    if words.iter().all(|&w| w == 0) {
                        continue;
                    }
                    indexed = true;
                }
                if !ej.watch.is_empty() && !changed(page) {
                    open = false;
                    close_indexed(s, &mut iopen, icols);
                    continue;
                }
                if let Some(st) = queue {
                    // only instances with delivered commands take part
                    let lo = page << PAGE_BITS;
                    while kcur < st.keys.len() && st.keys[kcur] < lo {
                        kcur += 1;
                    }
                    words = [0; WORDS_PER_PAGE];
                    let mut k = kcur;
                    while k < st.keys.len() && st.keys[k] < lo + PAGE {
                        let bit = st.keys[k] - lo;
                        words[(bit / 64) as usize] |= 1 << (bit % 64);
                        k += 1;
                    }
                    if words.iter().all(|&w| w == 0) {
                        open = false;
                        close_indexed(s, &mut iopen, icols);
                        continue;
                    }
                    indexed = true;
                }
                for (k, c) in job.required().enumerate() {
                    match f.page_loc(c, page) {
                        Some(PageLoc::Linear { block, slot }) => {
                            s.blocks[k] = (block, slot);
                            s.lookup[k] = false;
                            let p = f.presence_raw(block);
                            for (w, word) in words.iter_mut().enumerate() {
                                *word &= unsafe { *p.add(slot as usize / 64 + w) };
                            }
                        }
                        Some(PageLoc::Lookup { block }) => {
                            let (m, first) = lookup_page_mask(f, block, page);
                            s.blocks[k] = (block, first);
                            s.lookup[k] = true;
                            indexed = true;
                            for (word, mw) in words.iter_mut().zip(m) {
                                *word &= mw;
                            }
                        }
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    for &c in &job.without {
                        match f.page_loc(c, page) {
                            Some(PageLoc::Linear { block, slot }) => {
                                let p = f.presence_raw(block);
                                for (w, word) in words.iter_mut().enumerate() {
                                    *word &= !unsafe { *p.add(slot as usize / 64 + w) };
                                }
                            }
                            Some(PageLoc::Lookup { block }) => {
                                let (m, _) = lookup_page_mask(f, block, page);
                                for (word, mw) in words.iter_mut().zip(m) {
                                    *word &= !mw;
                                }
                            }
                            None => {}
                        }
                    }
                }
                if !ok || words.iter().all(|&w| w == 0) {
                    open = false;
                    close_indexed(s, &mut iopen, icols);
                    continue;
                }
                if indexed {
                    open = false;
                    let extend = iopen && (0..ncomp).all(|j| s.blocks[j].0 == s.iprev[j]);
                    if !extend {
                        close_indexed(s, &mut iopen, icols);
                        icols = s.cols.len();
                        for c in &job.columns {
                            let j = job.column_comps.iter().position(|&x| x == c.comp).unwrap();
                            let b = s.blocks[j].0;
                            let (base, size) = f.column_raw(b, c.field);
                            debug_assert_eq!(size, c.size);
                            let rep = f.block_repeat(b);
                            s.cols.push(base);
                            s.caps.push(f.block_capacity(b) * rep);
                            s.reps.push(rep);
                            s.used.push(f.used_raw(b));
                            let r = f.list_ranges_raw(b);
                            s.ranges.push((r, if r.is_null() { 0 } else { 2 * f.lookup_keys(b).1 as usize }));
                        }
                        for j in 0..ncomp {
                            s.iprev[j] = s.blocks[j].0;
                        }
                        iopen = true;
                    }
                    // items in ascending id order; Lookup1 cursors only move forward within the page
                    let lo = page << PAGE_BITS;
                    for (w, &word) in words.iter().enumerate() {
                        let mut bits = word;
                        while bits != 0 {
                            let bit = w as u32 * 64 + bits.trailing_zeros();
                            bits &= bits - 1;
                            let id = lo + bit;
                            for j in 0..ncomp {
                                let (b, cur) = s.blocks[j];
                                let idx = if s.lookup[j] {
                                    let (keys, _) = f.lookup_keys(b);
                                    let mut c = cur;
                                    while unsafe { *keys.add(c as usize) } < id {
                                        c += 1;
                                    }
                                    debug_assert_eq!(unsafe { *keys.add(c as usize) }, id);
                                    s.blocks[j].1 = c + 1;
                                    c
                                } else {
                                    cur + bit
                                };
                                s.tmp[j].push(idx);
                            }
                            s.tmp[ncomp].push(id);
                            if let Some(st) = queue {
                                while st.keys[kcur] < id {
                                    kcur += 1;
                                }
                                debug_assert_eq!(st.keys[kcur], id);
                                s.tmp[ncomp + 1].push(st.first[kcur]);
                                s.tmp[ncomp + 2].push(st.count[kcur]);
                                ej.queue_kidx.push(kcur as u32);
                            }
                        }
                    }
                    continue;
                }
                close_indexed(s, &mut iopen, icols);
                // Extend the open segment if every column component continues in the same block.
                let extend = open && (0..ncomp).all(|j| s.blocks[j].0 == s.prev[j].0 && s.blocks[j].1 == s.prev[j].1 + PAGE);
                if extend {
                    s.segments.last_mut().unwrap().pages += 1;
                } else {
                    let cols_start = s.cols.len();
                    for c in &job.columns {
                        let j = job.column_comps.iter().position(|&x| x == c.comp).unwrap();
                        let (b, slot) = s.blocks[j];
                        let (base, size) = f.column_raw(b, c.field);
                        debug_assert_eq!(size, c.size);
                        let rep = f.block_repeat(b);
                        s.cols.push(unsafe { base.add(slot as usize * size * rep as usize) });
                        s.caps.push(0);
                        s.reps.push(rep);
                        s.ranges.push((std::ptr::null(), 0));
                        let u = f.used_raw(b);
                        s.used.push(if u.is_null() { u } else { unsafe { u.add(slot as usize) } });
                    }
                    s.segments.push(Segment { page, pages: 1, mask_start: s.mask.len(), cols_start });
                    open = true;
                }
                s.mask.extend_from_slice(&words);
                s.prev[..ncomp].copy_from_slice(&s.blocks[..ncomp]);
            }
            close_indexed(s, &mut iopen, icols);
            iseg_ends.push(s.isegments.len());
        }
        s.batches.clear();
        for (si, seg) in s.segments.iter().enumerate() {
            let mut p0 = 0;
            while p0 < seg.pages {
                let np = ej.batch_pages.min(seg.pages - p0);
                let w0 = seg.mask_start + p0 as usize * WORDS_PER_PAGE;
                let full = s.mask[w0..w0 + np as usize * WORDS_PER_PAGE].iter().all(|&w| w == u64::MAX);
                let kind = if full { BatchKind::Direct } else { BatchKind::Masked };
                s.batches.push(Batch { kind, seg: si as u32, first: p0, n: np });
                p0 += np;
            }
        }
        let items = if ej.coloring.is_some() { COLOR_BATCH_ITEMS } else { ej.batch_pages * PAGE };
        let mut starts = std::mem::take(ej.coloring.as_mut().map_or(&mut s.batch_starts, |c| &mut c.batch_starts));
        starts.clear();
        let mut pass = 0usize;
        starts.push(s.batches.len() as u32);
        for (si, seg) in s.isegments.iter().enumerate() {
            while pass < iseg_ends.len() && si >= iseg_ends[pass] {
                pass += 1;
                starts.push(s.batches.len() as u32);
            }
            let mut i0 = 0;
            while i0 < seg.n {
                let n = items.min(seg.n - i0);
                s.batches.push(Batch { kind: BatchKind::Indexed, seg: si as u32, first: i0, n });
                i0 += n;
            }
        }
        if let Some(c) = &mut ej.coloring {
            let sh = &self.colors[c.shared];
            while starts.len() < sh.colors.len() + 1 {
                starts.push(s.batches.len() as u32);
            }
            c.version = sh.version;
            c.batch_starts = starts;
            c.iseg_ends = iseg_ends;
        } else {
            s.batch_starts = starts;
            s.iseg_ends = iseg_ends;
        }
        if let Some(st) = queue {
            ej.queue_keys.clear();
            ej.queue_keys.extend_from_slice(&st.keys);
        }
        // record segments: per batch, slots (or items) x [PerSlot]
        let slots = || s.batches.iter().map(|b| if b.kind == BatchKind::Indexed { b.n } else { b.n * PAGE });
        for rb in &mut ej.buffers {
            rb.seg.size(slots());
        }
        if let Some(wb) = &mut ej.world {
            wb.size(slots());
        }
    }

    /// Writes the engine `Frame` uniform into every job that takes one. No allocation.
    pub fn set_frame(&mut self, frame: Frame) {
        let bytes = unsafe { std::slice::from_raw_parts(&frame as *const Frame as *const u8, size_of::<Frame>()) };
        for j in &mut self.jobs {
            for e in [&mut j.direct, &mut j.masked, &mut j.indexed] {
                if let Some(off) = e.frame {
                    e.template[off..off + bytes.len()].copy_from_slice(bytes);
                }
            }
        }
    }

    /// Names the global singleton holding component `comp` (scope singletons, spec 10 §7): jobs
    /// reach it through `Global<C>` and the gameplay module's player and team tables.
    /// The global singleton named for component `comp` (`set_global`).
    pub fn global(&self, comp: u32) -> Option<se_fabric::Handle> {
        self.globals.get(comp as usize).filter(|&&h| h != u64::MAX).map(|&h| se_fabric::Handle(h))
    }

    pub fn set_global(&mut self, comp: u32, h: se_fabric::Handle) {
        let c = comp as usize;
        if self.globals.len() <= c {
            self.globals.resize(c + 1, u64::MAX);
        }
        self.globals[c] = h.0;
        // rebind every job's fabric table before its next run
        for ej in &mut self.jobs {
            ej.built_epoch = None;
        }
    }

    /// Leaves instances with tag component `comp` out of every spatial index (inactive pooled
    /// instances, spec 10 §6.2); adding or removing the tag rebuilds the index.
    pub fn exclude_from_indexes(&mut self, comp: u32) {
        for ix in &mut self.indexes {
            ix.exclude = Some(comp);
            if !ix.deps.contains(&comp) {
                ix.deps.push(comp);
                ix.deps.sort_unstable();
            }
            ix.built_epoch = None;
        }
    }

    /// How often job `id` rebuilt its segments (structure it depends on changed).
    pub fn rebuilds(&self, id: JobId) -> u32 {
        self.jobs[id.0].rebuilds
    }

    pub fn job_count(&self) -> usize {
        self.jobs.len()
    }

    /// Builds (or reuses, while the structural epoch is unchanged) the job's segments and
    /// batches. Returns the number of batches.
    pub fn prepare(&mut self, id: JobId, f: &Fabric) -> usize {
        if !self.jobs[id.0].stamp_cols.is_empty() || !self.jobs[id.0].watch.is_empty() {
            self.grow_stamps(f.id_page_end());
        }
        self.build_segments(id, f);
        let tick = self.tick;
        // RWLookup writes reach other instances: stamp their pages in the watched columns of
        // the written components, as of this level (spec 08 §4.2)
        if let Some(c) = &self.jobs[id.0].coloring {
            for l in &self.jobs[id.0].job.rw_lookups {
                for col in self.changes.iter().filter(|x| x.comp == l.comp) {
                    for &p in &self.colors[c.shared].target_pages {
                        if let Some(s) = col.stamps.get(p as usize) {
                            s.store(tick, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        let ej = &mut self.jobs[id.0];
        if !ej.watch.is_empty() {
            ej.last_run = tick; // later writes (stamped with a larger tick) show up next run
        }

        if let Some(wb) = &mut ej.world {
            wb.reset();
        }
        for rb in &mut ej.buffers {
            rb.seg.reset();
        }
        ej.scratch.batches.len()
    }

    /// Stamps the id pages batch `b` wrote, for every watched column the job writes.
    fn stamp(&self, ej: &ExecJob, b: usize) {
        if ej.stamp_cols.is_empty() {
            return;
        }
        let sc = &ej.scratch;
        let batch = sc.batches[b];
        let tick = self.tick;
        for &(_, ci) in &ej.stamp_cols {
            let st = &self.changes[ci].stamps;
            if batch.kind == BatchKind::Indexed {
                let seg = sc.isegments[batch.seg as usize];
                let ncomp = ej.job.column_comps.len();
                let ids = &sc.xs[seg.xs_start + ncomp * seg.n as usize..][..seg.n as usize];
                let mut last = u32::MAX;
                for &id in &ids[batch.first as usize..(batch.first + batch.n) as usize] {
                    if id >> PAGE_BITS != last {
                        last = id >> PAGE_BITS;
                        st[last as usize].store(tick, Ordering::Relaxed);
                    }
                }
            } else {
                let p0 = sc.segments[batch.seg as usize].page + batch.first;
                for page in p0..p0 + batch.n {
                    st[page as usize].store(tick, Ordering::Relaxed);
                }
            }
        }
    }

    /// Writes the batch's record segments and the queue stream into the parameter block.
    unsafe fn bind_commands(&self, ej: &ExecJob, e: &Entry, pb: &mut ParamBlock, b: usize) {
        unsafe {
            if let (Some(offs), Some(wb)) = (e.world, &ej.world) {
                wb.bind(pb, offs, b);
            }
            for (rb, &offs) in ej.buffers.iter().zip(&e.buffers) {
                rb.seg.bind(pb, offs, b);
            }
            if let (Some([vo, _, _]), Some(ib)) = (e.queue, &ej.job.queue) {
                let s = self.streams.iter().find(|s| s.command == ib.command).unwrap();
                put(pb, vo, s.sorted.words.as_ptr());
                put(pb, vo + 8, s.sorted.len / s.layout.stride);
            }
        }
    }

    /// Runs batch `b` of a prepared job and reports the strategy it used.
    ///
    /// # Safety
    /// The job must have been prepared against the current fabric state (no structural change
    /// since), the fabric must outlive the call, and no other thread may access the columns this
    /// batch writes. The runtime guarantees this through the plan (spec 03 §4).
    pub unsafe fn dispatch_batch(&self, id: JobId, b: usize) -> BatchKind {
        let ej = &self.jobs[id.0];
        let sc = &ej.scratch;
        let batch = sc.batches[b];
        let mut globals = [0u8; 16];
        let mut pb = ParamBlock([0; PARAM_BLOCK]);
        if batch.kind == BatchKind::Indexed {
            let seg = sc.isegments[batch.seg as usize];
            let e = &ej.indexed;
            pb.0[..e.layout.size].copy_from_slice(&e.template[..e.layout.size]);
            let n = batch.n as usize;
            unsafe {
                for k in 0..ej.job.columns.len() {
                    put(&mut pb, e.columns[k], sc.cols[seg.cols_start + k]);
                    put(&mut pb, e.columns[k] + 8, sc.caps[seg.cols_start + k] as usize);
                    if let Some([no, uo, co, ro]) = e.spans[k] {
                        let (rep, used) = (sc.reps[seg.cols_start + k], sc.used[seg.cols_start + k]);
                        let (ranges, words) = sc.ranges[seg.cols_start + k];
                        put(&mut pb, no, rep);
                        put(&mut pb, uo, used);
                        put(&mut pb, uo + 8, if used.is_null() { 0 } else { sc.caps[seg.cols_start + k] as usize / rep as usize });
                        put(&mut pb, co, if !ranges.is_null() { 2u32 } else { !used.is_null() as u32 });
                        put(&mut pb, ro, ranges);
                        put(&mut pb, ro + 8, words);
                    }
                }
                let arr = |j: usize| sc.xs.as_ptr().add(seg.xs_start + j * seg.n as usize + batch.first as usize);
                for (j, &off) in e.xs.iter().enumerate() {
                    put(&mut pb, off, arr(j));
                    put(&mut pb, off + 8, n);
                }
                if let Some(off) = e.ids {
                    put(&mut pb, off, arr(e.xs.len()));
                    put(&mut pb, off + 8, n);
                }
                if let Some([_, bo, co]) = e.queue {
                    put(&mut pb, bo, arr(e.xs.len() + 1));
                    put(&mut pb, bo + 8, n);
                    put(&mut pb, co, arr(e.xs.len() + 2));
                    put(&mut pb, co + 8, n);
                }
                self.bind_commands(ej, e, &mut pb, b);
                put(&mut pb, e.count, n as u32);
                put(&mut pb, e.id_start, 0u32);
                let mut vi = VaryingInput::ONE;
                (e.f)(&mut vi, pb.0.as_mut_ptr() as *mut c_void, globals.as_mut_ptr() as *mut c_void);
            }
            self.stamp(ej, b);
            return BatchKind::Indexed;
        }
        let seg = sc.segments[batch.seg as usize];
        let e = if batch.kind == BatchKind::Direct { &ej.direct } else { &ej.masked };
        let count = (batch.n * PAGE) as usize;
        let first = (batch.first * PAGE) as usize;
        let w0 = seg.mask_start + batch.first as usize * WORDS_PER_PAGE;
        let words = &sc.mask[w0..w0 + batch.n as usize * WORDS_PER_PAGE];
        pb.0[..e.layout.size].copy_from_slice(&e.template[..e.layout.size]);
        unsafe {
            for (k, c) in ej.job.columns.iter().enumerate() {
                let rep = sc.reps[seg.cols_start + k] as usize;
                let base = sc.cols[seg.cols_start + k].add(first * c.size * rep);
                put(&mut pb, e.columns[k], base);
                put(&mut pb, e.columns[k] + 8, count * rep);
                if let Some([no, uo, co, _]) = e.spans[k] {
                    let used = sc.used[seg.cols_start + k];
                    put(&mut pb, no, rep as u32);
                    put(&mut pb, uo, if used.is_null() { used } else { used.add(first) });
                    put(&mut pb, uo + 8, if used.is_null() { 0 } else { count });
                    put(&mut pb, co, !used.is_null() as u32);
                }
            }
            if let Some(m) = e.mask {
                // The kernel reads StructuredBuffer<uint>: same bytes (little-endian),
                // count in 32-bit words.
                put(&mut pb, m, words.as_ptr());
                put(&mut pb, m + 8, words.len() * 2);
            }
            debug_assert!(ej.job.queue.is_none(), "queue jobs always run Indexed");
            self.bind_commands(ej, e, &mut pb, b);
            put(&mut pb, e.count, count as u32);
            put(&mut pb, e.id_start, (seg.page << PAGE_BITS) + first as u32);
            let mut vi = VaryingInput::ONE;
            (e.f)(&mut vi, pb.0.as_mut_ptr() as *mut c_void, globals.as_mut_ptr() as *mut c_void);
        }
        self.stamp(ej, b);
        batch.kind
    }

    /// Runs one job over the fabric on the calling thread. `&mut Fabric` guarantees that nothing
    /// else reads or changes the fabric while kernels write into its columns.
    pub fn run(&mut self, id: JobId, f: &mut Fabric) -> RunStats {
        self.advance_tick();
        // the cells of the indexes the job queries, from the domains' cell jobs (spec 14 S4)
        for c in 0..self.jobs.len() {
            if let Some(d) = self.cell_job_domain(JobId(c))
                && self.index_needs_cells(std::iter::once(id), d, f, false)
            {
                let n = self.prepare(JobId(c), f);
                for b in 0..n {
                    unsafe { self.dispatch_batch(JobId(c), b) };
                }
            }
        }
        self.build_indexes(std::iter::once(id), f);
        let n = self.prepare(id, f);
        let s = &self.jobs[id.0].scratch;
        let mut st = RunStats {
            segments: (s.segments.len() + s.isegments.len()) as u32,
            pages: s.segments.iter().map(|x| x.pages).sum(),
            indexed_items: s.isegments.iter().map(|x| x.n).sum(),
            ..Default::default()
        };
        for b in 0..n {
            match unsafe { self.dispatch_batch(id, b) } {
                BatchKind::Direct => st.direct_batches += 1,
                BatchKind::Masked => st.masked_batches += 1,
                BatchKind::Indexed => st.indexed_batches += 1,
            }
        }
        st
    }
}

// Executor state is only mutated through `&mut self` (prepare, uniforms). `dispatch_batch(&self)`
// reads it from several threads; the raw column pointers it holds are written by kernels on
// disjoint batches of jobs the plan allows to run together (spec 03 §4).
unsafe impl Sync for Executor {}
unsafe impl Send for Executor {}

unsafe fn put<T: Copy>(pb: &mut ParamBlock, off: usize, v: T) {
    assert!(off + size_of::<T>() <= PARAM_BLOCK);
    unsafe { (pb.0.as_mut_ptr().add(off) as *mut T).write_unaligned(v) }
}
