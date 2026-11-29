//! Arena (one virtual reservation), Root Block and buddy allocator (spec 01 §1, §2.2, §9).
//!
//! Allocator design (M1):
//! - `[0, brk)` has been carved into blocks; everything above `brk` is untouched reservation.
//! - Free blocks sit on per-order **intrusive doubly-linked lists** (links in their own header).
//!   A free block's first page stays committed so its header is readable for merging.
//! - Free-list heads, counts and `brk` live in the Root Block (no separate allocator blocks needed).
//! - Bump allocation from `brk` aligns up to the requested order and turns the alignment gap
//!   into correctly aligned free blocks, so buddy arithmetic holds everywhere.
use crate::block::{BlockHeader, BlockRef, Kind};
use crate::os;

pub const ROOT_MAGIC: u64 = u64::from_le_bytes(*b"SEFABRIC");
pub const FABRIC_VERSION: u32 = 1;
pub const MAX_ORDERS: usize = 48;

/// Root data, stored at offset 64 of block 0 (right after the root block's header).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Root {
    pub magic: u64,
    pub version: u32,
    pub min_order: u8,
    pub max_order: u8,
    pub page_bits: u8,
    pub _pad0: u8,
    pub reserve_bytes: u64,
    pub brk_bytes: u64,
    pub free_heads: [BlockRef; MAX_ORDERS],
    pub free_counts: [u32; MAX_ORDERS],
    pub allocated_blocks: u32,
    pub schema_block: BlockRef,
    pub schema_len: u32,
    pub streams_block: BlockRef,
    pub stream_count: u32,
    pub pools_block: BlockRef,
    pub pattern_count: u32,
    pub next_id_page: u32,
    pub struct_epoch: u32,
    pub _pad1: u32,
    pub frame: u64,
}

const _: () = assert!(64 + size_of::<Root>() <= 4096);

/// Fabric creation parameters (`engine.ron` → `fabric`, spec 05 §3).
#[derive(Clone, Copy, Debug)]
pub struct ArenaConfig {
    pub reserve_bytes: u64,
    pub min_order: u8,
    pub max_order: u8,
}

