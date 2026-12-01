//! The Fabric: schema + streams + id-page tables + LF1 blocks + id pools (spec 01 §3–§7, §9–§10).
//!
//! All state lives in arena blocks reachable from the Root Block; `Fabric` itself only owns the
//! arena. Nothing here allocates from the Rust heap.
use crate::arena::{Arena, ArenaConfig, ArenaError, Root};
use crate::block::{BlockHeader, BlockRef, ColumnDesc, Format, Kind};
use crate::schema::{CORE_GENERATION, CORE_PATTERN, PATTERN_NONE, Scalar, Schema, SchemaError};
use crate::{PAGE, PAGE_BITS};
use core::ops::Range;

// ---- directory geometry (spec 01 §6.2) ---------------------------------------------------------
const L1_BITS: u32 = 12; // L1: page >> 12 -> BlockRef of an L2 block (4096 x u32 = 16 KiB)
const L2_BITS: u32 = 12; // L2: page & 0xFFF -> PageEntry (4096 x u64 = 32 KiB)
// The 64-byte header pushes a 2^n-byte table into the next order. The spare half is reserved
// (e.g. per-page dirty bits for the GPU mirror, 07 §4.4).
const L1_ORDER: u8 = 15;
const L2_ORDER: u8 = 16;
const _: () = assert!(64 + (4 << L1_BITS) <= 1 << L1_ORDER && 64 + (8 << L2_BITS) <= 1 << L2_ORDER);
const MAX_PAGES: u32 = 1 << (L1_BITS + L2_BITS); // 2^24 pages = 2^32 ids
const CORE_BLOCK_ORDER: u8 = 16;
const POOL_BLOCK_ORDER: u8 = 16;

const TAG_ABSENT: u64 = 0;
const TAG_LINEAR: u64 = 1;
const TAG_LOOKUP: u64 = 2;

#[inline]
fn entry(block: BlockRef, tag: u64, page_in_block: u32) -> u64 {
    block.0 as u64 | tag << 32 | (page_in_block as u64) << 40
}
#[inline]
fn entry_block(e: u64) -> BlockRef {
    BlockRef(e as u32)
}
#[inline]
fn entry_tag(e: u64) -> u64 {
    (e >> 32) & 0xFF
}
#[inline]
fn entry_page(e: u64) -> u32 {
    (e >> 40) as u32 & 0xFFFF
}

/// Per-component stream descriptor (spec 01 §6.1), stored in the streams Directory block.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct StreamDesc {
    l1: BlockRef, // 0 = none (block 0 is the root, never a directory)
    live: u32,
    blocks: u32,
    struct_epoch: u32,
    field_count: u16,
    _pad: u16,
    row_bytes: u32,
    _pad2: [u32; 2],
}
const _: () = assert!(size_of::<StreamDesc>() == 32);

/// Per-pattern id pool (spec 01 §4.2), stored in the pools Directory block.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PoolDesc {
    head: BlockRef, // chain of Pool blocks holding extent slots
    tail: BlockRef,
    extents: u32,
    live: u32,
    extent_pages_log2: u32,
    slot_size: u32,
    slots_per_block: u32,
    _pad: u32,
}
const _: () = assert!(size_of::<PoolDesc>() == 32);

/// Extent slot header; followed by a bitmap of `extent_pages * PAGE` bits (1 = allocated).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct ExtentRec {
    start_page: u32,
    free: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FabricError {
    Arena(ArenaError),
    /// The component is not part of the instance's pattern.
    NotInPattern,
    /// Only optional components can be added or removed.
    NotOptional,
    /// A Lookup1 block would exceed `max_order`.
    LookupFull,
    Schema(SchemaError),
    SchemaTooLarge,
    BadPattern,
    IdSpaceExhausted,
    RowTooLarge,
    Corrupt(&'static str),
    /// Asset blobs (A0): not an asset type, not whole elements, no such blob, larger than a block.
    NotAsset,
    AssetSize,
    NoSuchAsset,
    AssetTooLarge,
}

impl From<ArenaError> for FabricError {
    fn from(e: ArenaError) -> Self {
        FabricError::Arena(e)
    }
}

/// External instance handle: generation << 32 | index (spec 01 §4.1).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Handle(pub u64);
impl Handle {
    /// The null reference: never names a live instance (id `u32::MAX` is never handed out).
    /// Default value of `InstanceRef` fields.
    pub const NULL: Handle = Handle(u64::MAX);
    pub fn new(id: u32, generation: u32) -> Handle {
        Handle((generation as u64) << 32 | id as u64)
    }
    pub fn id(self) -> u32 {
        self.0 as u32
    }
    pub fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

/// A resolved field (`"Component.field"`), checked against the schema once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldRef {
    pub comp: u32,
    pub index: u16,
    pub size: u16,
    pub scalar: Scalar,
    pub lanes: u8,
}

/// Read-only view of one LF1 data block during iteration.
pub struct BlockView<'a> {
    pub block: BlockRef,
    pub format: Format,
    /// Elements per instance (LinearN), 1 otherwise.
    pub repeat: u32,
    /// Elements per column: capacity x repeat, or the pool capacity of a LookupN block.
    pub elements: u32,
    pub inst_start: u32,
    pub capacity: u32,
    pub count: u32,
    pub live: u32,
    presence: &'a [u64],
    keys: &'a [u32],
    columns: &'a [ColumnDesc],
    base: *const u8,
}

impl<'a> BlockView<'a> {
    /// Sorted instance ids of a Lookup1 block (`count` entries); empty for LF1.
    pub fn keys(&self) -> &'a [u32] {
        self.keys
    }
    /// LF1 only: is slot `slot` present.
    pub fn present(&self, slot: u32) -> bool {
        self.presence[(slot / 64) as usize] >> (slot % 64) & 1 == 1
    }
    pub fn presence_words(&self) -> &'a [u64] {
        self.presence
    }
    /// Column of field `index` as raw bytes (`capacity * repeat * elem_size`).
    pub fn column(&self, index: u16) -> &'a [u8] {
        let c = self.columns[index as usize];
        let n = self.elements as usize * c.elem_size as usize;
        unsafe { core::slice::from_raw_parts(self.base.add(c.offset as usize), n) }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub blocks_allocated: u32,
    pub blocks_free: u32,
    pub data_blocks: u32,
    pub free_bytes: u64,
    pub brk_bytes: u64,
    pub live_instances: u32,
}

/// Raw arena view for kernel-side handle resolution (see `Fabric::lookup_view`). Word `i` of
/// the arena is `words[i]`; block `b` starts at word `b << block_shift`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LookupView {
    pub words: *const u32,
    pub word_count: usize,
    pub block_shift: u32,
    pub generation_l1: u32,
}

/// Where an id page of a component lives (dispatch API, spec 03 §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageLoc {
    /// LF1 block; `slot` is the block slot of the page's first id.
    Linear { block: BlockRef, slot: u32 },
    /// Lookup1 block covering the page; search its sorted keys.
    Lookup { block: BlockRef },
}

pub struct Fabric {
    arena: Arena,
}

unsafe fn rd<T: Copy>(p: *const u8) -> T {
    unsafe { core::ptr::read_unaligned(p as *const T) }
}
unsafe fn wr<T: Copy>(p: *mut u8, v: T) {
    unsafe { core::ptr::write_unaligned(p as *mut T, v) }
}

fn order_for(bytes: usize, min_order: u8) -> u8 {
    (bytes.next_power_of_two().trailing_zeros() as u8).max(min_order)
}

/// LF1 layout for `order`: (capacity in slots, bitmap offset, header+descriptors size).
/// Columns follow the bitmap, each 64-byte aligned.
fn lf1_capacity(order: u8, sizes: impl Iterator<Item = usize> + Clone, nfields: usize) -> u32 {
    let block = 1usize << order;
    let head = (64 + 16 * nfields).next_multiple_of(64);
    let fits = |cap: usize| -> bool {
        let mut total = head + (cap / 8).next_multiple_of(64);
        for s in sizes.clone() {
            total += (cap * s).next_multiple_of(64);
        }
        total <= block
    };
    let row: usize = sizes.clone().sum();
    let mut cap = ((block.saturating_sub(head)) * 8 / (1 + 8 * row)) / PAGE as usize * PAGE as usize;
    while cap > 0 && !fits(cap) {
        cap -= PAGE as usize;
    }
    cap as u32
}

/// Lookup1 capacity (elements) for `order`: header + descriptors, a u32 key column, then one
/// 64-byte-aligned column per field.
fn lk1_capacity(order: u8, sizes: impl Iterator<Item = usize> + Clone, nfields: usize) -> u32 {
    let block = 1usize << order;
    let head = (64 + 16 * nfields).next_multiple_of(64);
    let fits = |cap: usize| -> bool {
        let mut total = head + (cap * 4).next_multiple_of(64);
        for s in sizes.clone() {
            total += (cap * s).next_multiple_of(64);
        }
        total <= block
    };
    let row: usize = 4 + sizes.clone().sum::<usize>();
    let mut cap = (block.saturating_sub(head) / row) / 16 * 16;
    while cap > 0 && !fits(cap) {
        cap -= 16;
    }
    cap as u32
}

impl Fabric {
    /// Creates a fabric: arena, root, schema Definition block, streams, pools.
    pub fn create(cfg: ArenaConfig, schema_bytes: &[u8]) -> Result<Fabric, FabricError> {
        let schema = Schema::parse(schema_bytes).map_err(FabricError::Schema)?;
        let mut arena = Arena::create(cfg)?;
        let len = schema.bytes().len();
        let order = order_for(len + 64, arena.min_order());
        if order > arena.max_order() {
            return Err(FabricError::SchemaTooLarge);
        }
        let sb = arena.alloc_zeroed(order, Kind::Definition)?;
        unsafe { core::ptr::copy_nonoverlapping(schema.bytes().as_ptr(), arena.ptr(sb).add(64), len) };

        let nstreams = schema.component_count();
        let streams = arena.alloc_zeroed(order_for(64 + nstreams as usize * 32, arena.min_order()), Kind::Directory)?;
        let npat = schema.pattern_count();
        let pools = arena.alloc_zeroed(order_for(64 + npat as usize * 32, arena.min_order()), Kind::Directory)?;
        unsafe {
            for c in 0..nstreams {
                let cd = schema.component(c);
                let row: u32 = (0..cd.field_count as u32).map(|i| schema.component_field(c, i).size as u32).sum();
                let d = StreamDesc { field_count: cd.field_count, row_bytes: row, ..Default::default() };
                wr(arena.ptr(streams).add(64 + c as usize * 32), d);
            }
            for p in 0..npat as u16 {
                let pd = schema.pattern(p);
                let ep = 1u32 << pd.extent_pages_log2;
                let slot = 8 + ep * PAGE / 8;
                let d = PoolDesc {
                    head: BlockRef::NONE,
                    tail: BlockRef::NONE,
                    extent_pages_log2: pd.extent_pages_log2 as u32,
                    slot_size: slot,
                    slots_per_block: ((1u32 << POOL_BLOCK_ORDER) - 64) / slot,
                    ..Default::default()
                };
                wr(arena.ptr(pools).add(64 + p as usize * 32), d);
            }
            let root = &mut *arena.root();
            root.schema_block = sb;
            root.schema_len = len as u32;
            root.streams_block = streams;
            root.stream_count = nstreams;
            root.pools_block = pools;
            root.pattern_count = npat;
        }
        Ok(Fabric { arena })
    }

    /// Restores a fabric from a snapshot image (spec 01 §9) and validates it.
    pub fn restore(image: &[u8]) -> Result<Fabric, FabricError> {
        let f = Fabric { arena: Arena::from_image(image)? };
        f.validate()?;
        Ok(f)
    }

    /// Streams the snapshot image (spec 01 §9): `[0, brk)` including the root, block by block.
    /// No allocation; `out` receives consecutive chunks.
    pub fn write_snapshot(&self, out: impl FnMut(&[u8])) {
        self.arena.write_image(out)
    }

    /// Size of the snapshot image in bytes.
    pub fn snapshot_len(&self) -> usize {
        self.arena.brk()
    }