impl Default for ArenaConfig {
    fn default() -> Self {
        ArenaConfig { reserve_bytes: 16 << 30, min_order: 12, max_order: 22 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaError {
    BadConfig,
    ReserveFailed,
    CommitFailed,
    OutOfArena,
}

pub struct Arena {
    base: *mut u8,
    raw: *mut u8,
    raw_size: usize,
    min_order: u8,
    max_order: u8,
}

// The arena is plain memory owned by one Fabric; moving it between threads is fine.
unsafe impl Send for Arena {}

impl Arena {
    pub fn create(cfg: ArenaConfig) -> Result<Arena, ArenaError> {
        if cfg.min_order < 12 || cfg.max_order < cfg.min_order || cfg.max_order as usize >= MAX_ORDERS {
            return Err(ArenaError::BadConfig);
        }
        let max_size = 1usize << cfg.max_order;
        let reserve = (cfg.reserve_bytes as usize).next_multiple_of(max_size);
        let (base, raw, raw_size) = os::reserve(reserve, max_size).ok_or(ArenaError::ReserveFailed)?;
        let a = Arena { base, raw, raw_size, min_order: cfg.min_order, max_order: cfg.max_order };
        let min_size = 1usize << cfg.min_order;
        if !os::commit(base, min_size) {
            return Err(ArenaError::CommitFailed);
        }
        unsafe {
            *a.hdr(BlockRef(0)) = BlockHeader::new(Kind::Root, cfg.min_order);
            *a.root() = Root {
                magic: ROOT_MAGIC,
                version: FABRIC_VERSION,
                min_order: cfg.min_order,
                max_order: cfg.max_order,
                page_bits: crate::PAGE_BITS as u8,
                _pad0: 0,
                reserve_bytes: reserve as u64,
                brk_bytes: min_size as u64,
                free_heads: [BlockRef::NONE; MAX_ORDERS],
                free_counts: [0; MAX_ORDERS],
                allocated_blocks: 1,
                schema_block: BlockRef::NONE,
                schema_len: 0,
                streams_block: BlockRef::NONE,
                stream_count: 0,
                pools_block: BlockRef::NONE,
                pattern_count: 0,
                next_id_page: 0,
                struct_epoch: 0,
                _pad1: 0,
                frame: 0,
            };
        }
        Ok(a)
    }

    /// Maps an existing image (snapshot restore): reserves, commits `[0, image.len())`, copies.
    pub fn from_image(image: &[u8]) -> Result<Arena, ArenaError> {
        if image.len() < 4096 {
            return Err(ArenaError::BadConfig);
        }
        let root: Root = unsafe { core::ptr::read_unaligned(image.as_ptr().add(64) as *const Root) };
        if root.magic != ROOT_MAGIC || root.version != FABRIC_VERSION || root.brk_bytes as usize != image.len() {
            return Err(ArenaError::BadConfig);
        }
        let max_size = 1usize << root.max_order;
        let (base, raw, raw_size) = os::reserve(root.reserve_bytes as usize, max_size).ok_or(ArenaError::ReserveFailed)?;
        if !os::commit(base, image.len()) {
            os::release(raw, raw_size);
            return Err(ArenaError::CommitFailed);
        }
        unsafe { core::ptr::copy_nonoverlapping(image.as_ptr(), base, image.len()) };
        Ok(Arena { base, raw, raw_size, min_order: root.min_order, max_order: root.max_order })
    }

    // ---- addressing -----------------------------------------------------------------------
    #[inline]
    pub fn min_order(&self) -> u8 {
        self.min_order
    }
    #[inline]
    pub fn max_order(&self) -> u8 {
        self.max_order
    }
    #[inline]
    pub fn base(&self) -> *mut u8 {
        self.base
    }
    #[inline]
    pub fn offset(&self, r: BlockRef) -> usize {
        (r.0 as usize) << self.min_order
    }
    #[inline]
    pub fn ptr(&self, r: BlockRef) -> *mut u8 {
        debug_assert!(r.is_some());
        unsafe { self.base.add(self.offset(r)) }
    }
    #[inline]
    pub fn hdr(&self, r: BlockRef) -> *mut BlockHeader {
        self.ptr(r) as *mut BlockHeader
    }
    #[inline]
    pub fn root(&self) -> *mut Root {
        unsafe { self.base.add(64) as *mut Root }
    }
    #[inline]
    pub fn brk(&self) -> usize {
        unsafe { (*self.root()).brk_bytes as usize }
    }
    /// Streams the snapshot image of `[0, brk)` block by block. Free blocks contribute their
    /// header page followed by zeros: their tails may be uncommitted (carve gaps, decommit).
    pub fn write_image(&self, mut out: impl FnMut(&[u8])) {
        static ZEROS: [u8; 4096] = [0; 4096];
        let min = self.min_order;
        let brk = self.brk();
        let mut pos = 0usize;
        while pos < brk {
            let h = unsafe { *self.hdr(BlockRef((pos >> min) as u32)) };
            let size = 1usize << h.order;
            let head = if h.kind() == Some(Kind::Free) { 1usize << min } else { size };
            out(unsafe { core::slice::from_raw_parts(self.base.add(pos), head) });
            let mut rest = size - head;
            while rest > 0 {
                let n = rest.min(ZEROS.len());
                out(&ZEROS[..n]);
                rest -= n;
            }
            pos += size;
        }
    }

    /// Calls `f(offset, len)` for the committed, readable byte ranges of `[0, brk)` in order:
    /// runs of allocated blocks merged, and the header page of each free block (its tail may be
    /// uncommitted). Used to copy the arena verbatim (GPU mirror, spec 07 §4.1).
    pub fn for_each_readable(&self, mut f: impl FnMut(usize, usize)) {
        let min = self.min_order;
        let brk = self.brk();
        let (mut pos, mut run) = (0usize, (0usize, 0usize));
        while pos < brk {
            let h = unsafe { *self.hdr(BlockRef((pos >> min) as u32)) };
            let size = 1usize << h.order;
            let head = if h.kind() == Some(Kind::Free) { 1usize << min } else { size };
            if run.0 + run.1 == pos {
                run.1 += head;
            } else {
                if run.1 > 0 {
                    f(run.0, run.1);
                }
                run = (pos, head);
            }
            if head < size {
                f(run.0, run.1);
                run = (pos + size, 0);
            }
            pos += size;
        }
        if run.1 > 0 {
            f(run.0, run.1);
        }
    }

    // ---- free lists ---------------------------------------------------------------------------
    unsafe fn push_free(&mut self, r: BlockRef, order: u8) {
        unsafe {
            let root = &mut *self.root();
            let head = root.free_heads[order as usize];
            let mut h = BlockHeader::new(Kind::Free, order);
            h.next = head;
            *self.hdr(r) = h;
            if head.is_some() {
                (*self.hdr(head)).prev = r;
            }
            root.free_heads[order as usize] = r;
            root.free_counts[order as usize] += 1;
        }
    }

    unsafe fn unlink_free(&mut self, r: BlockRef) {
        unsafe {
            let h = *self.hdr(r);
            let root = &mut *self.root();
            if h.prev.is_some() {
                (*self.hdr(h.prev)).next = h.next;
            } else {
                root.free_heads[h.order as usize] = h.next;
            }
            if h.next.is_some() {
                (*self.hdr(h.next)).prev = h.prev;
            }
            root.free_counts[h.order as usize] -= 1;
        }
    }

    /// Carves a block of `order` from `brk`; alignment gaps become free blocks.
    unsafe fn carve(&mut self, order: u8) -> Result<BlockRef, ArenaError> {
        unsafe {
            let size = 1usize << order;
            let brk = self.brk();
            let aligned = brk.next_multiple_of(size);
            let reserve = (*self.root()).reserve_bytes as usize;
            if aligned + size > reserve {
                return Err(ArenaError::OutOfArena);
            }
            let min_size = 1usize << self.min_order;
            let mut cur = brk;
            while cur < aligned {
                // largest order aligned at `cur` that fits below `aligned`
                let mut o = self.max_order;
                while o > self.min_order && (!cur.is_multiple_of(1usize << o) || cur + (1usize << o) > aligned) {
                    o -= 1;
                }
                if !os::commit(self.base.add(cur), min_size) {
                    return Err(ArenaError::CommitFailed);
                }
                (*self.root()).brk_bytes = (cur + (1usize << o)) as u64;
                self.push_free(BlockRef((cur >> self.min_order) as u32), o);
                cur += 1usize << o;
            }
            if !os::commit(self.base.add(aligned), size) {
                return Err(ArenaError::CommitFailed);
            }
            (*self.root()).brk_bytes = (aligned + size) as u64;
            Ok(BlockRef((aligned >> self.min_order) as u32))
        }
    }

    /// Allocates a block of `2^order` bytes and writes a fresh header of `kind`.
    /// Payload content is undefined (reused blocks keep old bytes); see `alloc_zeroed`.
    pub fn alloc(&mut self, order: u8, kind: Kind) -> Result<BlockRef, ArenaError> {
        if order < self.min_order || order > self.max_order || kind == Kind::Free {
            return Err(ArenaError::BadConfig);
        }
        unsafe {
            let root = &*self.root();
            let found = (order..=self.max_order).find(|&o| root.free_heads[o as usize].is_some());
            let r = match found {
                Some(mut o) => {
                    let r = root.free_heads[o as usize];
                    self.unlink_free(r);
                    // A free block's tail may have been decommitted: commit before handing out.
                    if !os::commit(self.ptr(r), 1usize << o) {
                        return Err(ArenaError::CommitFailed);
                    }
                    // Split down to the requested order, freeing upper halves.
                    while o > order {
                        o -= 1;
                        let upper = BlockRef(r.0 + (1u32 << (o - self.min_order)));
                        self.push_free(upper, o);
                    }
                    r
                }
                None => self.carve(order)?,
            };
            *self.hdr(r) = BlockHeader::new(kind, order);
            (*self.root()).allocated_blocks += 1;
            Ok(r)
        }
    }

    /// `alloc`, with the payload (everything after the header) zeroed.
    pub fn alloc_zeroed(&mut self, order: u8, kind: Kind) -> Result<BlockRef, ArenaError> {
        let r = self.alloc(order, kind)?;
        unsafe { core::ptr::write_bytes(self.ptr(r).add(64), 0, (1usize << order) - 64) };
        Ok(r)
    }

    /// Frees a block and merges it with free buddies up to `max_order`.
    pub fn free(&mut self, r: BlockRef) {
        unsafe {
            let h = *self.hdr(r);
            debug_assert!(h.magic_ok() && h.kind() != Some(Kind::Free) && h.kind() != Some(Kind::Root), "bad free");
            let (mut r, mut order) = (r, h.order);
            let brk = self.brk();
            while order < self.max_order {
                let buddy = BlockRef(r.0 ^ (1u32 << (order - self.min_order)));
                if self.offset(buddy) + (1usize << order) > brk {
                    break;
                }
                let bh = *self.hdr(buddy);
                if bh.kind() != Some(Kind::Free) || bh.order != order {
                    break;
                }
                self.unlink_free(buddy);
                r = BlockRef(r.0.min(buddy.0));
                order += 1;
            }
            self.push_free(r, order);
            (*self.root()).allocated_blocks -= 1;
        }
    }
}

/// Result of `Arena::check`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArenaCheck {
    pub allocated: u32,
    pub free: u32,
    pub free_bytes: u64,
    pub data_blocks: u32,
}

impl Arena {
    /// Invariants 1 and 2 (spec 01 §10): walks `[0, brk)` block by block — every block is
    /// `2^order`, self-aligned, inside the arena, with a valid header and in-arena links — and
    /// checks the free lists against the walk.
    pub fn check(&self) -> Result<ArenaCheck, &'static str> {
        let min = self.min_order;
        let brk = self.brk();
        let root = unsafe { &*self.root() };
        let mut out = ArenaCheck::default();
        let mut free_by_order = [0u32; MAX_ORDERS];
        let mut pos = 0usize;
        while pos < brk {
            let h = unsafe { *self.hdr(BlockRef((pos >> min) as u32)) };
            let kind = h.kind().ok_or("bad block magic/kind")?;
            if h.order < min || h.order > self.max_order {
                return Err("block order out of range");
            }
            let size = 1usize << h.order;
            if !pos.is_multiple_of(size) || pos + size > brk {
                return Err("block not self-aligned or past brk");
            }
            for r in [h.next, h.prev] {
                if r.is_some() && ((r.0 as usize) << min) >= brk {
                    return Err("block link outside arena");
                }
            }
            if kind == Kind::Free {
                free_by_order[h.order as usize] += 1;
                out.free += 1;
                out.free_bytes += size as u64;
            } else {
                out.allocated += 1;
                if kind == Kind::Data {
                    out.data_blocks += 1;
                }
            }
            pos += size;
        }
        if out.allocated != root.allocated_blocks {
            return Err("allocated block count mismatch");
        }
        for o in min..=self.max_order {
            let (mut n, mut prev, mut r) = (0, BlockRef::NONE, root.free_heads[o as usize]);
            while r.is_some() {
                let h = unsafe { &*self.hdr(r) };
                if h.kind() != Some(Kind::Free) || h.order != o || h.prev != prev {
                    return Err("free list corrupt");
                }
                n += 1;
                prev = r;
                r = h.next;
            }
            if n != root.free_counts[o as usize] || n != free_by_order[o as usize] {
                return Err("free list count mismatch");
            }
        }
        Ok(out)
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        os::release(self.raw, self.raw_size);
    }
}