    pub fn schema(&self) -> Schema<'_> {
        unsafe {
            let r = &*self.arena.root();
            let bytes = core::slice::from_raw_parts(self.arena.ptr(r.schema_block).add(64), r.schema_len as usize);
            Schema::parse(bytes).expect("schema block corrupt")
        }
    }

    /// Schema view detached from the borrow of the Fabric. Sound because the Definition block is
    /// written once at creation and never freed or modified while the Fabric lives.
    fn sch(&self) -> Schema<'static> {
        unsafe {
            let r = &*self.arena.root();
            let bytes: &'static [u8] = core::slice::from_raw_parts(self.arena.ptr(r.schema_block).add(64), r.schema_len as usize);
            Schema::parse(bytes).expect("schema block corrupt")
        }
    }

    fn root(&self) -> &Root {
        unsafe { &*self.arena.root() }
    }

    pub fn arena(&self) -> &Arena {
        &self.arena
    }

    // ---- descriptors ------------------------------------------------------------------------------
    fn stream_ptr(&self, c: u32) -> *mut u8 {
        debug_assert!(c < self.root().stream_count);
        unsafe { self.arena.ptr(self.root().streams_block).add(64 + c as usize * 32) }
    }
    fn stream(&self, c: u32) -> StreamDesc {
        unsafe { rd(self.stream_ptr(c)) }
    }
    fn set_stream(&mut self, c: u32, d: StreamDesc) {
        unsafe { wr(self.stream_ptr(c), d) }
    }
    /// Bumps the structural epoch of stream `c` (its blocks or members changed).
    fn touch_stream(&mut self, c: u32) {
        let mut sd = self.stream(c);
        sd.struct_epoch = sd.struct_epoch.wrapping_add(1);
        self.set_stream(c, sd);
    }
    /// Bumps the streams of every component of pattern `p` and the core streams.
    fn touch_pattern(&mut self, p: u16) {
        // no allocation: spawns and despawns run on the frame path
        let n = self.sch().pattern_entries(p).count();
        for i in 0..n {
            let c = self.sch().pattern_entries(p).nth(i).map(|e| e.comp).unwrap();
            self.touch_stream(c);
        }
        self.touch_stream(CORE_GENERATION);
        self.touch_stream(CORE_PATTERN);
    }
    fn pool_ptr(&self, p: u16) -> *mut u8 {
        unsafe { self.arena.ptr(self.root().pools_block).add(64 + p as usize * 32) }
    }
    fn pool(&self, p: u16) -> PoolDesc {
        unsafe { rd(self.pool_ptr(p)) }
    }
    fn set_pool(&mut self, p: u16, d: PoolDesc) {
        unsafe { wr(self.pool_ptr(p), d) }
    }
    fn hdr(&self, b: BlockRef) -> &BlockHeader {
        unsafe { &*self.arena.hdr(b) }
    }
    fn hdr_mut(&mut self, b: BlockRef) -> &mut BlockHeader {
        unsafe { &mut *self.arena.hdr(b) }
    }

    // ---- page table (spec 01 §6.2) -----------------------------------------------------------------
    fn page_entry(&self, c: u32, page: u32) -> u64 {
        let l1 = self.stream(c).l1;
        if l1.0 == 0 || page >= MAX_PAGES {
            return TAG_ABSENT;
        }
        unsafe {
            let l2: BlockRef = rd(self.arena.ptr(l1).add(64 + (page >> L2_BITS) as usize * 4));
            if l2.0 == 0 {
                return TAG_ABSENT;
            }
            rd(self.arena.ptr(l2).add(64 + (page & ((1 << L2_BITS) - 1)) as usize * 8))
        }
    }

    fn set_page_entry(&mut self, c: u32, page: u32, e: u64) -> Result<(), FabricError> {
        let mut sd = self.stream(c);
        if sd.l1.0 == 0 {
            sd.l1 = self.arena.alloc_zeroed(L1_ORDER, Kind::Directory)?;
            self.hdr_mut(sd.l1).stream_id = c;
            self.set_stream(c, sd);
        }
        unsafe {
            let l1p = self.arena.ptr(sd.l1).add(64 + (page >> L2_BITS) as usize * 4);
            let mut l2: BlockRef = rd(l1p);
            if l2.0 == 0 {
                l2 = self.arena.alloc_zeroed(L2_ORDER, Kind::Directory)?;
                self.hdr_mut(l2).stream_id = c;
                wr(self.arena.ptr(sd.l1).add(64 + (page >> L2_BITS) as usize * 4), l2);
            }
            let _ = l1p;
            wr(self.arena.ptr(l2).add(64 + (page & ((1 << L2_BITS) - 1)) as usize * 8), e);
        }
        Ok(())
    }

    /// (block, slot) of instance `id` in component `c`. LF1: the slot of any covered id (check
    /// presence separately). Lookup1: the element index, only if `id` is present.
    fn locate(&self, c: u32, id: u32) -> Option<(BlockRef, u32)> {
        let e = self.page_entry(c, id >> PAGE_BITS);
        let b = entry_block(e);
        match entry_tag(e) {
            TAG_LINEAR => Some((b, id - self.hdr(b).inst_start)),
            TAG_LOOKUP => self.lk_find(b, id).map(|i| (b, i)),
            _ => None,
        }
    }

    /// Keyed blocks (Lookup1 and LookupN): sorted key column, pages mapped with tag LOOKUP.
    fn is_lookup(&self, b: BlockRef) -> bool {
        let f = self.hdr(b).format;
        f == Format::Lk1 as u8 || f == Format::Lkn as u8
    }
    fn is_list(&self, b: BlockRef) -> bool {
        self.hdr(b).format == Format::Lkn as u8
    }

    // ---- LookupN blocks (spec 01 §5.4, M4f) -------------------------------------------------------------
    // Layout: header, column descriptors, meta [pool capacity, pool used] (u32 x 2), sorted u32
    // key column (aux[0..4]), range column (aux[8..12]: per key `start`, `len | cap << 16`), then
    // one 64-byte-aligned pool column per field. `capacity` = key capacity, aux[4..8] = pages,
    // aux[12..16] = meta offset. A list owns pool elements [start, start + cap), `len` in use.
    // Lists grow by moving to the pool's end with twice the room; a full pool is compacted
    // into a new block (key order), which also reclaims the space of removed lists.
    fn lkn_meta(&self, b: BlockRef) -> *mut u32 {
        let off = u32::from_le_bytes(self.hdr(b).aux[12..16].try_into().unwrap());
        unsafe { self.arena.ptr(b).add(off as usize) as *mut u32 }
    }
    fn lkn_pool(&self, b: BlockRef) -> (u32, u32) {
        let m = self.lkn_meta(b);
        unsafe { (*m, *m.add(1)) }
    }
    fn lkn_ranges(&self, b: BlockRef) -> *mut u32 {
        let off = u32::from_le_bytes(self.hdr(b).aux[8..12].try_into().unwrap());
        unsafe { self.arena.ptr(b).add(off as usize) as *mut u32 }
    }
    /// (start, len, cap) of list `i`.
    fn lkn_range(&self, b: BlockRef, i: u32) -> (u32, u32, u32) {
        let r = unsafe { self.lkn_ranges(b).add(2 * i as usize) };
        let (s, w) = unsafe { (*r, *r.add(1)) };
        (s, w & 0xFFFF, w >> 16)
    }
    fn lkn_set_range(&mut self, b: BlockRef, i: u32, start: u32, len: u32, cap: u32) {
        let r = unsafe { self.lkn_ranges(b).add(2 * i as usize) };
        unsafe {
            *r = start;
            *r.add(1) = len | cap << 16;
        }
    }
    fn lkn_bytes(&self, c: u32, keys: u32, pool: u32) -> usize {
        let s = self.sch();
        let nf = s.component(c).field_count as usize;
        let head = (64 + 16 * nf + 8).next_multiple_of(64);
        let cols: usize = (0..nf as u32).map(|i| (pool as usize * s.component_field(c, i).size as usize).next_multiple_of(64)).sum();
        head + (keys as usize * 4).next_multiple_of(64) + (keys as usize * 8).next_multiple_of(64) + cols
    }
    fn lkn_order(&self, c: u32, keys: u32, pool: u32) -> Result<u8, FabricError> {
        let need = self.lkn_bytes(c, keys, pool);
        let mut o = self.arena.min_order();
        while (1usize << o) < need {
            if o >= self.arena.max_order() {
                return Err(FabricError::LookupFull);
            }
            o += 1;
        }
        Ok(o)
    }
    fn lkn_layout(&mut self, b: BlockRef, c: u32, keys: u32, pool: u32, first_page: u32, pages: u32) {
        let s = self.sch();
        let nf = s.component(c).field_count as usize;
        let meta = 64 + 16 * nf;
        let head = (meta + 8).next_multiple_of(64);
        let ranges = head + (keys as usize * 4).next_multiple_of(64);
        let mut off = ranges + (keys as usize * 8).next_multiple_of(64);
        unsafe {
            let base = self.arena.ptr(b);
            for i in 0..nf {
                let f = s.component_field(c, i as u32);
                let d = ColumnDesc { field: i as u16, elem_size: f.size, offset: off as u32, stride: f.size as u32, write_version: 0 };
                wr(base.add(64 + 16 * i), d);
                off += (pool as usize * f.size as usize).next_multiple_of(64);
            }
            debug_assert!(off <= 1usize << self.hdr(b).order);
            wr(base.add(meta), [pool, 0u32]);
        }
        let epoch = s.hdr.epoch;
        let h = self.hdr_mut(b);
        h.format = Format::Lkn as u8;
        h.stream_id = c;
        h.schema_epoch = epoch;
        h.inst_start = first_page << PAGE_BITS;
        h.capacity = keys;
        h.columns_off = 64;
        h.payload_off = head as u16;
        h.aux[0..4].copy_from_slice(&(head as u32).to_le_bytes());
        h.aux[4..8].copy_from_slice(&pages.to_le_bytes());
        h.aux[8..12].copy_from_slice(&(ranges as u32).to_le_bytes());
        h.aux[12..16].copy_from_slice(&(meta as u32).to_le_bytes());
    }
    fn create_lkn_block(&mut self, c: u32, need: u32, first_page: u32, pages: u32) -> Result<BlockRef, FabricError> {
        let keys = need.max(64).next_power_of_two();
        let pool = (keys * 4).max(256);
        let order = self.lkn_order(c, keys, pool)?;
        let b = self.arena.alloc_zeroed(order, Kind::Data)?;
        self.lkn_layout(b, c, keys, pool, first_page, pages);
        for i in 0..pages {
            self.set_page_entry(c, first_page + i, entry(b, TAG_LOOKUP, i))?;
        }
        let mut sd = self.stream(c);
        sd.blocks += 1;
        sd.struct_epoch += 1;
        self.set_stream(c, sd);
        Ok(b)
    }
    /// Moves LookupN block `b` into a new one with room for `keys` keys and `pool` elements,
    /// compacting the lists in key order. `grow` = (list, new capacity) for a list that needs room.
    fn lkn_rebuild(&mut self, c: u32, b: BlockRef, keys: u32, pool: u32, grow: Option<(u32, u32)>) -> Result<BlockRef, FabricError> {
        let old = *self.hdr(b);
        let (pages, first) = (self.lk_pages(b), old.inst_start >> PAGE_BITS);
        // compacting: every list keeps room for its length only (rounded up to a power of two);
        // capacities left over from bursts or removals are given back (P3b: contact lists churn)
        let cap_of = |f: &Fabric, i: u32| match grow {
            Some((g, n)) if g == i => n,
            _ => {
                let len = f.lkn_range(b, i).1;
                if len == 0 { 0 } else { len.next_power_of_two() }
            }
        };
        let total: u32 = (0..old.count).map(|i| cap_of(self, i)).sum();
        let pool = pool.max(total + total / 2).max(256);
        let keys = keys.max(old.count).max(64);
        let order = self.lkn_order(c, keys, pool)?;
        let nb = self.arena.alloc_zeroed(order, Kind::Data)?;
        self.lkn_layout(nb, c, keys, pool, first, pages);
        let nf = self.sch().component(c).field_count;
        unsafe { core::ptr::copy_nonoverlapping(self.lk_keys(b), self.lk_keys(nb), old.count as usize) };
        let mut at = 0u32;
        for i in 0..old.count {
            let (s, len, _) = self.lkn_range(b, i);
            let cap = cap_of(self, i);
            for f in 0..nf {
                let ((src, size), (dst, _)) = (self.column_ptr(b, f), self.column_ptr(nb, f));
                unsafe { core::ptr::copy_nonoverlapping(src.add(s as usize * size), dst.add(at as usize * size), len as usize * size) };
            }
            self.lkn_set_range(nb, i, at, len, cap);
            at += cap;
        }
        unsafe { *self.lkn_meta(nb).add(1) = at };
        {
            let h = self.hdr_mut(nb);
            h.count = old.count;
            h.live = old.live;
            h.struct_version = old.struct_version + 1;
        }
        for i in 0..pages {
            self.set_page_entry(c, first + i, entry(nb, TAG_LOOKUP, i))?;
        }
        self.arena.free(b);
        let mut sd = self.stream(c);
        sd.struct_epoch += 1;
        self.set_stream(c, sd);
        unsafe { (*self.arena.root()).struct_epoch += 1 }; // block pointers changed
        Ok(nb)
    }
    /// Inserts ids `run` (absent, within one extent) into component `c`'s LookupN block with
    /// empty lists.
    fn lkn_insert_run(&mut self, c: u32, run: Range<u32>, ext_start: u32, ext_pages: u32) -> Result<(), FabricError> {
        let n = run.end - run.start;
        let e = self.page_entry(c, run.start >> PAGE_BITS);
        let mut b = if entry_tag(e) == TAG_LOOKUP { entry_block(e) } else { self.create_lkn_block(c, n, ext_start, ext_pages)? };
        let (count, cap) = (self.hdr(b).count, self.hdr(b).capacity);
        if count + n > cap {
            let pool = self.lkn_pool(b).0;
            b = self.lkn_rebuild(c, b, (count + n).max(cap * 2).next_power_of_two(), pool, None)?;
        }
        let pos = self.lk_lower_bound(b, run.start) as usize;
        unsafe {
            let (keys, ranges) = (self.lk_keys(b), self.lkn_ranges(b));
            debug_assert!(pos == count as usize || *keys.add(pos) >= run.end, "list insert overlaps present ids");
            core::ptr::copy(keys.add(pos), keys.add(pos + n as usize), count as usize - pos);
            core::ptr::copy(ranges.add(2 * pos), ranges.add(2 * (pos + n as usize)), 2 * (count as usize - pos));
            for k in 0..n as usize {
                *keys.add(pos + k) = run.start + k as u32;
                *ranges.add(2 * (pos + k)) = 0;
                *ranges.add(2 * (pos + k) + 1) = 0;
            }
        }
        {
            let h = self.hdr_mut(b);
            h.count += n;
            h.live += n;
            h.struct_version += 1;
        }
        let mut sd = self.stream(c);
        sd.live += n;
        self.set_stream(c, sd);
        Ok(())
    }
    /// Removes list `idx` from a LookupN block (its pool space is reclaimed by the next
    /// compaction); frees the block when it becomes empty.
    fn lkn_remove(&mut self, c: u32, b: BlockRef, idx: u32) -> Result<(), FabricError> {
        let count = self.hdr(b).count as usize;
        let i = idx as usize;
        unsafe {
            let (keys, ranges) = (self.lk_keys(b), self.lkn_ranges(b));
            core::ptr::copy(keys.add(i + 1), keys.add(i), count - i - 1);
            core::ptr::copy(ranges.add(2 * (i + 1)), ranges.add(2 * i), 2 * (count - i - 1));
        }
        let left = {
            let h = self.hdr_mut(b);
            h.count -= 1;
            h.live -= 1;
            h.struct_version += 1;
            h.count
        };
        let mut sd = self.stream(c);
        sd.live -= 1;
        self.set_stream(c, sd);
        if left == 0 {
            self.free_block(c, b)?;
        }
        Ok(())
    }

    /// The LookupN block and list index of `id` in component `c`.
    fn list_of(&self, id: u32, c: u32) -> Option<(BlockRef, u32)> {
        self.locate(c, id).filter(|&(b, _)| self.is_list(b))
    }

    /// Appends an element (schema defaults) to the list of component `c` of instance `id` and
    /// returns its index; `None` if the instance has no such list. May move the block.
    pub fn list_push(&mut self, id: u32, c: u32) -> Result<Option<u32>, FabricError> {
        let Some((mut b, i)) = self.list_of(id, c) else { return Ok(None) };
        let (s, len, cap) = self.lkn_range(b, i);
        if len == cap {
            if cap >= 0xFFFF {
                return Err(FabricError::LookupFull);
            }
            let ncap = (cap * 2).clamp(4, 0xFFFF);
            let (pool, used) = self.lkn_pool(b);
            if used + ncap <= pool {
                let nf = self.sch().component(c).field_count;
                for f in 0..nf {
                    let (col, size) = self.column_ptr(b, f);
                    unsafe { core::ptr::copy(col.add(s as usize * size), col.add(used as usize * size), len as usize * size) };
                }
                self.lkn_set_range(b, i, used, len, ncap);
                unsafe { *self.lkn_meta(b).add(1) = used + ncap };
            } else {
                let keys = self.hdr(b).capacity;
                // sized from the compacted lists (+50 %), not by doubling the old pool
                b = self.lkn_rebuild(c, b, keys, 0, Some((i, ncap)))?;
            }
        }
        let (s, len, cap) = self.lkn_range(b, i);
        let sch = self.sch();
        for f in 0..sch.component(c).field_count {
            let fd = sch.component_field(c, f as u32);
            let (col, size) = self.column_ptr(b, f);
            unsafe {
                let dst = col.add((s + len) as usize * size);
                match sch.default_bytes(&fd) {
                    Some(d) => core::ptr::copy_nonoverlapping(d.as_ptr(), dst, size),
                    None => core::ptr::write_bytes(dst, 0, size),
                }
            }
        }
        self.lkn_set_range(b, i, s, len + 1, cap);
        self.hdr_mut(b).struct_version += 1;
        Ok(Some(len))
    }

    /// Removes element `k` of a list, keeping the order of the others; false if absent.
    pub fn list_remove(&mut self, id: u32, c: u32, k: u32) -> bool {
        let Some((b, i)) = self.list_of(id, c) else { return false };
        let (s, len, cap) = self.lkn_range(b, i);
        if k >= len {
            return false;
        }
        for f in 0..self.sch().component(c).field_count {
            let (col, size) = self.column_ptr(b, f);
            let at = (s + k) as usize * size;
            unsafe { core::ptr::copy(col.add(at + size), col.add(at), (len - k - 1) as usize * size) };
        }
        self.lkn_set_range(b, i, s, len - 1, cap);
        self.hdr_mut(b).struct_version += 1;
        true
    }

    /// Empties a list (keeps its room); false if the instance has no such list.
    pub fn list_clear(&mut self, id: u32, c: u32) -> bool {
        let Some((b, i)) = self.list_of(id, c) else { return false };
        let (s, _, cap) = self.lkn_range(b, i);
        self.lkn_set_range(b, i, s, 0, cap);
        self.hdr_mut(b).struct_version += 1;
        true
    }

    /// Byte range of the value of field `f` of `id`: one slot (LF1, Lookup1), `repeat` elements
    /// (LinearN) or the list's elements (LookupN).
    fn value_ptr(&self, id: u32, f: FieldRef) -> Option<(*mut u8, usize)> {
        if !self.has(id, f.comp) {
            return None;
        }
        let (b, slot) = self.locate(f.comp, id)?;
        let (col, size) = self.column_ptr(b, f.index);
        if self.is_list(b) {
            let (s, len, _) = self.lkn_range(b, slot);
            return Some((unsafe { col.add(s as usize * size) }, len as usize * size));
        }
        let n = size * self.rep(b) as usize;
        Some((unsafe { col.add(slot as usize * n) }, n))
    }

    // ---- Lookup1 blocks (spec 01 §5.3) ---------------------------------------------------------------
    fn lk_keys(&self, b: BlockRef) -> *mut u32 {
        let off = u32::from_le_bytes(self.hdr(b).aux[0..4].try_into().unwrap());
        unsafe { self.arena.ptr(b).add(off as usize) as *mut u32 }
    }
    fn lk_pages(&self, b: BlockRef) -> u32 {
        u32::from_le_bytes(self.hdr(b).aux[4..8].try_into().unwrap())
    }
    /// First index whose key is >= id.
    fn lk_lower_bound(&self, b: BlockRef, id: u32) -> u32 {
        let keys = self.lk_keys(b);
        let (mut lo, mut hi) = (0u32, self.hdr(b).count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if unsafe { *keys.add(mid as usize) } < id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
    fn lk_find(&self, b: BlockRef, id: u32) -> Option<u32> {
        let i = self.lk_lower_bound(b, id);
        (i < self.hdr(b).count && unsafe { *self.lk_keys(b).add(i as usize) } == id).then_some(i)
    }

    /// Writes the LK1 layout (column descriptors, key offset) for `cap` elements into block `b`.
    fn lk_layout(&mut self, b: BlockRef, c: u32, cap: u32, first_page: u32, pages: u32) {
        let s = self.sch();
        let nf = s.component(c).field_count as usize;
        let head = (64 + 16 * nf).next_multiple_of(64);
        let mut off = head + (cap as usize * 4).next_multiple_of(64);
        unsafe {
            let base = self.arena.ptr(b);
            for i in 0..nf {
                let f = s.component_field(c, i as u32);
                let d = ColumnDesc { field: i as u16, elem_size: f.size, offset: off as u32, stride: f.size as u32, write_version: 0 };
                wr(base.add(64 + 16 * i), d);
                off += (cap as usize * f.size as usize).next_multiple_of(64);
            }
            debug_assert!(off <= 1usize << self.hdr(b).order);
        }
        let epoch = s.hdr.epoch;
        let h = self.hdr_mut(b);
        h.format = Format::Lk1 as u8;
        h.stream_id = c;
        h.schema_epoch = epoch;
        h.inst_start = first_page << PAGE_BITS;
        h.capacity = cap;
        h.columns_off = 64;
        h.payload_off = head as u16;
        h.aux[0..4].copy_from_slice(&(head as u32).to_le_bytes());
        h.aux[4..8].copy_from_slice(&pages.to_le_bytes());
    }

    fn lk_order_for(&self, c: u32, need: u32) -> Result<(u8, u32), FabricError> {
        let s = self.sch();
        let cd = s.component(c);
        let sizes = (0..cd.field_count as u32).map(move |i| s.component_field(c, i).size as usize);
        let mut o = self.arena.min_order();
        loop {
            let cap = lk1_capacity(o, sizes.clone(), cd.field_count as usize);
            if cap >= need {
                return Ok((o, cap));
            }
            if o >= self.arena.max_order() {
                return Err(FabricError::LookupFull);
            }
            o += 1;
        }
    }

    fn create_lk_block(&mut self, c: u32, need: u32, first_page: u32, pages: u32) -> Result<BlockRef, FabricError> {
        let (order, cap) = self.lk_order_for(c, need.max(64))?;
        let b = self.arena.alloc_zeroed(order, Kind::Data)?;
        self.lk_layout(b, c, cap, first_page, pages);
        for i in 0..pages {
            self.set_page_entry(c, first_page + i, entry(b, TAG_LOOKUP, i))?;
        }
        let mut sd = self.stream(c);
        sd.blocks += 1;
        sd.struct_epoch += 1;
        self.set_stream(c, sd);
        Ok(b)
    }

    /// Moves a Lookup1 block into a larger one holding at least `need` elements.
    fn lk_grow(&mut self, c: u32, b: BlockRef, need: u32) -> Result<BlockRef, FabricError> {
        let old = *self.hdr(b);
        let pages = self.lk_pages(b);
        let first = old.inst_start >> PAGE_BITS;
        let (order, cap) = self.lk_order_for(c, need.max(old.capacity * 2))?;
        let nb = self.arena.alloc_zeroed(order, Kind::Data)?;
        self.lk_layout(nb, c, cap, first, pages);
        let nf = self.sch().component(c).field_count;
        let n = old.count as usize;
        unsafe {
            core::ptr::copy_nonoverlapping(self.lk_keys(b), self.lk_keys(nb), n);
            for f in 0..nf {
                let ((src, size), (dst, _)) = (self.column_ptr(b, f), self.column_ptr(nb, f));
                core::ptr::copy_nonoverlapping(src, dst, n * size);
            }
        }
        {
            let h = self.hdr_mut(nb);
            h.count = old.count;
            h.live = old.live;
            h.struct_version = old.struct_version + 1;
        }
        for i in 0..pages {
            self.set_page_entry(c, first + i, entry(nb, TAG_LOOKUP, i))?;
        }
        self.arena.free(b);
        let mut sd = self.stream(c);
        sd.struct_epoch += 1;
        self.set_stream(c, sd);
        Ok(nb)
    }

    /// Inserts ids `run` (absent, within one extent) into component `c`'s Lookup1 block,
    /// with schema defaults.
    fn lk_insert_run(&mut self, c: u32, run: Range<u32>, ext_start: u32, ext_pages: u32) -> Result<(), FabricError> {
        let n = run.end - run.start;
        let e = self.page_entry(c, run.start >> PAGE_BITS);
        let mut b = if entry_tag(e) == TAG_LOOKUP { entry_block(e) } else { self.create_lk_block(c, n, ext_start, ext_pages)? };
        let count = self.hdr(b).count;
        if count + n > self.hdr(b).capacity {
            b = self.lk_grow(c, b, count + n)?;
        }
        let pos = self.lk_lower_bound(b, run.start) as usize;
        let s = self.sch();
        let nf = s.component(c).field_count;
        unsafe {
            let keys = self.lk_keys(b);
            debug_assert!(pos == count as usize || *keys.add(pos) >= run.end, "lookup insert overlaps present ids");
            core::ptr::copy(keys.add(pos), keys.add(pos + n as usize), count as usize - pos);
            for k in 0..n as usize {
                *keys.add(pos + k) = run.start + k as u32;
            }
            for f in 0..nf {
                let (col, size) = self.column_ptr(b, f);
                core::ptr::copy(col.add(pos * size), col.add((pos + n as usize) * size), (count as usize - pos) * size);
                let fd = s.component_field(c, f as u32);
                match s.default_bytes(&fd) {
                    Some(d) => {
                        for k in 0..n as usize {
                            core::ptr::copy_nonoverlapping(d.as_ptr(), col.add((pos + k) * size), size);
                        }
                    }
                    None => core::ptr::write_bytes(col.add(pos * size), 0, n as usize * size),
                }
            }
        }
        {
            let h = self.hdr_mut(b);
            h.count += n;
            h.live += n;
            h.struct_version += 1;
        }
        let mut sd = self.stream(c);
        sd.live += n;
        self.set_stream(c, sd);
        Ok(())
    }

    /// Removes element `idx` from a Lookup1 block; frees the block when it becomes empty.
    fn lk_remove(&mut self, c: u32, b: BlockRef, idx: u32) -> Result<(), FabricError> {
        let count = self.hdr(b).count as usize;
        let i = idx as usize;
        let nf = self.sch().component(c).field_count;
        unsafe {
            let keys = self.lk_keys(b);
            core::ptr::copy(keys.add(i + 1), keys.add(i), count - i - 1);
            for f in 0..nf {
                let (col, size) = self.column_ptr(b, f);
                core::ptr::copy(col.add((i + 1) * size), col.add(i * size), (count - i - 1) * size);
            }
        }
        let left = {
            let h = self.hdr_mut(b);
            h.count -= 1;
            h.live -= 1;
            h.struct_version += 1;
            h.count
        };
        let mut sd = self.stream(c);
        sd.live -= 1;
        self.set_stream(c, sd);
        if left == 0 {
            self.free_block(c, b)?;
        }
        Ok(())
    }

    // ---- LF1 blocks (spec 01 §5.1) ------------------------------------------------------------------
    /// Block geometry for component `c` owned by `pattern` (None = core stream): (order, pages per block).
    /// LinearN shape of component `c` in `pattern`: (elements per instance, counted).
    fn shape(&self, c: u32, pattern: Option<u16>) -> (u32, bool) {
        match pattern.and_then(|p| self.sch().pattern_entry(p, c)) {
            Some(e) => (e.repeat(), e.counted()),
            None => (1, false),
        }
    }

    fn geometry(&self, c: u32, pattern: Option<u16>) -> Result<(u8, u32), FabricError> {
        let s = self.sch();
        let cd = s.component(c);
        let (rep, counted) = self.shape(c, pattern);
        // LinearN: every field column holds `rep` elements per instance, plus a u8 `used` column
        let sizes =
            (0..cd.field_count as u32).map(move |i| s.component_field(c, i).size as usize * rep as usize).chain(counted.then_some(1));
        let (order, limit) = match pattern {
            None => (CORE_BLOCK_ORDER, u32::MAX),
            Some(p) => {
                let pd = s.pattern(p);
                (pd.block_order.clamp(self.arena.min_order(), self.arena.max_order()), 1u32 << pd.extent_pages_log2)
            }
        };
        let mut o = order;
        let mut pages = lf1_capacity(o, sizes.clone(), cd.field_count as usize) / PAGE;
        while pages == 0 && o < self.arena.max_order() {
            o += 1;
            pages = lf1_capacity(o, sizes.clone(), cd.field_count as usize) / PAGE;
        }
        if pages == 0 {
            return Err(FabricError::RowTooLarge);
        }
        // Shrink the order while the block still covers the whole limit (less waste).
        while o > self.arena.min_order() && pages >= limit && lf1_capacity(o - 1, sizes.clone(), cd.field_count as usize) / PAGE >= limit {
            o -= 1;
            pages = lf1_capacity(o, sizes.clone(), cd.field_count as usize) / PAGE;
        }
        Ok((o, pages.min(limit)))
    }

    /// Creates the LF1 (or LinearN: `rep` elements per instance, `counted`) block of component
    /// `c` covering `pages` starting at `first_page` and maps it.
    fn create_block(&mut self, c: u32, order: u8, first_page: u32, pages: u32, rep: u32, counted: bool) -> Result<BlockRef, FabricError> {
        let s = self.sch();
        let cd = s.component(c);
        let nf = cd.field_count as usize;
        let cap = pages * PAGE;
        let b = self.arena.alloc_zeroed(order, Kind::Data)?;
        let head = (64 + 16 * nf).next_multiple_of(64);
        let bitmap = head;
        let mut off = bitmap + (cap as usize / 8).next_multiple_of(64);
        unsafe {
            let base = self.arena.ptr(b);
            for i in 0..nf {
                let f = s.component_field(c, i as u32);
                let d =
                    ColumnDesc { field: i as u16, elem_size: f.size, offset: off as u32, stride: f.size as u32 * rep, write_version: 0 };
                wr(base.add(64 + 16 * i), d);
                off += (cap as usize * f.size as usize * rep as usize).next_multiple_of(64);
            }
            debug_assert!(off + if counted { cap as usize } else { 0 } <= 1usize << order);
        }
        let used = if counted { off as u32 } else { 0 };
        let lfn = rep > 1 || counted;
        let epoch = s.hdr.epoch;
        {
            let h = self.hdr_mut(b);
            h.format = if lfn { Format::Lfn } else { Format::Lf1 } as u8;
            h.stream_id = c;
            h.schema_epoch = epoch;
            h.inst_start = first_page << PAGE_BITS;
            h.capacity = cap;
            h.columns_off = 64;
            h.payload_off = head as u16;
            h.aux[0..4].copy_from_slice(&(bitmap as u32).to_le_bytes());
            // LinearN: aux[4..6] elements per instance, aux[8..12] offset of the `used` column
            h.aux[4..6].copy_from_slice(&(rep as u16).to_le_bytes());
            h.aux[8..12].copy_from_slice(&used.to_le_bytes());
        }
        for i in 0..pages {
            self.set_page_entry(c, first_page + i, entry(b, TAG_LINEAR, i))?;
        }
        let mut sd = self.stream(c);
        sd.blocks += 1;
        sd.struct_epoch += 1;
        self.set_stream(c, sd);
        Ok(b)
    }

    fn free_block(&mut self, c: u32, b: BlockRef) -> Result<(), FabricError> {
        let h = *self.hdr(b);
        let first = h.inst_start >> PAGE_BITS;
        let pages = if self.is_lookup(b) { self.lk_pages(b) } else { h.capacity / PAGE };
        for i in 0..pages {
            self.set_page_entry(c, first + i, TAG_ABSENT)?;
        }
        self.arena.free(b);
        let mut sd = self.stream(c);
        sd.blocks -= 1;
        sd.struct_epoch += 1;
        self.set_stream(c, sd);
        Ok(())
    }

    fn bitmap_ptr(&self, b: BlockRef) -> *mut u64 {
        let h = self.hdr(b);
        let off = u32::from_le_bytes(h.aux[0..4].try_into().unwrap());
        unsafe { self.arena.ptr(b).add(off as usize) as *mut u64 }
    }
    /// Elements per instance of block `b` (LinearN `repeat`; 1 for LF1 and Lookup1).
    fn rep(&self, b: BlockRef) -> u32 {
        let h = self.hdr(b);
        if h.format == Format::Lfn as u8 { u16::from_le_bytes(h.aux[4..6].try_into().unwrap()).max(1) as u32 } else { 1 }
    }
    /// The per-instance `used` column of a counted LinearN block.
    fn used_ptr(&self, b: BlockRef) -> Option<*mut u8> {
        let h = self.hdr(b);
        let off = u32::from_le_bytes(h.aux[8..12].try_into().unwrap());
        (h.format == Format::Lfn as u8 && off != 0).then(|| unsafe { self.arena.ptr(b).add(off as usize) })
    }

    fn column_ptr(&self, b: BlockRef, field: u16) -> (*mut u8, usize) {
        unsafe {
            let d: ColumnDesc = rd(self.arena.ptr(b).add(64 + 16 * field as usize));
            (self.arena.ptr(b).add(d.offset as usize), d.elem_size as usize)
        }
    }

    /// Ensures blocks for ids `run` of component `c` exist; sets presence and initial values.
    fn materialize(
        &mut self,
        c: u32,
        pattern: Option<u16>,
        run: Range<u32>,
        ext_start_page: u32,
        ext_pages: u32,
    ) -> Result<(), FabricError> {
        let mut id = run.start;
        while id < run.end {
            let page = id >> PAGE_BITS;
            let (b, slot) = match self.locate(c, id) {
                Some(x) => x,
                None => {
                    // Geometry only matters for new blocks (keeps single-id runs cheap).
                    let (order, ppb) = self.geometry(c, pattern)?;
                    // tile: pattern streams within their extent, core streams absolutely
                    let (first, pages) = match pattern {
                        Some(_) => {
                            let k = (page - ext_start_page) / ppb;
                            let first = ext_start_page + k * ppb;
                            (first, ppb.min(ext_start_page + ext_pages - first))
                        }
                        None => (page / ppb * ppb, ppb),
                    };
                    let (rep, counted) = self.shape(c, pattern);
                    let b = self.create_block(c, order, first, pages, rep, counted)?;
                    (b, id - (first << PAGE_BITS))
                }
            };
            let h = *self.hdr(b);
            let end = run.end.min(h.inst_start + h.capacity);
            let n = end - id;
            self.init_slots(c, b, slot, n);
            id = end;
        }
        Ok(())
    }

    fn init_slots(&mut self, c: u32, b: BlockRef, slot: u32, n: u32) {
        let s = self.sch();
        let cd = s.component(c);
        let bm = self.bitmap_ptr(b);
        let mut newly = 0;
        unsafe {
            for k in slot..slot + n {
                let w = bm.add((k / 64) as usize);
                if *w >> (k % 64) & 1 == 0 {
                    *w |= 1 << (k % 64);
                    newly += 1;
                }
            }
            // Core generation keeps its value across despawns (stale-handle detection).
            if c != CORE_GENERATION {
                let rep = self.rep(b) as usize;
                for i in 0..cd.field_count {
                    let f = s.component_field(c, i as u32);
                    let (col, size) = self.column_ptr(b, i);
                    match s.default_bytes(&f) {
                        Some(d) => {
                            for e in slot as usize * rep..(slot + n) as usize * rep {
                                core::ptr::copy_nonoverlapping(d.as_ptr(), col.add(e * size), size);
                            }
                        }
                        None => core::ptr::write_bytes(col.add(slot as usize * rep * size), 0, n as usize * rep * size),
                    }
                }
                if let Some(u) = self.used_ptr(b) {
                    core::ptr::write_bytes(u.add(slot as usize), 0, n as usize);
                }
            }
        }
        let h = self.hdr_mut(b);
        h.live += newly;
        h.count = h.count.max(slot + n);
        h.struct_version += 1;
        let mut sd = self.stream(c);
        sd.live += newly;
        self.set_stream(c, sd);
    }

    // ---- id pools (spec 01 §4.2) ----------------------------------------------------------------------
    fn extent_slot(&self, pool: &PoolDesc, idx: u32) -> *mut u8 {
        let mut b = pool.head;
        let mut i = idx;
        while i >= pool.slots_per_block {
            b = self.hdr(b).next;
            i -= pool.slots_per_block;
        }
        unsafe { self.arena.ptr(b).add(64 + (i * pool.slot_size) as usize) }
    }

    fn new_extent(&mut self, p: u16) -> Result<u32, FabricError> {
        self.new_extent_at(p, None)
    }

    /// Claims the next extent for pool `p`, or the one at `at` (a migration rebuilding the same
    /// id layout; must not be below the next free id page).
    fn new_extent_at(&mut self, p: u16, at: Option<u32>) -> Result<u32, FabricError> {
        let mut pool = self.pool(p);
        let ep = 1u32 << pool.extent_pages_log2;
        // The last id page is never handed out, so `Handle::NULL` (id u32::MAX) never names an instance.
        let next = self.root().next_id_page.next_multiple_of(ep);
        let start = match at {
            Some(s) if s < next || !s.is_multiple_of(ep) => return Err(FabricError::Corrupt("extent overlaps or is misaligned")),
            Some(s) => s,
            None => next,
        };
        if start as u64 + ep as u64 > MAX_PAGES as u64 - 1 {
            return Err(FabricError::IdSpaceExhausted);
        }
        let idx = pool.extents;
        if idx.is_multiple_of(pool.slots_per_block) {
            let nb = self.arena.alloc_zeroed(POOL_BLOCK_ORDER, Kind::Pool)?;
            self.hdr_mut(nb).stream_id = p as u32;
            if pool.tail.is_some() {
                let t = pool.tail;
                self.hdr_mut(t).next = nb;
                self.hdr_mut(nb).prev = t;
            } else {
                pool.head = nb;
            }
            pool.tail = nb;
        }
        pool.extents += 1;
        self.set_pool(p, pool);
        let slot = self.extent_slot(&pool, idx);
        unsafe {
            wr(slot, ExtentRec { start_page: start, free: ep * PAGE });
            core::ptr::write_bytes(slot.add(8), 0, (ep * PAGE / 8) as usize);
            (*self.arena.root()).next_id_page = start + ep;
        }
        self.hdr_mut(pool.tail).count += 1;
        Ok(idx)
    }

    /// Visits every id extent: (pattern, first id page, pages). In pool order per pattern.
    pub fn for_each_extent(&self, mut f: impl FnMut(u16, u32, u32)) {
        for p in 1..self.root().pattern_count as u16 {
            let pool = self.pool(p);
            let ep = 1u32 << pool.extent_pages_log2;
            for i in 0..pool.extents {
                let rec: ExtentRec = unsafe { rd(self.extent_slot(&pool, i)) };
                f(p, rec.start_page, ep);
            }
        }
    }

    /// Spawns `count` instances of `pattern`, lowest free ids first, contiguous where possible.
    /// `on_run` receives each contiguous id range. Returns the number spawned.
    pub fn spawn(&mut self, pattern: u16, count: u32, mut on_run: impl FnMut(Range<u32>)) -> Result<u32, FabricError> {
        if pattern == PATTERN_NONE || pattern as u32 >= self.root().pattern_count {
            return Err(FabricError::BadPattern);
        }
        let mut remaining = count;
        let mut idx = 0;
        while remaining > 0 {
            let pool = self.pool(pattern);
            if idx >= pool.extents {
                self.new_extent(pattern)?;
                continue;
            }
            let slot = self.extent_slot(&pool, idx);
            let rec: ExtentRec = unsafe { rd(slot) };
            let ep = 1u32 << pool.extent_pages_log2;
            if rec.free > 0 {
                let bits = unsafe { slot.add(8) as *mut u64 };
                let nbits = ep * PAGE;
                let mut i = 0;
                while i < nbits && remaining > 0 {
                    let w = unsafe { *bits.add((i / 64) as usize) };
                    if w == u64::MAX {
                        i = (i / 64 + 1) * 64;
                        continue;
                    }
                    if w >> (i % 64) & 1 == 1 {
                        i += 1;
                        continue;
                    }
                    let start = i;
                    while i < nbits && remaining > 0 && unsafe { *bits.add((i / 64) as usize) } >> (i % 64) & 1 == 0 {
                        unsafe { *bits.add((i / 64) as usize) |= 1 << (i % 64) };
                        i += 1;
                        remaining -= 1;
                    }
                    let base = rec.start_page << PAGE_BITS;
                    let run = base + start..base + i;
                    self.spawn_run(pattern, run.clone(), rec.start_page, ep)?;
                    unsafe { wr(slot.add(4), rd::<u32>(slot.add(4)) - (run.end - run.start)) };
                    let mut pd = self.pool(pattern);
                    pd.live += run.end - run.start;
                    self.set_pool(pattern, pd);
                    on_run(run);
                }
            }
            idx += 1;
        }
        self.touch_pattern(pattern);
        unsafe { (*self.arena.root()).struct_epoch += 1 };
        Ok(count)
    }

    fn spawn_run(&mut self, pattern: u16, run: Range<u32>, ext_start: u32, ext_pages: u32) -> Result<(), FabricError> {
        self.spawn_run_skip(pattern, run, ext_start, ext_pages, &[])
    }

    /// `spawn_run` that leaves out the components flagged in `skip` (by component id; a
    /// migration copies their blocks whole afterwards).
    fn spawn_run_skip(&mut self, pattern: u16, run: Range<u32>, ext_start: u32, ext_pages: u32, skip: &[bool]) -> Result<(), FabricError> {
        if skip.get(CORE_PATTERN as usize) != Some(&true) {
            self.materialize(CORE_GENERATION, None, run.clone(), 0, 0)?;
            self.materialize(CORE_PATTERN, None, run.clone(), 0, 0)?;
            for id in run.clone() {
                let (b, slot) = self.locate(CORE_PATTERN, id).unwrap();
                let (col, _) = self.column_ptr(b, 0);
                unsafe { wr(col.add(slot as usize * 2), pattern) };
            }
        }
        let s = self.sch();
        for e in s.pattern_entries(pattern) {
            if e.optional() || skip.get(e.comp as usize) == Some(&true) {
                continue; // optional components start absent
            }
            if e.is_list() {
                self.lkn_insert_run(e.comp, run.clone(), ext_start, ext_pages)?;
            } else if e.is_lookup() {
                self.lk_insert_run(e.comp, run.clone(), ext_start, ext_pages)?;
            } else {
                self.materialize(e.comp, Some(pattern), run.clone(), ext_start, ext_pages)?;
            }
        }
        Ok(())
    }

    /// Removes instance `id` from component `c` (must be present).
    fn remove_one(&mut self, c: u32, id: u32) -> Result<(), FabricError> {
        let (b, slot) = self.locate(c, id).ok_or(FabricError::Corrupt("component missing"))?;
        if self.is_list(b) {
            return self.lkn_remove(c, b, slot);
        }
        if self.is_lookup(b) {
            return self.lk_remove(c, b, slot);
        }
        let bm = self.bitmap_ptr(b);
        unsafe { *bm.add((slot / 64) as usize) &= !(1 << (slot % 64)) };
        let live = {
            let hd = self.hdr_mut(b);
            hd.live -= 1;
            hd.struct_version += 1;
            hd.live
        };
        let mut sd = self.stream(c);
        sd.live -= 1;
        self.set_stream(c, sd);
        if live == 0 {
            self.free_block(c, b)?;
        }
        Ok(())
    }

    /// Adds optional component `c` to a live instance (schema defaults). Returns false if the
    /// handle is stale or the instance already has it.
    pub fn add_component(&mut self, h: Handle, c: u32) -> Result<bool, FabricError> {
        if !self.is_alive(h) {
            return Ok(false);
        }
        let id = h.id();
        let p = self.pattern_of(id);
        let e = self.sch().pattern_entry(p, c).ok_or(FabricError::NotInPattern)?;
        if !e.optional() {
            return Err(FabricError::NotOptional);
        }
        if self.has(id, c) {
            return Ok(false);
        }
        let ep = 1u32 << self.sch().pattern(p).extent_pages_log2;
        let ext_start = (id >> PAGE_BITS) & !(ep - 1);
        if e.is_list() {
            self.lkn_insert_run(c, id..id + 1, ext_start, ep)?;
        } else if e.is_lookup() {
            self.lk_insert_run(c, id..id + 1, ext_start, ep)?;
        } else {
            self.materialize(c, Some(p), id..id + 1, ext_start, ep)?;
        }
        self.touch_stream(c);
        unsafe { (*self.arena.root()).struct_epoch += 1 };
        Ok(true)
    }

    /// Removes optional component `c` from a live instance. Returns false if the handle is stale
    /// or the instance does not have it.
    pub fn remove_component(&mut self, h: Handle, c: u32) -> Result<bool, FabricError> {
        if !self.is_alive(h) {
            return Ok(false);
        }
        let id = h.id();
        let e = self.sch().pattern_entry(self.pattern_of(id), c).ok_or(FabricError::NotInPattern)?;
        if !e.optional() {
            return Err(FabricError::NotOptional);
        }
        if !self.has(id, c) {
            return Ok(false);
        }
        self.remove_one(c, id)?;
        self.touch_stream(c);
        unsafe { (*self.arena.root()).struct_epoch += 1 };
        Ok(true)
    }

    /// Despawns `h`. Returns false for stale or dead handles. Empty data blocks are freed.
    pub fn despawn(&mut self, h: Handle) -> Result<bool, FabricError> {
        let id = h.id();
        if !self.is_alive(h) {
            return Ok(false);
        }
        let pattern = self.pattern_of(id);
        let s = self.sch();
        for e in s.pattern_entries(pattern) {
            if e.optional() && !self.has(id, e.comp) {
                continue;
            }
            self.remove_one(e.comp, id)?;
        }
        // core streams: pattern -> none, generation++ (presence stays: the id still exists)
        let (b, slot) = self.locate(CORE_PATTERN, id).unwrap();
        let (col, _) = self.column_ptr(b, 0);
        unsafe { wr(col.add(slot as usize * 2), PATTERN_NONE) };
        let (b, slot) = self.locate(CORE_GENERATION, id).unwrap();
        let (col, _) = self.column_ptr(b, 0);
        unsafe { wr(col.add(slot as usize * 4), h.generation().wrapping_add(1)) };
        // pool: mark the id free
        let pool = self.pool(pattern);
        let ep = 1u32 << pool.extent_pages_log2;
        let page = id >> PAGE_BITS;
        let mut found = false;
        for i in 0..pool.extents {
            let slot = self.extent_slot(&pool, i);
            let rec: ExtentRec = unsafe { rd(slot) };
            if page >= rec.start_page && page < rec.start_page + ep {
                let bit = id - (rec.start_page << PAGE_BITS);
                unsafe {
                    *(slot.add(8) as *mut u64).add((bit / 64) as usize) &= !(1 << (bit % 64));
                    wr(slot.add(4), rec.free + 1);
                }
                found = true;
                break;
            }
        }
        if !found {
            return Err(FabricError::Corrupt("id not in any extent of its pattern"));
        }
        let mut pd = self.pool(pattern);
        pd.live -= 1;
        self.set_pool(pattern, pd);
        self.touch_pattern(pattern);
        unsafe { (*self.arena.root()).struct_epoch += 1 };
        Ok(true)
    }

    // ---- dispatch-facing raw access (used by the glue, spec 03 §2.2) -----------------------------------
    /// One past the highest id page ever handed to a pool. Every live id is below
    /// `id_page_end() << PAGE_BITS`.
    pub fn id_page_end(&self) -> u32 {
        self.root().next_id_page
    }

    /// Structural epoch: bumped by every spawn/despawn call. Cached query results built at
    /// one epoch stay valid until it changes.
    pub fn struct_epoch(&self) -> u32 {
        self.root().struct_epoch
    }

    /// Combined structural state of the streams `comps` and the arena size: changes whenever one
    /// of them changes. Caches over a few streams (job segments, colorings, spatial indexes) key
    /// on it instead of the whole fabric's `struct_epoch`.
    pub fn epoch_of(&self, comps: &[u32]) -> u64 {
        let s = comps.iter().fold(0u32, |a, &c| a.wrapping_add(self.stream_epoch(c)));
        s as u64 | ((self.arena.brk() as u64 >> 12) << 32)
    }

    /// Structural epoch of component `c`'s stream: bumped whenever its blocks, page tables or
    /// members change (spawn, despawn, add/remove, repatterning), not by value writes. Lets a
    /// consumer of a few streams (the GPU mirror, spec 08 §4.4) ignore unrelated structure.
    pub fn stream_epoch(&self, c: u32) -> u32 {
        self.stream(c).struct_epoch
    }

    /// Everything a kernel needs to resolve handles itself (`Lookup<C>`, spec 02 §5): the arena
    /// as 32-bit words and the core generation stream's L1 page-table block. Valid until the next
    /// structural change. `None` while the used arena exceeds 16 GiB (32-bit word index).
    pub fn lookup_view(&self) -> Option<LookupView> {
        let bytes = self.arena.brk();
        if bytes > 1 << 34 {
            return None;
        }
        Some(LookupView {
            words: self.arena.base() as *const u32,
            word_count: bytes / 4,
            block_shift: self.arena.min_order() as u32 - 2,
            generation_l1: self.stream(CORE_GENERATION).l1.0,
        })
    }

    /// L1 page-table block of component `c` (0 = no block yet). Changes only when the first
    /// block of the stream is created.
    pub fn stream_l1(&self, c: u32) -> u32 {
        self.stream(c).l1.0
    }

    /// The LF1 block holding id page `page` of component `c`, and the slot of the page's first id.
    pub fn page_block(&self, c: u32, page: u32) -> Option<(BlockRef, u32)> {
        let e = self.page_entry(c, page);
        (entry_tag(e) == TAG_LINEAR).then(|| (entry_block(e), entry_page(e) * PAGE))
    }

    /// Where id page `page` of component `c` lives, for any format.
    pub fn page_loc(&self, c: u32, page: u32) -> Option<PageLoc> {
        let e = self.page_entry(c, page);
        match entry_tag(e) {
            TAG_LINEAR => Some(PageLoc::Linear { block: entry_block(e), slot: entry_page(e) * PAGE }),
            TAG_LOOKUP => Some(PageLoc::Lookup { block: entry_block(e) }),
            _ => None,
        }
    }

    /// Sorted keys of a Lookup1 block and their count (same validity rule as `presence_raw`).
    pub fn lookup_keys(&self, b: BlockRef) -> (*const u32, u32) {
        (self.lk_keys(b), self.hdr(b).count)
    }

    /// First element index of a Lookup1 block whose key is >= `id`.
    pub fn lookup_lower_bound(&self, b: BlockRef, id: u32) -> u32 {
        self.lk_lower_bound(b, id)
    }

    /// Element capacity of a data block's columns (LF1: slots, Lookup1: elements, LookupN: pool).
    pub fn block_capacity(&self, b: BlockRef) -> u32 {
        if self.is_list(b) { self.lkn_pool(b).0 } else { self.hdr(b).capacity }
    }

    /// Range column of a LookupN block: per key `start`, `len | cap << 16` (null otherwise).
    /// Holds `capacity` entries (the key capacity).
    pub fn list_ranges_raw(&self, b: BlockRef) -> *const u32 {
        if self.is_list(b) { self.lkn_ranges(b) } else { core::ptr::null() }
    }

    /// Presence bitmap of an LF1 block (`capacity / 64` words).
    ///
    /// The pointer stays valid until the block is freed (a structural change). Reading through
    /// it is the caller's responsibility.
    pub fn presence_raw(&self, b: BlockRef) -> *const u64 {
        self.bitmap_ptr(b)
    }

    /// Base pointer and element size of field column `field` of an LF1 block.
    ///
    /// Same validity rule as `presence_raw`. Writes through the pointer are only sound while no
    /// other code accesses the same column (the schedule guarantees this, spec 03 §4).
    /// Elements per instance of block `b` (LinearN repeat; 1 for LF1 and Lookup1).
    pub fn block_repeat(&self, b: BlockRef) -> u32 {
        self.rep(b)
    }
    /// The per-instance u8 `used` column of a counted LinearN block (null otherwise).
    pub fn used_raw(&self, b: BlockRef) -> *mut u8 {
        self.used_ptr(b).unwrap_or(core::ptr::null_mut())
    }
    /// Base of column `field` of block `b` and the element size. LinearN instance `slot` starts
    /// at element `slot * block_repeat(b)`.
    pub fn column_raw(&self, b: BlockRef, field: u16) -> (*mut u8, usize) {
        self.column_ptr(b, field)
    }

    // ---- instance queries ----------------------------------------------------------------------------
    /// Pattern of id (`PATTERN_NONE` if dead or never allocated).
    pub fn pattern_of(&self, id: u32) -> u16 {
        match self.locate(CORE_PATTERN, id) {
            Some((b, slot)) => unsafe { rd(self.column_ptr(b, 0).0.add(slot as usize * 2)) },
            None => PATTERN_NONE,
        }
    }
    pub fn generation_of(&self, id: u32) -> u32 {
        match self.locate(CORE_GENERATION, id) {
            Some((b, slot)) => unsafe { rd(self.column_ptr(b, 0).0.add(slot as usize * 4)) },
            None => 0,
        }
    }
    pub fn handle(&self, id: u32) -> Handle {
        Handle::new(id, self.generation_of(id))
    }

    /// Gives live instance `id` a new generation in place (pooled reuse, spec 10 §6.2): handles to
    /// its previous life go stale, but no stream epoch moves, so nothing that caches structure is
    /// invalidated. Returns the new handle (NULL if `id` is not alive).
    pub fn bump_generation(&mut self, id: u32) -> Handle {
        if self.pattern_of(id) == PATTERN_NONE {
            return Handle::NULL;
        }
        match self.locate(CORE_GENERATION, id) {
            Some((b, slot)) => unsafe {
                let p = self.column_ptr(b, 0).0.add(slot as usize * 4);
                let g = rd::<u32>(p).wrapping_add(1);
                core::ptr::write_unaligned(p as *mut u32, g);
                Handle::new(id, g)
            },
            None => Handle::NULL,
        }
    }

    /// Writes the schema defaults into every component instance `id` has (Linear1 storage;
    /// pooled reuse, spec 10 §6.2). Optional components stay as they are (present or absent);
    /// Lookup storage is left alone. No structural change.
    pub fn reset_defaults(&mut self, id: u32) {
        let p = self.pattern_of(id);
        if p == PATTERN_NONE {
            return;
        }
        let n = self.sch().pattern_entries(p).count();
        for i in 0..n {
            let c = self.sch().pattern_entries(p).nth(i).map(|e| e.comp).unwrap();
            if let Some((b, slot)) = self.locate(c, id)
                && !self.is_lookup(b)
                && self.has(id, c)
            {
                self.init_slots(c, b, slot, 1);
            }
        }
    }
    pub fn is_alive(&self, h: Handle) -> bool {
        self.pattern_of(h.id()) != PATTERN_NONE && self.generation_of(h.id()) == h.generation()
    }
    pub fn live(&self, c: u32) -> u32 {
        self.stream(c).live
    }
    pub fn has(&self, id: u32, c: u32) -> bool {
        match self.locate(c, id) {
            Some((b, _)) if self.is_lookup(b) => true,
            Some((b, slot)) => unsafe { *self.bitmap_ptr(b).add((slot / 64) as usize) >> (slot % 64) & 1 == 1 },
            None => false,
        }
    }

    // ---- host-side typed access (spec 04 §4.1) -----------------------------------------------------------
    pub fn field(&self, path: &str) -> Option<FieldRef> {
        let s = self.schema();
        let (c, i) = s.find_field(path)?;
        let f = s.component_field(c, i);
        Some(FieldRef { comp: c, index: i as u16, size: f.size, scalar: Scalar::from_u8(f.scalar)?, lanes: f.lanes })
    }

    pub fn get(&self, id: u32, f: FieldRef) -> Option<&[u8]> {
        let (p, n) = self.value_ptr(id, f)?;
        Some(unsafe { core::slice::from_raw_parts(p, n) })
    }

    pub fn get_mut(&mut self, id: u32, f: FieldRef) -> Option<&mut [u8]> {
        let (p, n) = self.value_ptr(id, f)?;
        Some(unsafe { core::slice::from_raw_parts_mut(p, n) })
    }

    /// Typed read of the instance's whole value: `T` must have the field's size times the
    /// LinearN repeat (e.g. `[f32; 4]` for four elements).
    pub fn read<T: Copy>(&self, id: u32, f: FieldRef) -> Option<T> {
        self.get(id, f).map(|b| {
            assert_eq!(size_of::<T>(), b.len(), "type size does not match field");
            unsafe { rd(b.as_ptr()) }
        })
    }

    /// Typed write of the whole value; returns false if the instance lacks the component.
    pub fn write<T: Copy>(&mut self, id: u32, f: FieldRef, v: T) -> bool {
        match self.get_mut(id, f) {
            Some(b) => {
                assert_eq!(size_of::<T>(), b.len(), "type size does not match field");
                unsafe { wr(b.as_mut_ptr(), v) };
                true
            }
            None => false,
        }
    }

    /// Element `k` of a LinearN field (`T` = one element); `None` if absent or `k` out of range.
    pub fn read_at<T: Copy>(&self, id: u32, f: FieldRef, k: u32) -> Option<T> {
        assert_eq!(size_of::<T>(), f.size as usize, "type size does not match the element");
        let b = self.get(id, f)?;
        let at = k as usize * f.size as usize;
        (at < b.len()).then(|| unsafe { rd(b.as_ptr().add(at)) })
    }

    /// Writes element `k` of a LinearN field; false if absent or out of range.
    pub fn write_at<T: Copy>(&mut self, id: u32, f: FieldRef, k: u32, v: T) -> bool {
        assert_eq!(size_of::<T>(), f.size as usize, "type size does not match the element");
        let size = f.size as usize;
        match self.get_mut(id, f) {
            Some(b) if (k as usize + 1) * size <= b.len() => {
                unsafe { wr(b.as_mut_ptr().add(k as usize * size), v) };
                true
            }
            _ => false,
        }
    }

    /// Elements per instance of component `c` at `id` (LinearN repeat, LookupN list length,
    /// else 1); `None` if absent.
    pub fn repeat_of(&self, id: u32, c: u32) -> Option<u32> {
        if !self.has(id, c) {
            return None;
        }
        self.locate(c, id).map(|(b, i)| if self.is_list(b) { self.lkn_range(b, i).1 } else { self.rep(b) })
    }

    /// Elements in use: the `used` count of a counted LinearN, else the repeat.
    pub fn count(&self, id: u32, c: u32) -> Option<u32> {
        if !self.has(id, c) {
            return None;
        }
        let (b, slot) = self.locate(c, id)?;
        if self.is_list(b) {
            return Some(self.lkn_range(b, slot).1);
        }
        Some(match self.used_ptr(b) {
            Some(u) => unsafe { *u.add(slot as usize) as u32 },
            None => self.rep(b),
        })
    }

    /// Sets the `used` count of a counted LinearN (clamped to the repeat); false otherwise.
    pub fn set_count(&mut self, id: u32, c: u32, n: u32) -> bool {
        if !self.has(id, c) {
            return false;
        }
        match self.locate(c, id) {
            Some((b, slot)) => match self.used_ptr(b) {
                Some(u) => {
                    unsafe { *u.add(slot as usize) = n.min(self.rep(b)).min(255) as u8 };
                    true
                }
                None => false,
            },
            None => false,
        }
    }

    /// Visits every data block (LF1 and Lookup1) of component `c` in ascending id order.
    pub fn for_each_block(&self, c: u32, mut f: impl FnMut(&BlockView)) {
        let l1 = self.stream(c).l1;
        if l1.0 == 0 {
            return;
        }
        for i in 0..1u32 << L1_BITS {
            let l2: BlockRef = unsafe { rd(self.arena.ptr(l1).add(64 + i as usize * 4)) };
            if l2.0 == 0 {
                continue;
            }
            for j in 0..1u32 << L2_BITS {
                let e: u64 = unsafe { rd(self.arena.ptr(l2).add(64 + j as usize * 8)) };
                if (entry_tag(e) == TAG_LINEAR || entry_tag(e) == TAG_LOOKUP) && entry_page(e) == 0 {
                    let b = entry_block(e);
                    let h = self.hdr(b);
                    let nf = self.stream(c).field_count as usize;
                    let base = self.arena.ptr(b) as *const u8;
                    let lookup = self.is_lookup(b);
                    let view = BlockView {
                        block: b,
                        format: if self.is_list(b) {
                            Format::Lkn
                        } else if lookup {
                            Format::Lk1
                        } else if h.format == Format::Lfn as u8 {
                            Format::Lfn
                        } else {
                            Format::Lf1
                        },
                        repeat: self.rep(b),
                        elements: if self.is_list(b) { self.lkn_pool(b).0 } else { h.capacity * self.rep(b) },
                        inst_start: h.inst_start,
                        capacity: h.capacity,
                        count: h.count,
                        live: h.live,
                        presence: if lookup {
                            &[]
                        } else {
                            unsafe { core::slice::from_raw_parts(self.bitmap_ptr(b), (h.capacity / 64) as usize) }
                        },
                        keys: if lookup { unsafe { core::slice::from_raw_parts(self.lk_keys(b), h.count as usize) } } else { &[] },
                        columns: unsafe { core::slice::from_raw_parts(base.add(64) as *const ColumnDesc, nf) },
                        base,
                    };
                    f(&view);
                }
            }
        }
    }

    // ---- invariants (spec 01 §10) ---------------------------------------------------------------------
    /// Checks invariants 1–5 and 7 over the whole arena. Invariant 6 (structural changes only at
    /// sync points) is enforced by API shape; 8 (no heap) by a test.
    pub fn validate(&self) -> Result<Stats, FabricError> {
        let ac = self.arena.check().map_err(FabricError::Corrupt)?;
        let mut st = Stats {
            blocks_allocated: ac.allocated,
            blocks_free: ac.free,
            data_blocks: ac.data_blocks,
            free_bytes: ac.free_bytes,
            brk_bytes: self.arena.brk() as u64,
            live_instances: 0,
        };
        // 3, 4, 5: streams, page tables, LF1 blocks
        let s = self.sch();
        let mut err = None;
        for c in 0..s.component_count() {
            let sd = self.stream(c);
            let (mut live, mut blocks) = (0u32, 0u32);
            self.for_each_block(c, |v| {
                if err.is_some() {
                    return;
                }
                let h = self.hdr(v.block);
                if v.format == Format::Lkn {
                    let (pool, used) = self.lkn_pool(v.block);
                    if used > pool
                        || (0..h.count).any(|i| {
                            let (s, len, cap) = self.lkn_range(v.block, i);
                            len > cap || s + cap > used
                        })
                    {
                        err = Some("LookupN ranges outside the pool");
                        return;
                    }
                }
                if v.format == Format::Lk1 || v.format == Format::Lkn {
                    let pages = self.lk_pages(v.block);
                    let (lo, hi) = (h.inst_start, h.inst_start + pages * PAGE);
                    let keys = v.keys();
                    if h.kind() != Some(Kind::Data) || h.stream_id != c {
                        err = Some("page entry points at a foreign block");
                    } else if !h.inst_start.is_multiple_of(PAGE) || pages == 0 || h.count > h.capacity || h.live != h.count || h.count == 0
                    {
                        err = Some("Lookup1 header inconsistent");
                    } else if keys.windows(2).any(|w| w[0] >= w[1]) || keys.iter().any(|&k| k < lo || k >= hi) {
                        err = Some("Lookup1 keys not sorted or outside the block's pages");
                    } else if (0..pages).any(|i| {
                        let e = self.page_entry(c, (h.inst_start >> PAGE_BITS) + i);
                        entry_tag(e) != TAG_LOOKUP || entry_block(e) != v.block || entry_page(e) != i
                    }) {
                        err = Some("Lookup1 pages not all mapped to the block");
                    }
                    live += h.live;
                    blocks += 1;
                    return;
                }
                let linear = h.format == Format::Lf1 as u8 || h.format == Format::Lfn as u8;
                let used_ok = match self.used_ptr(v.block) {
                    Some(u) => (0..h.capacity).all(|k| !v.present(k) || unsafe { *u.add(k as usize) } as u32 <= self.rep(v.block)),
                    None => true,
                };
                if !used_ok {
                    err = Some("LinearN used count above the repeat");
                } else if h.kind() != Some(Kind::Data) || !linear || h.stream_id != c {
                    err = Some("page entry points at a foreign block");
                } else if !h.inst_start.is_multiple_of(PAGE) || !h.capacity.is_multiple_of(PAGE) || h.capacity == 0 {
                    err = Some("LF1 block not page aligned");
                } else if !(h.live <= h.count && h.count <= h.capacity) {
                    err = Some("live <= count <= capacity violated");
                } else if v.presence_words().iter().map(|w| w.count_ones()).sum::<u32>() != h.live {
                    err = Some("presence popcount != live");
                } else if (0..h.capacity / PAGE).any(|i| {
                    let e = self.page_entry(c, (h.inst_start >> PAGE_BITS) + i);
                    entry_tag(e) != TAG_LINEAR || entry_block(e) != v.block || entry_page(e) != i
                }) {
                    err = Some("block pages not all mapped to the block");
                }
                live += h.live;
                blocks += 1;
            });
            if let Some(e) = err {
                return Err(FabricError::Corrupt(e));
            }
            if live != sd.live || blocks != sd.blocks {
                return Err(FabricError::Corrupt("stream live/block count mismatch"));
            }
        }
        // 7: every allocated id has core streams with the right pattern and its components
        for p in 1..s.pattern_count() as u16 {
            let pool = self.pool(p);
            let ep = 1u32 << pool.extent_pages_log2;
            let mut live = 0;
            for i in 0..pool.extents {
                let slot = self.extent_slot(&pool, i);
                let rec: ExtentRec = unsafe { rd(slot) };
                let mut used = 0;
                for bit in 0..ep * PAGE {
                    let id = (rec.start_page << PAGE_BITS) + bit;
                    let set = unsafe { *(slot.add(8) as *const u64).add((bit / 64) as usize) } >> (bit % 64) & 1 == 1;
                    if set {
                        used += 1;
                        if !self.has(id, CORE_GENERATION) || self.pattern_of(id) != p || s.pattern_components(p).any(|c| !self.has(id, c)) {
                            return Err(FabricError::Corrupt("allocated id lacks core streams or components"));
                        }
                    } else if self.pattern_of(id) != PATTERN_NONE {
                        return Err(FabricError::Corrupt("free id still has a pattern"));
                    }
                }
                if used + rec.free != ep * PAGE {
                    return Err(FabricError::Corrupt("extent free count mismatch"));
                }
                live += used;
            }
            if live != pool.live {
                return Err(FabricError::Corrupt("pool live mismatch"));
            }
            st.live_instances += live;
        }
        self.validate_assets()?;
        Ok(st)
    }
}

// ---- asset blobs (A0, spec 09 §4.4, 07 §7) ---------------------------------------------------------
// Each asset type's stream descriptor (asset types have no pages) holds an index block: header
// `count` blobs, `capacity` entries, `aux` = (current slab, bytes used in it, dead slab bytes, slab
// bytes in all), then per blob `(block, byte offset, elements, flags)`. Blobs up to
// ASSET_SLAB_MAX bytes are packed into 64 KiB slabs (chained through `next`); larger ones get a
// block of their own (flag ASSET_OWN). Everything lives in arena blocks, so snapshots, reloads and
// the GPU mirror (which copies the arena at identical offsets) carry the assets. Load-time work:
// no heap allocation, but blocks may be allocated and freed.
const ASSET_SLAB_ORDER: u8 = 16;
const ASSET_SLAB_MAX: usize = 16 << 10;
const ASSET_ALIGN: usize = 16;
const ASSET_OWN: u32 = 1;

impl Fabric {
    fn asset_ix(&self, c: u32) -> BlockRef {
        BlockRef(self.stream(c)._pad2[0])
    }
    fn set_asset_ix(&mut self, c: u32, b: BlockRef) {
        let mut sd = self.stream(c);
        sd._pad2[0] = b.0;
        self.set_stream(c, sd);
    }
    fn ix_aux(&self, ix: BlockRef, k: usize) -> u32 {
        u32::from_le_bytes(self.hdr(ix).aux[k * 4..k * 4 + 4].try_into().unwrap())
    }
    fn set_ix_aux(&mut self, ix: BlockRef, k: usize, v: u32) {
        self.hdr_mut(ix).aux[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn asset_entry(&self, ix: BlockRef, id: u32) -> [u32; 4] {
        unsafe { rd(self.arena.ptr(ix).add(64 + 16 * id as usize)) }
    }
    fn set_asset_entry(&mut self, ix: BlockRef, id: u32, e: [u32; 4]) {
        unsafe { wr(self.arena.ptr(ix).add(64 + 16 * id as usize), e) }
    }
    fn check_asset(&self, c: u32) -> Result<(), FabricError> {
        if c < self.sch().component_count() && self.sch().is_asset(c) { Ok(()) } else { Err(FabricError::NotAsset) }
    }

    /// Element size of asset type `c` (its struct's C layout).
    pub fn asset_stride(&self, c: u32) -> usize {
        self.sch().c_stride(c)
    }
    /// Blobs of asset type `c` (ids `0..count`).
    pub fn asset_count(&self, c: u32) -> u32 {
        if self.check_asset(c).is_err() {
            return 0;
        }
        let ix = self.asset_ix(c);
        if ix.0 == 0 { 0 } else { self.hdr(ix).count }
    }
    /// The index block of asset type `c` (0: none yet): what `Asset<T>` binds. Changes when the
    /// index grows; `stream_epoch(c)` changes with every upload.
    pub fn asset_index(&self, c: u32) -> u32 {
        if self.check_asset(c).is_err() { 0 } else { self.asset_ix(c).0 }
    }
    /// The bytes of blob `id` of asset type `c` (C layout, `asset_stride` per element).
    pub fn asset(&self, c: u32, id: u32) -> Option<&[u8]> {
        if id >= self.asset_count(c) {
            return None;
        }
        let [b, off, n, _] = self.asset_entry(self.asset_ix(c), id);
        if n == 0 {
            return Some(&[]);
        }
        let len = n as usize * self.asset_stride(c);
        Some(unsafe { core::slice::from_raw_parts(self.arena.ptr(BlockRef(b)).add(off as usize), len) })
    }

    /// Uploads a blob of asset type `c` (whole elements in C layout) and returns its id.
    pub fn add_asset(&mut self, c: u32, bytes: &[u8]) -> Result<u32, FabricError> {
        self.add_asset_parts(c, &[bytes])
    }

    /// [`Fabric::add_asset`] of the concatenation of `parts` (e.g. a kernel output's chunks),
    /// copied once into the blob.
    pub fn add_asset_parts(&mut self, c: u32, parts: &[&[u8]]) -> Result<u32, FabricError> {
        self.check_asset(c)?;
        if !parts.iter().map(|p| p.len()).sum::<usize>().is_multiple_of(self.asset_stride(c)) {
            return Err(FabricError::AssetSize);
        }
        let n = self.asset_count(c);
        let ix = self.asset_index_for(c, n + 1)?;
        let e = self.place_asset_parts(c, ix, parts)?;
        self.set_asset_entry(ix, n, e);
        self.hdr_mut(ix).count = n + 1;
        self.touch_stream(c);
        Ok(n)
    }

    /// Replaces blob `id` of asset type `c`. The old bytes are freed (own block) or become dead
    /// slab space, compacted once it outweighs the live slab bytes.
    pub fn set_asset(&mut self, c: u32, id: u32, bytes: &[u8]) -> Result<(), FabricError> {
        self.check_asset(c)?;
        if !bytes.len().is_multiple_of(self.asset_stride(c)) {
            return Err(FabricError::AssetSize);
        }
        if id >= self.asset_count(c) {
            return Err(FabricError::NoSuchAsset);
        }
        let ix = self.asset_ix(c);
        let old = self.asset_entry(ix, id);
        let e = self.place_asset_parts(c, ix, &[bytes])?;
        self.set_asset_entry(ix, id, e);
        if old[3] & ASSET_OWN != 0 {
            self.arena.free(BlockRef(old[0]));
        } else if old[2] > 0 {
            let dead = self.ix_aux(ix, 2) + (old[2] as usize * self.asset_stride(c)) as u32;
            self.set_ix_aux(ix, 2, dead);
            if dead > (1 << ASSET_SLAB_ORDER) && 2 * dead > self.ix_aux(ix, 3) {
                self.compact_assets(c)?;
            }
        }
        self.touch_stream(c);
        Ok(())
    }

    /// The index block with room for `need` entries (created or grown).
    fn asset_index_for(&mut self, c: u32, need: u32) -> Result<BlockRef, FabricError> {
        let ix = self.asset_ix(c);
        if ix.0 != 0 && self.hdr(ix).capacity >= need {
            return Ok(ix);
        }
        let entries = (need as usize).max(if ix.0 == 0 { 64 } else { 2 * self.hdr(ix).capacity as usize });
        let order = order_for(64 + 16 * entries, self.arena.min_order());
        if order > self.arena.max_order() {
            return Err(FabricError::AssetTooLarge);
        }
        let nb = self.arena.alloc_zeroed(order, Kind::Directory)?;
        let cap = (((1usize << order) - 64) / 16) as u32;
        if ix.0 != 0 {
            let h = *self.hdr(ix);
            unsafe { core::ptr::copy_nonoverlapping(self.arena.ptr(ix).add(64), self.arena.ptr(nb).add(64), 16 * h.count as usize) };
            let nh = self.hdr_mut(nb);
            nh.count = h.count;
            nh.aux = h.aux;
            self.arena.free(ix);
        }
        let nh = self.hdr_mut(nb);
        nh.stream_id = c;
        nh.capacity = cap;
        self.set_asset_ix(c, nb);
        Ok(nb)
    }

    /// Copies `bytes` into a slab or a block of their own: the blob's index entry.
    fn place_asset_parts(&mut self, c: u32, ix: BlockRef, parts: &[&[u8]]) -> Result<[u32; 4], FabricError> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let n = (len / self.asset_stride(c)) as u32;
        if n == 0 {
            return Ok([0, 0, 0, 0]);
        }
        let copy = |dst: *mut u8| {
            let mut at = 0;
            for p in parts {
                unsafe { core::ptr::copy_nonoverlapping(p.as_ptr(), dst.add(at), p.len()) };
                at += p.len();
            }
        };
        if len <= ASSET_SLAB_MAX {
            let (mut slab, mut at) = (BlockRef(self.ix_aux(ix, 0)), (self.ix_aux(ix, 1) as usize).next_multiple_of(ASSET_ALIGN));
            if slab.0 == 0 || at + len > 1 << ASSET_SLAB_ORDER {
                let nb = self.arena.alloc(ASSET_SLAB_ORDER, Kind::Asset)?;
                let h = self.hdr_mut(nb);
                h.stream_id = c;
                h.next = if slab.0 == 0 { BlockRef::NONE } else { slab };
                slab = nb;
                at = 64;
                self.set_ix_aux(ix, 0, slab.0);
            }
            copy(unsafe { self.arena.ptr(slab).add(at) });
            self.set_ix_aux(ix, 1, (at + len) as u32);
            let total = self.ix_aux(ix, 3) + len as u32;
            self.set_ix_aux(ix, 3, total);
            return Ok([slab.0, at as u32, n, 0]);
        }
        let order = order_for(64 + len, self.arena.min_order());
        if order > self.arena.max_order() {
            return Err(FabricError::AssetTooLarge);
        }
        let b = self.arena.alloc(order, Kind::Asset)?;
        self.hdr_mut(b).stream_id = c;
        copy(unsafe { self.arena.ptr(b).add(64) });
        Ok([b.0, 64, n, ASSET_OWN])
    }

    /// Moves the live slab blobs of asset type `c` into fresh slabs and frees the old ones.
    fn compact_assets(&mut self, c: u32) -> Result<(), FabricError> {
        let ix = self.asset_ix(c);
        let old = BlockRef(self.ix_aux(ix, 0));
        for k in 0..4 {
            self.set_ix_aux(ix, k, 0);
        }
        let stride = self.asset_stride(c);
        for id in 0..self.hdr(ix).count {
            let e = self.asset_entry(ix, id);
            if e[3] & ASSET_OWN != 0 || e[2] == 0 {
                continue;
            }
            // the old slabs stay allocated until every blob moved
            let src = unsafe { core::slice::from_raw_parts(self.arena.ptr(BlockRef(e[0])).add(e[1] as usize), e[2] as usize * stride) };
            let e2 = self.place_asset_parts(c, ix, &[src])?;
            self.set_asset_entry(ix, id, e2);
        }
        self.free_chain(old);
        Ok(())
    }

    fn free_chain(&mut self, mut b: BlockRef) {
        while b.0 != 0 && b.is_some() {
            let next = self.hdr(b).next;
            self.arena.free(b);
            b = next;
        }
    }

    /// Frees every block of the asset store with index block `ix` (removed asset types).
    fn free_asset_store(&mut self, ix: BlockRef) {
        if ix.0 == 0 {
            return;
        }
        for id in 0..self.hdr(ix).count {
            let e = self.asset_entry(ix, id);
            if e[3] & ASSET_OWN != 0 {
                self.arena.free(BlockRef(e[0]));
            }
        }
        self.free_chain(BlockRef(self.ix_aux(ix, 0)));
        self.arena.free(ix);
    }

    /// Re-stamps an asset store's blocks with the asset type's new id (in-place reloads).
    fn restamp_asset_store(&mut self, ix: BlockRef, c: u32, epoch: u32) -> (u64, u64) {
        let (mut blocks, mut bytes) = (0u64, 0u64);
        if ix.0 == 0 {
            return (0, 0);
        }
        let mut stamp = |f: &mut Fabric, b: BlockRef| {
            let h = f.hdr_mut(b);
            h.stream_id = c;
            h.schema_epoch = epoch;
            blocks += 1;
            bytes += 1u64 << h.order;
        };
        stamp(self, ix);
        for id in 0..self.hdr(ix).count {
            let e = self.asset_entry(ix, id);
            if e[3] & ASSET_OWN != 0 {
                stamp(self, BlockRef(e[0]));
            }
        }
        let mut b = BlockRef(self.ix_aux(ix, 0));
        while b.0 != 0 && b.is_some() {
            stamp(self, b);
            b = self.hdr(b).next;
        }
        (blocks, bytes)
    }

    /// Invariants of every asset store: index and blobs in blocks of the right kind and owner.
    fn validate_assets(&self) -> Result<(), FabricError> {
        let s = self.sch();
        for c in 0..s.component_count() {
            if !s.is_asset(c) {
                continue;
            }
            let ix = self.asset_ix(c);
            if ix.0 == 0 {
                continue;
            }
            let h = self.hdr(ix);
            if h.kind() != Some(Kind::Directory) || h.stream_id != c || h.count > h.capacity {
                return Err(FabricError::Corrupt("asset index block"));
            }
            let stride = s.c_stride(c);
            for id in 0..h.count {
                let [b, off, n, _] = self.asset_entry(ix, id);
                if n == 0 {
                    continue;
                }
                let bh = self.hdr(BlockRef(b));
                if bh.kind() != Some(Kind::Asset) || off as usize + n as usize * stride > 1usize << bh.order {
                    return Err(FabricError::Corrupt("asset blob outside its block"));
                }
            }
        }
        Ok(())
    }
}

// ---- migration (spec 01 §8.3, M5a) ------------------------------------------------------------------
/// How one field of the new schema is filled by [`Fabric::migrate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldMap {
    /// Keep the schema default.
    Default,
    /// Copy old field `.0` byte for byte (same type).
    Copy(u16),
    /// Convert old field `.0` lane by lane (Rust `as` semantics; missing lanes keep the default).
    Cast(u16),
}

/// What a migration maps, by new schema ids (built by `se_schema::plan_migration`).
#[cfg(feature = "std")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationPlan {
    /// Per new component: the old component its data comes from.
    pub components: std::vec::Vec<Option<u32>>,
    /// Per new component, per new field.
    pub fields: std::vec::Vec<std::vec::Vec<FieldMap>>,
    /// Per new pattern: the old pattern whose instances it takes over.
    pub patterns: std::vec::Vec<Option<u16>>,
}

/// What a migration did (M5b): blocks copied whole (unchanged streams) and instances whose
/// components were converted one by one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MigrationStats {
    pub blocks_copied: u32,
    pub bytes_copied: u64,
    pub instances_converted: u32,
}

/// A scalar read for a `Cast`.
#[cfg(feature = "std")]
#[derive(Clone, Copy)]
enum Num {
    I(i128),
    F(f64),
}

#[cfg(feature = "std")]
fn read_num(s: Scalar, b: &[u8]) -> Num {
    let a = |n: usize| -> [u8; 8] {
        let mut x = [0u8; 8];
        x[..n].copy_from_slice(&b[..n]);
        x
    };
    match s {
        Scalar::U8 => Num::I(b[0] as i128),
        Scalar::I8 => Num::I(b[0] as i8 as i128),
        Scalar::U16 => Num::I(u16::from_le_bytes([b[0], b[1]]) as i128),
        Scalar::I16 => Num::I(i16::from_le_bytes([b[0], b[1]]) as i128),
        Scalar::U32 | Scalar::Bool32 => Num::I(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i128),
        Scalar::I32 => Num::I(i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i128),
        Scalar::U64 => Num::I(u64::from_le_bytes(a(8)) as i128),
        Scalar::I64 => Num::I(i64::from_le_bytes(a(8)) as i128),
        Scalar::F16 => Num::F(f16_to_f32(u16::from_le_bytes([b[0], b[1]])) as f64),
        Scalar::F32 => Num::F(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
        Scalar::F64 => Num::F(f64::from_le_bytes(a(8))),
    }
}

#[cfg(feature = "std")]
fn write_num(s: Scalar, v: Num, out: &mut [u8]) {
    let i = match v {
        Num::I(i) => i,
        Num::F(f) => f as i128,
    };
    let f = match v {
        Num::I(i) => i as f64,
        Num::F(f) => f,
    };
    match s {
        Scalar::U8 => out[0] = i as u8,
        Scalar::I8 => out[0] = i as i8 as u8,
        Scalar::U16 => out[..2].copy_from_slice(&(i as u16).to_le_bytes()),
        Scalar::I16 => out[..2].copy_from_slice(&(i as i16).to_le_bytes()),
        Scalar::U32 | Scalar::Bool32 => out[..4].copy_from_slice(&(i as u32).to_le_bytes()),
        Scalar::I32 => out[..4].copy_from_slice(&(i as i32).to_le_bytes()),
        Scalar::U64 => out[..8].copy_from_slice(&(i as u64).to_le_bytes()),
        Scalar::I64 => out[..8].copy_from_slice(&(i as i64).to_le_bytes()),
        Scalar::F16 => out[..2].copy_from_slice(&f32_to_f16(f as f32).to_le_bytes()),
        Scalar::F32 => out[..4].copy_from_slice(&(f as f32).to_le_bytes()),
        Scalar::F64 => out[..8].copy_from_slice(&f.to_le_bytes()),
    }
}

#[cfg(feature = "std")]
fn f16_to_f32(h: u16) -> f32 {
    let (sign, exp, man) = ((h >> 15) as u32, ((h >> 10) & 0x1F) as u32, (h & 0x3FF) as u32);
    let bits = match exp {
        0 if man == 0 => sign << 31,
        0 => {
            // subnormal: normalize
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            (sign << 31) | ((e as u32) << 23) | ((m & 0x3FF) << 13)
        }
        0x1F => (sign << 31) | 0x7F80_0000 | (man << 13),
        _ => (sign << 31) | ((exp + 127 - 15) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

#[cfg(feature = "std")]
fn f32_to_f16(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xFF) as i32;
    let man = x & 0x7F_FFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1F {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (man | 0x80_0000) >> (1 - e);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    sign | ((e as u16) << 10) | ((man + 0x1000) >> 13) as u16
}

#[cfg(feature = "std")]
impl Fabric {
    /// The arena parameters this fabric was created with (reserve rounded to `max_order`).
    pub fn arena_config(&self) -> ArenaConfig {
        ArenaConfig { reserve_bytes: self.root().reserve_bytes, min_order: self.arena.min_order(), max_order: self.arena.max_order() }
    }
    /// Live instances of pattern `p`.
    pub fn pattern_live(&self, p: u16) -> u32 {
        self.pool(p).live
    }
    /// Id extents claimed by pattern `p`'s pool.
    pub fn pattern_extents(&self, p: u16) -> u32 {
        self.pool(p).extents
    }

    fn field_ref(&self, c: u32, i: u32) -> Option<FieldRef> {
        let f = self.sch().component_field(c, i);
        Some(FieldRef { comp: c, index: i as u16, size: f.size, scalar: Scalar::from_u8(f.scalar)?, lanes: f.lanes })
    }

    /// Builds a new fabric with schema `schema_bytes` holding this fabric's instances (spec 01
    /// §8.3). Ids and generations are kept, so handles stay valid (and stale ones stale); each
    /// pattern's extents are re-created at the same id pages. Component data is copied per
    /// `plan`; fixed arrays and lists element by element (as many as both sides hold).
    /// The source is not modified: a failed migration leaves it as it was.
    pub fn migrate(&self, cfg: ArenaConfig, schema_bytes: &[u8], plan: &MigrationPlan) -> Result<Fabric, FabricError> {
        self.migrate_stats(cfg, schema_bytes, plan).map(|x| x.0)
    }

    /// Copies block `b` of old component `oc` whole into `nf` as a block of component `nc` and
    /// maps its pages (unchanged layout and storage).
    fn copy_block_into(&self, nf: &mut Fabric, b: BlockRef, nc: u32) -> Result<u64, FabricError> {
        let h = *self.hdr(b);
        let nb = nf.arena.alloc(h.order, Kind::Data)?;
        let bytes = 1usize << h.order;
        unsafe { core::ptr::copy_nonoverlapping(self.arena.ptr(b), nf.arena.ptr(nb), bytes) };
        let epoch = nf.sch().hdr.epoch;
        {
            let nh = nf.hdr_mut(nb);
            nh.stream_id = nc;
            nh.schema_epoch = epoch;
            nh.next = BlockRef::NONE;
            nh.prev = BlockRef::NONE;
        }
        let (tag, pages) = if self.is_lookup(b) { (TAG_LOOKUP, self.lk_pages(b)) } else { (TAG_LINEAR, h.capacity / PAGE) };
        let first = h.inst_start >> PAGE_BITS;
        for i in 0..pages {
            nf.set_page_entry(nc, first + i, entry(nb, tag, i))?;
        }
        let mut sd = nf.stream(nc);
        sd.blocks += 1;
        sd.live += h.live;
        sd.struct_epoch += 1;
        nf.set_stream(nc, sd);
        Ok(bytes as u64)
    }

    /// [`Fabric::migrate`] with statistics. A component whose layout, storage format and block
    /// order are unchanged in a pattern is copied block by block (memcpy) instead of instance
    /// by instance.
    pub fn migrate_stats(
        &self,
        cfg: ArenaConfig,
        schema_bytes: &[u8],
        plan: &MigrationPlan,
    ) -> Result<(Fabric, MigrationStats), FabricError> {
        let mut nf = Fabric::create(cfg, schema_bytes)?;
        let (os, ns) = (self.sch(), nf.sch());
        if plan.components.len() != ns.component_count() as usize || plan.patterns.len() != ns.pattern_count() as usize {
            return Err(FabricError::Corrupt("migration plan does not match the new schema"));
        }
        let mut stats = MigrationStats::default();
        let mut pmap = std::vec![None; os.pattern_count() as usize];
        for (np, op) in plan.patterns.iter().enumerate() {
            if let Some(op) = *op {
                pmap[op as usize] = Some(np as u16);
            }
        }
        // fast[np][nc]: component nc of pattern np keeps the layout it had in the old pattern
        let same_layout = |oc: u32, nc: u32| {
            let (ocd, ncd) = (os.component(oc), ns.component(nc));
            ocd.field_count == ncd.field_count
                && plan.fields[nc as usize].iter().enumerate().all(|(i, m)| *m == FieldMap::Copy(i as u16))
                && (0..ncd.field_count as u32).all(|i| {
                    let (a, b) = (os.component_field(oc, i), ns.component_field(nc, i));
                    (a.scalar, a.lanes, a.size) == (b.scalar, b.lanes, b.size)
                })
        };
        let fast: std::vec::Vec<std::vec::Vec<bool>> = (0..ns.pattern_count() as u16)
            .map(|np| {
                (0..ns.component_count())
                    .map(|nc| {
                        let (Some(op), Some(oc)) = (plan.patterns[np as usize], plan.components[nc as usize]) else { return false };
                        if nc < 2 {
                            return true; // core streams are copied whole
                        }
                        if ns.is_type_only(nc) || os.is_type_only(oc) || np == 0 {
                            return false;
                        }
                        match (os.pattern_entry(op, oc), ns.pattern_entry(np, nc)) {
                            (Some(a), Some(b)) => {
                                (a.format, a.flags, a.repeat()) == (b.format, b.flags, b.repeat())
                                    && (a.is_lookup() || a.is_list() || os.pattern(op).block_order == ns.pattern(np).block_order)
                                    && same_layout(oc, nc)
                            }
                            _ => false,
                        }
                    })
                    .collect()
            })
            .collect();
        // every old extent, in id order
        let mut exts = std::vec::Vec::new();
        for p in 1..os.pattern_count() as u16 {
            let pool = self.pool(p);
            for i in 0..pool.extents {
                let rec: ExtentRec = unsafe { rd(self.extent_slot(&pool, i)) };
                exts.push((rec.start_page, p, i));
            }
        }
        exts.sort_unstable();
        // core streams (generation of every id that ever existed, pattern) copied whole: stale
        // handles stay stale; pattern ids are remapped when the numbering changed
        for c in [CORE_GENERATION, CORE_PATTERN] {
            let mut blocks = std::vec::Vec::new();
            self.for_each_block(c, |v| blocks.push(v.block));
            for b in blocks {
                stats.bytes_copied += self.copy_block_into(&mut nf, b, c)?;
                stats.blocks_copied += 1;
            }
        }
        if pmap.iter().enumerate().any(|(op, np)| np.is_some_and(|np| np as usize != op)) {
            let mut blocks = std::vec::Vec::new();
            nf.for_each_block(CORE_PATTERN, |v| blocks.push((v.block, v.capacity)));
            for (b, cap) in blocks {
                let col = nf.column_ptr(b, 0).0 as *mut u16;
                for k in 0..cap as usize {
                    let v = unsafe { *col.add(k) };
                    if v != PATTERN_NONE {
                        let np =
                            pmap.get(v as usize).copied().flatten().ok_or(FabricError::Corrupt("live instance of an unmapped pattern"))?;
                        unsafe { *col.add(k) = np };
                    }
                }
            }
        }
        for &(start, op, idx) in &exts {
            let pool = self.pool(op);
            let ep = 1u32 << pool.extent_pages_log2;
            let slot = self.extent_slot(&pool, idx);
            let bits = unsafe { slot.add(8) as *const u64 };
            let bit = |i: u32| unsafe { *bits.add((i / 64) as usize) } >> (i % 64) & 1 == 1;
            let base = start << PAGE_BITS;
            let Some(np) = pmap[op as usize] else {
                if (0..ep * PAGE).any(bit) {
                    return Err(FabricError::Corrupt("migration drops a pattern with live instances"));
                }
                continue;
            };
            if 1u32 << nf.pool(np).extent_pages_log2 != ep {
                return Err(FabricError::Corrupt("migration changes the extent size of a pattern with extents"));
            }
            let ni = nf.new_extent_at(np, Some(start))?;
            // live ids: allocate in the new pool and spawn with defaults
            let nslot = nf.extent_slot(&nf.pool(np), ni);
            let nbits = unsafe { nslot.add(8) as *mut u64 };
            let mut i = 0;
            while i < ep * PAGE {
                if !bit(i) {
                    i += 1;
                    continue;
                }
                let s0 = i;
                while i < ep * PAGE && bit(i) {
                    unsafe { *nbits.add((i / 64) as usize) |= 1 << (i % 64) };
                    i += 1;
                }
                let run = base + s0..base + i;
                nf.spawn_run_skip(np, run.clone(), start, ep, &fast[np as usize])?;
                unsafe { wr(nslot.add(4), rd::<u32>(nslot.add(4)) - (run.end - run.start)) };
                let mut pd = nf.pool(np);
                pd.live += run.end - run.start;
                nf.set_pool(np, pd);
            }
        }
        unsafe {
            let (r, n) = (self.root(), &mut *nf.arena.root());
            n.next_id_page = n.next_id_page.max(r.next_id_page);
            n.frame = r.frame;
        }
        // unchanged streams: whole blocks, per (component, pattern)
        let mut owner = std::vec::Vec::new(); // (start page, pages, old pattern)
        for &(start, op, _) in &exts {
            owner.push((start, 1u32 << self.pool(op).extent_pages_log2, op));
        }
        for nc in 2..ns.component_count() {
            let Some(oc) = plan.components[nc as usize] else { continue };
            if !(1..ns.pattern_count() as usize).any(|np| fast[np][nc as usize]) {
                continue;
            }
            let mut blocks = std::vec::Vec::new();
            self.for_each_block(oc, |v| blocks.push((v.block, v.inst_start >> PAGE_BITS)));
            for (b, page) in blocks {
                let op = owner.iter().find(|&&(s, n, _)| page >= s && page < s + n).map(|x| x.2);
                let np = op.and_then(|op| pmap[op as usize]);
                if np.is_some_and(|np| fast[np as usize][nc as usize]) {
                    stats.bytes_copied += self.copy_block_into(&mut nf, b, nc)?;
                    stats.blocks_copied += 1;
                }
            }
        }
        // changed streams: instance by instance
        let end = self.id_page_end() << PAGE_BITS;
        let mut converted = std::vec![false; end as usize];
        for nc in 2..ns.component_count() {
            let Some(oc) = plan.components[nc as usize] else { continue };
            if ns.is_type_only(nc) || os.is_type_only(oc) {
                continue;
            }
            // only extents whose new pattern stores nc differently need the per-instance path
            let ids = exts.iter().filter_map(|&(start, op, _)| {
                let np = pmap[op as usize]?;
                let slow = !fast[np as usize][nc as usize] && ns.pattern_entry(np, nc).is_some();
                slow.then(|| (start << PAGE_BITS)..((start + (1u32 << self.pool(op).extent_pages_log2)) << PAGE_BITS))
            });
            for id in ids.flatten() {
                if !self.has(id, oc) || self.pattern_of(id) == PATTERN_NONE {
                    continue;
                }
                let np = nf.pattern_of(id);
                converted[id as usize] = true;
                let Some(e) = ns.pattern_entry(np, nc) else { continue }; // dropped from the pattern
                if e.optional() && !nf.has(id, nc) {
                    nf.add_component(nf.handle(id), nc)?;
                }
                let used = self.count(id, oc).unwrap_or(0);
                if e.is_list() {
                    for _ in 0..used {
                        nf.list_push(id, nc)?;
                    }
                } else if e.counted() {
                    nf.set_count(id, nc, used);
                }
                for (i, fm) in plan.fields[nc as usize].iter().enumerate() {
                    let of = match *fm {
                        FieldMap::Default => continue,
                        FieldMap::Copy(of) | FieldMap::Cast(of) => of,
                    };
                    let (Some(ofr), Some(nfr)) = (self.field_ref(oc, of as u32), nf.field_ref(nc, i as u32)) else { continue };
                    let src = self.get(id, ofr).unwrap_or(&[]);
                    let (ssz, dsz) = (ofr.size as usize, nfr.size as usize);
                    let Some(dst) = nf.get_mut(id, nfr) else { continue };
                    let n = (src.len() / ssz).min(dst.len() / dsz);
                    for k in 0..n {
                        let (s, d) = (&src[k * ssz..(k + 1) * ssz], &mut dst[k * dsz..(k + 1) * dsz]);
                        if let FieldMap::Copy(_) = fm {
                            let m = ssz.min(dsz);
                            d[..m].copy_from_slice(&s[..m]);
                            continue;
                        }
                        let (sl, dl) = (ofr.scalar.size(), nfr.scalar.size());
                        for l in 0..(ofr.lanes as usize).min(nfr.lanes as usize) {
                            let v = read_num(ofr.scalar, &s[l * sl..]);
                            write_num(nfr.scalar, v, &mut d[l * dl..(l + 1) * dl]);
                        }
                    }
                }
            }
        }
        stats.instances_converted = converted.iter().filter(|&&c| c).count() as u32;
        nf.validate()?;
        // asset blobs of asset types that keep their layout (A0); others start empty
        for nc in 2..ns.component_count() {
            let Some(oc) = plan.components[nc as usize] else { continue };
            if !(ns.is_asset(nc) && os.is_asset(oc) && same_layout(oc, nc)) {
                continue;
            }
            for id in 0..self.asset_count(oc) {
                let b = self.asset(oc, id).unwrap();
                stats.bytes_copied += b.len() as u64;
                nf.add_asset(nc, b)?;
            }
        }
        Ok((nf, stats))
    }
}

// ---- in-place reload (spec 01 §8.2/§8.3, M5c) ----------------------------------------------------------
#[cfg(feature = "std")]
impl Fabric {
    /// Stream descriptor `c` of the streams directory `dir` (the running one or an old one).
    fn stream_in(&self, dir: BlockRef, c: u32) -> StreamDesc {
        unsafe { rd(self.arena.ptr(dir).add(64 + c as usize * 32)) }
    }

    /// Page entry of `page` in the page table rooted at `l1`.
    fn page_entry_l1(&self, l1: BlockRef, page: u32) -> u64 {
        if l1.0 == 0 || page >= MAX_PAGES {
            return TAG_ABSENT;
        }
        unsafe {
            let l2: BlockRef = rd(self.arena.ptr(l1).add(64 + (page >> L2_BITS) as usize * 4));
            if l2.0 == 0 {
                return TAG_ABSENT;
            }
            rd(self.arena.ptr(l2).add(64 + (page & ((1 << L2_BITS) - 1)) as usize * 8))
        }
    }

    /// Block and slot (element index for keyed blocks) of `id` in the stream rooted at `l1`, if
    /// present. Uses only block-local data, so it works for streams of another schema.
    fn locate_l1(&self, l1: BlockRef, id: u32) -> Option<(BlockRef, u32)> {
        let e = self.page_entry_l1(l1, id >> PAGE_BITS);
        let b = entry_block(e);
        match entry_tag(e) {
            TAG_LINEAR => {
                let slot = id - self.hdr(b).inst_start;
                let present = unsafe { *self.bitmap_ptr(b).add((slot / 64) as usize) >> (slot % 64) & 1 == 1 };
                present.then_some((b, slot))
            }
            TAG_LOOKUP => self.lk_find(b, id).map(|i| (b, i)),
            _ => None,
        }
    }

    /// Bytes of field `field` of `id` in the stream rooted at `l1` (all elements), and the used
    /// count (LinearN counted / LookupN length / repeat).
    fn value_l1(&self, l1: BlockRef, field: u16, id: u32) -> Option<(*const u8, usize, u32)> {
        let (b, slot) = self.locate_l1(l1, id)?;
        let (col, size) = self.column_ptr(b, field);
        if self.is_list(b) {
            let (st, len, _) = self.lkn_range(b, slot);
            return Some((unsafe { col.add(st as usize * size) }, len as usize * size, len));
        }
        let rep = self.rep(b) as usize;
        let used = match self.used_ptr(b) {
            Some(u) => unsafe { *u.add(slot as usize) as u32 },
            None => rep as u32,
        };
        Some((unsafe { col.add(slot as usize * size * rep) }, size * rep, used))
    }

    /// Frees every data block and page-table block of the stream rooted at `l1`.
    fn free_stream_l1(&mut self, l1: BlockRef) {
        if l1.0 == 0 {
            return;
        }
        let mut blocks = std::vec::Vec::new();
        let mut tables = std::vec::Vec::new();
        for i in 0..1u32 << L1_BITS {
            let l2: BlockRef = unsafe { rd(self.arena.ptr(l1).add(64 + i as usize * 4)) };
            if l2.0 == 0 {
                continue;
            }
            tables.push(l2);
            for j in 0..1u32 << L2_BITS {
                let e: u64 = unsafe { rd(self.arena.ptr(l2).add(64 + j as usize * 8)) };
                if entry_tag(e) != TAG_ABSENT && entry_page(e) == 0 {
                    blocks.push(entry_block(e));
                }
            }
        }
        for b in blocks.into_iter().chain(tables).chain(std::iter::once(l1)) {
            self.arena.free(b);
        }
    }

    /// Inserts ids `run` into component `c` of pattern `p` (defaults), whatever its format.
    fn insert_run(&mut self, p: u16, c: u32, run: Range<u32>, ext_start: u32, ext_pages: u32) -> Result<(), FabricError> {
        let e = self.sch().pattern_entry(p, c).ok_or(FabricError::NotInPattern)?;
        if e.is_list() {
            self.lkn_insert_run(c, run, ext_start, ext_pages)
        } else if e.is_lookup() {
            self.lk_insert_run(c, run, ext_start, ext_pages)
        } else {
            self.materialize(c, Some(p), run, ext_start, ext_pages)
        }
    }

    /// Reloads the schema **in place** (spec 01 §8.2): no second fabric, no copy of unchanged
    /// data. Components whose layout and storage are the same in every pattern keep their blocks
    /// and page tables as they are; changed components are rebuilt from the old data into new
    /// blocks of the same arena. Ids, generations, pools and extents stay put.
    ///
    /// Transactional: everything that can fail (allocations, conversions) happens while the old
    /// directories, page tables and blocks are left untouched; on error the new allocations are
    /// freed and the fabric is exactly as before. The commit that follows cannot fail.
    pub fn reload_in_place(&mut self, schema_bytes: &[u8], plan: &MigrationPlan) -> Result<MigrationStats, FabricError> {
        let ns = Schema::parse(schema_bytes).map_err(FabricError::Schema)?;
        let os = self.sch(); // stays valid: the old schema block is freed only at commit
        if plan.components.len() != ns.component_count() as usize || plan.patterns.len() != ns.pattern_count() as usize {
            return Err(FabricError::Corrupt("migration plan does not match the new schema"));
        }
        let mut pmap = std::vec![None; os.pattern_count() as usize];
        for (np, op) in plan.patterns.iter().enumerate() {
            if let Some(op) = *op {
                pmap[op as usize] = Some(np as u16);
            }
        }
        for op in 1..os.pattern_count() as u16 {
            match pmap[op as usize] {
                None if self.pool(op).live > 0 => return Err(FabricError::Corrupt("reload drops a pattern with live instances")),
                Some(np) if self.pool(op).extents > 0 && os.pattern(op).extent_pages_log2 != ns.pattern(np).extent_pages_log2 => {
                    return Err(FabricError::Corrupt("reload changes the extent size of a pattern with extents"));
                }
                _ => {}
            }
        }
        // kept[nc]: same fields and the same storage in every mapped pattern
        let same_layout = |oc: u32, nc: u32| {
            let (ocd, ncd) = (os.component(oc), ns.component(nc));
            ocd.field_count == ncd.field_count
                && plan.fields[nc as usize].iter().enumerate().all(|(i, m)| *m == FieldMap::Copy(i as u16))
                && (0..ncd.field_count as u32).all(|i| {
                    let (a, b) = (os.component_field(oc, i), ns.component_field(nc, i));
                    (a.scalar, a.lanes, a.size) == (b.scalar, b.lanes, b.size)
                })
        };
        let kept: std::vec::Vec<bool> = (0..ns.component_count())
            .map(|nc| {
                let Some(oc) = plan.components[nc as usize] else { return false };
                if nc < 2 {
                    return true;
                }
                // asset stores with the same layout stay where they are (A0)
                if ns.is_asset(nc) && os.is_asset(oc) && same_layout(oc, nc) {
                    return true;
                }
                if ns.is_type_only(nc) || os.is_type_only(oc) || !same_layout(oc, nc) {
                    return false;
                }
                (1..os.pattern_count() as u16).all(|op| {
                    let a = os.pattern_entry(op, oc);
                    let b = pmap[op as usize].and_then(|np| ns.pattern_entry(np, nc));
                    match (a, b) {
                        (None, None) => true,
                        (Some(_), None) if self.pool(op).live == 0 => true,
                        (Some(a), Some(b)) => {
                            let np = pmap[op as usize].unwrap();
                            (a.format, a.flags, a.repeat()) == (b.format, b.flags, b.repeat())
                                && (a.is_lookup() || a.is_list() || os.pattern(op).block_order == ns.pattern(np).block_order)
                        }
                        _ => false,
                    }
                })
            })
            .collect();

        // ---- prepare: new directories next to the old ones ------------------------------------
        let old_root = *self.root();
        let mut staged: std::vec::Vec<BlockRef> = std::vec::Vec::new();
        let min = self.arena.min_order();
        let alloc = |f: &mut Fabric, bytes: usize, kind: Kind, staged: &mut std::vec::Vec<BlockRef>| -> Result<BlockRef, FabricError> {
            let o = order_for(bytes, min);
            if o > f.arena.max_order() {
                return Err(FabricError::SchemaTooLarge);
            }
            let b = f.arena.alloc_zeroed(o, kind)?;
            staged.push(b);
            Ok(b)
        };
        let undo = |f: &mut Fabric, staged: &[BlockRef]| {
            for &b in staged {
                f.arena.free(b);
            }
        };
        let prep = (|| -> Result<(BlockRef, BlockRef, BlockRef), FabricError> {
            let len = ns.bytes().len();
            let sb = alloc(self, len + 64, Kind::Definition, &mut staged)?;
            let streams = alloc(self, 64 + ns.component_count() as usize * 32, Kind::Directory, &mut staged)?;
            let pools = alloc(self, 64 + ns.pattern_count() as usize * 32, Kind::Directory, &mut staged)?;
            Ok((sb, streams, pools))
        })();
        let (sb, streams, pools) = match prep {
            Ok(x) => x,
            Err(e) => {
                undo(self, &staged);
                return Err(e);
            }
        };
        unsafe {
            core::ptr::copy_nonoverlapping(ns.bytes().as_ptr(), self.arena.ptr(sb).add(64), ns.bytes().len());
            for nc in 0..ns.component_count() {
                let d = match (kept[nc as usize], plan.components[nc as usize]) {
                    (true, Some(oc)) => self.stream_in(old_root.streams_block, oc),
                    _ => {
                        let cd = ns.component(nc);
                        let row: u32 = (0..cd.field_count as u32).map(|i| ns.component_field(nc, i).size as u32).sum();
                        StreamDesc { field_count: cd.field_count, row_bytes: row, ..Default::default() }
                    }
                };
                wr(self.arena.ptr(streams).add(64 + nc as usize * 32), d);
            }
            for np in 0..ns.pattern_count() as u16 {
                let d = match plan.patterns[np as usize] {
                    Some(op) if np != 0 => self.pool(op),
                    _ => {
                        let pd = ns.pattern(np);
                        let ep = 1u32 << pd.extent_pages_log2;
                        let slot = 8 + ep * PAGE / 8;
                        PoolDesc {
                            head: BlockRef::NONE,
                            tail: BlockRef::NONE,
                            extent_pages_log2: pd.extent_pages_log2 as u32,
                            slot_size: slot,
                            slots_per_block: ((1u32 << POOL_BLOCK_ORDER) - 64) / slot,
                            ..Default::default()
                        }
                    }
                };
                wr(self.arena.ptr(pools).add(64 + np as usize * 32), d);
            }
            let r = &mut *self.arena.root();
            r.schema_block = sb;
            r.schema_len = ns.bytes().len() as u32;
            r.streams_block = streams;
            r.stream_count = ns.component_count();
            r.pools_block = pools;
            r.pattern_count = ns.pattern_count();
        }
        let restore = |f: &mut Fabric, staged: &[BlockRef]| {
            // free the rebuilt streams (new page tables and blocks), then the new directories
            for nc in 0..ns.component_count() {
                if !kept[nc as usize] {
                    let l1 = f.stream(nc).l1;
                    f.free_stream_l1(l1);
                }
            }
            undo(f, staged);
            unsafe {
                let r = &mut *f.arena.root();
                r.schema_block = old_root.schema_block;
                r.schema_len = old_root.schema_len;
                r.streams_block = old_root.streams_block;
                r.stream_count = old_root.stream_count;
                r.pools_block = old_root.pools_block;
                r.pattern_count = old_root.pattern_count;
                r.struct_epoch = old_root.struct_epoch;
            }
        };

        // ---- rebuild the changed components from the old data -------------------------------------
        let mut exts = std::vec::Vec::new(); // (start page, pages, new pattern)
        for op in 1..os.pattern_count() as u16 {
            let Some(np) = pmap[op as usize] else { continue };
            let pool = self.pool(np); // the new pool directory holds the old pool descriptors
            for i in 0..pool.extents {
                let rec: ExtentRec = unsafe { rd(self.extent_slot(&pool, i)) };
                exts.push((rec.start_page, 1u32 << pool.extent_pages_log2, np));
            }
        }
        exts.sort_unstable();
        // converted ids as a bitmap over the id range (a set would dominate the cost)
        let mut converted = std::vec![0u64; ((self.id_page_end() << PAGE_BITS) as usize).div_ceil(64)];
        let mut mark = |id: u32| converted[(id / 64) as usize] |= 1 << (id % 64);
        let rebuild = (|| -> Result<(), FabricError> {
            for nc in 2..ns.component_count() {
                if kept[nc as usize] || ns.is_type_only(nc) {
                    continue;
                }
                let oc = plan.components[nc as usize].filter(|&oc| !os.is_type_only(oc));
                let old_l1 = oc.map_or(BlockRef(0), |oc| self.stream_in(old_root.streams_block, oc).l1);
                for &(start, pages, np) in &exts {
                    let Some(e) = ns.pattern_entry(np, nc) else { continue }; // not in the new pattern
                    let (base, end) = (start << PAGE_BITS, (start + pages) << PAGE_BITS);
                    // which ids get the component: every live id (required) or those that had it
                    let wants =
                        |f: &Fabric, id: u32| f.pattern_of(id) != PATTERN_NONE && (!e.optional() || f.locate_l1(old_l1, id).is_some());
                    let mut id = base;
                    while id < end {
                        if !wants(self, id) {
                            id += 1;
                            continue;
                        }
                        let s0 = id;
                        while id < end && wants(self, id) {
                            id += 1;
                        }
                        self.insert_run(np, nc, s0..id, start, pages)?;
                        if e.optional() {
                            let mut sd = self.stream(nc);
                            sd.struct_epoch += 1;
                            self.set_stream(nc, sd);
                        }
                    }
                    if old_l1.0 == 0 {
                        continue;
                    }
                    // linear to linear with the same repeat: convert page by page, column by column
                    let op = plan.patterns[np as usize].unwrap_or(0);
                    let oe = oc.and_then(|oc| os.pattern_entry(op, oc));
                    let linear = |x: &crate::schema::PatternComp| !x.is_lookup() && !x.is_list();
                    if oe.is_some_and(|oe| linear(&oe) && linear(&e) && oe.repeat() == e.repeat() && oe.counted() == e.counted()) {
                        let oc = oc.unwrap();
                        let rp = e.repeat() as usize;
                        for page in start..start + pages {
                            let (oentry, ne) = (self.page_entry_l1(old_l1, page), self.page_entry(nc, page));
                            if entry_tag(oentry) != TAG_LINEAR || entry_tag(ne) != TAG_LINEAR {
                                continue;
                            }
                            let (ob, nb) = (entry_block(oentry), entry_block(ne));
                            let (os0, ns0) = ((entry_page(oentry) * PAGE) as usize, (entry_page(ne) * PAGE) as usize);
                            let obits = self.bitmap_ptr(ob);
                            let live: u32 = (0..(PAGE / 64) as usize).map(|w| unsafe { *obits.add(os0 / 64 + w) }.count_ones()).sum();
                            if live == 0 {
                                continue;
                            }
                            for k in 0..PAGE {
                                if unsafe { *obits.add((os0 + k as usize) / 64) } >> ((os0 + k as usize) % 64) & 1 == 1 {
                                    mark((page << PAGE_BITS) + k);
                                }
                            }
                            if let (Some(ou), Some(nu)) = (self.used_ptr(ob), self.used_ptr(nb)) {
                                unsafe { core::ptr::copy_nonoverlapping(ou.add(os0), nu.add(ns0), PAGE as usize) };
                            }
                            for (i, fm) in plan.fields[nc as usize].iter().enumerate() {
                                let of = match *fm {
                                    FieldMap::Default => continue,
                                    FieldMap::Copy(of) | FieldMap::Cast(of) => of,
                                };
                                let (ofd, nfd) = (os.component_field(oc, of as u32), ns.component_field(nc, i as u32));
                                let (src, ssz) = self.column_ptr(ob, of);
                                let (dst, dsz) = self.column_ptr(nb, i as u16);
                                let (src, dst) = unsafe { (src.add(os0 * ssz * rp), dst.add(ns0 * dsz * rp)) };
                                let n = PAGE as usize * rp;
                                if let FieldMap::Copy(_) = fm {
                                    unsafe { core::ptr::copy_nonoverlapping(src, dst, n * ssz.min(dsz)) };
                                    continue;
                                }
                                let (Some(ssc), Some(dsc)) = (Scalar::from_u8(ofd.scalar), Scalar::from_u8(nfd.scalar)) else { continue };
                                let (sl, dl, lanes) = (ssc.size(), dsc.size(), (ofd.lanes as usize).min(nfd.lanes as usize));
                                for k in 0..n {
                                    let (sv, dv) = unsafe {
                                        (
                                            core::slice::from_raw_parts(src.add(k * ssz), ssz),
                                            core::slice::from_raw_parts_mut(dst.add(k * dsz), dsz),
                                        )
                                    };
                                    for l in 0..lanes {
                                        write_num(dsc, read_num(ssc, &sv[l * sl..]), &mut dv[l * dl..(l + 1) * dl]);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    // copy the data of every id that had the component
                    for id in base..end {
                        if self.pattern_of(id) == PATTERN_NONE {
                            continue;
                        }
                        let Some((_, _, used)) = self.value_l1(old_l1, 0, id) else { continue };
                        mark(id);
                        if e.is_list() {
                            for _ in 0..used {
                                self.list_push(id, nc)?;
                            }
                        } else if e.counted() {
                            self.set_count(id, nc, used);
                        }
                        for (i, fm) in plan.fields[nc as usize].iter().enumerate() {
                            let of = match *fm {
                                FieldMap::Default => continue,
                                FieldMap::Copy(of) | FieldMap::Cast(of) => of,
                            };
                            let (Some(ofr), Some(nfr)) = (
                                {
                                    let f = os.component_field(oc.unwrap(), of as u32);
                                    Scalar::from_u8(f.scalar).map(|sc| FieldRef {
                                        comp: oc.unwrap(),
                                        index: of,
                                        size: f.size,
                                        scalar: sc,
                                        lanes: f.lanes,
                                    })
                                },
                                self.field_ref(nc, i as u32),
                            ) else {
                                continue;
                            };
                            let Some((sp, sl, _)) = self.value_l1(old_l1, of, id) else { continue };
                            let src = unsafe { core::slice::from_raw_parts(sp, sl) };
                            let (ssz, dsz) = (ofr.size as usize, nfr.size as usize);
                            let Some(dst) = self.get_mut(id, nfr) else { continue };
                            let n = (src.len() / ssz).min(dst.len() / dsz);
                            for k in 0..n {
                                let (sv, dv) = (&src[k * ssz..(k + 1) * ssz], &mut dst[k * dsz..(k + 1) * dsz]);
                                if let FieldMap::Copy(_) = fm {
                                    let m = ssz.min(dsz);
                                    dv[..m].copy_from_slice(&sv[..m]);
                                    continue;
                                }
                                let (sl, dl) = (ofr.scalar.size(), nfr.scalar.size());
                                for l in 0..(ofr.lanes as usize).min(nfr.lanes as usize) {
                                    write_num(nfr.scalar, read_num(ofr.scalar, &sv[l * sl..]), &mut dv[l * dl..(l + 1) * dl]);
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = rebuild {
            restore(self, &staged);
            return Err(e);
        }

        // ---- commit (cannot fail) ------------------------------------------------------------------
        let mut stats = MigrationStats { instances_converted: converted.iter().map(|w| w.count_ones()).sum(), ..Default::default() };
        // pattern ids in the core stream
        if pmap.iter().enumerate().any(|(op, np)| np.is_some_and(|np| np as usize != op)) {
            let mut blocks = std::vec::Vec::new();
            self.for_each_block(CORE_PATTERN, |v| blocks.push((v.block, v.capacity)));
            for (b, cap) in blocks {
                let col = self.column_ptr(b, 0).0 as *mut u16;
                for k in 0..cap as usize {
                    let v = unsafe { *col.add(k) };
                    if v != PATTERN_NONE {
                        unsafe { *col.add(k) = pmap.get(v as usize).copied().flatten().unwrap_or(PATTERN_NONE) };
                    }
                }
            }
        }
        // kept streams: re-stamp their blocks with the new component id
        let epoch = ns.hdr.epoch;
        for nc in 0..ns.component_count() {
            if !kept[nc as usize] {
                continue;
            }
            let mut blocks = std::vec::Vec::new();
            self.for_each_block(nc, |v| blocks.push(v.block));
            for b in blocks {
                stats.blocks_copied += 1;
                stats.bytes_copied += 1u64 << self.hdr(b).order;
                let h = self.hdr_mut(b);
                h.stream_id = nc;
                h.schema_epoch = epoch;
            }
        }
        for nc in 0..ns.component_count() {
            if kept[nc as usize] && ns.is_asset(nc) {
                let ix = self.asset_ix(nc);
                let (b, n) = self.restamp_asset_store(ix, nc, epoch);
                stats.blocks_copied += b as u32;
                stats.bytes_copied += n;
            }
        }
        // asset stores of removed asset types, or whose layout changed
        for oc in 0..os.component_count() {
            let keep = (0..ns.component_count()).any(|nc| kept[nc as usize] && plan.components[nc as usize] == Some(oc));
            if os.is_asset(oc) && !keep {
                let ix = BlockRef(self.stream_in(old_root.streams_block, oc)._pad2[0]);
                self.free_asset_store(ix);
            }
        }
        // old streams that were rebuilt or removed
        for oc in 0..os.component_count() {
            let keep = (0..ns.component_count()).any(|nc| kept[nc as usize] && plan.components[nc as usize] == Some(oc));
            if !keep {
                let l1 = self.stream_in(old_root.streams_block, oc).l1;
                self.free_stream_l1(l1);
            }
        }
        // pools of removed patterns (no live instances)
        let old_pools = old_root.pools_block;
        for op in 1..os.pattern_count() as u16 {
            if pmap[op as usize].is_none() {
                let pool: PoolDesc = unsafe { rd(self.arena.ptr(old_pools).add(64 + op as usize * 32)) };
                let mut b = pool.head;
                while b.is_some() {
                    let next = self.hdr(b).next;
                    self.arena.free(b);
                    b = next;
                }
            }
        }
        self.arena.free(old_root.schema_block);
        self.arena.free(old_root.streams_block);
        self.arena.free(old_root.pools_block);
        unsafe { (*self.arena.root()).struct_epoch = old_root.struct_epoch.wrapping_add(1) };
        // a full invariant check scans the whole world, which in-place reload exists to avoid:
        // debug builds only (tests validate explicitly)
        #[cfg(debug_assertions)]
        self.validate()?;
        Ok(stats)
    }
}
