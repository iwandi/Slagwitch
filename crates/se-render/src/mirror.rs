//! The GPU fabric mirror, CPU side (spec 07 §4, M8a). The mirror is a dense copy of the arena at
//! **identical offsets**, so page tables and block headers are valid on the GPU unchanged and the
//! generated Slang loaders run as-is. Two copies (even/odd frames, §4.4) each remember what they
//! hold; a sync brings one copy up to date:
//!
//! - **full**: the whole used arena, after a structural change of a mirrored stream (spawn,
//!   despawn, add/remove: new blocks, page tables, members), a host write (`Runtime::fabric_mut`,
//!   swaps), a blob change of a watched asset type (`watch_assets`) or arena growth;
//! - **changed pages**: otherwise only the id pages of mirrored columns whose change stamp is
//!   newer than the copy's last sync, merged into byte runs (G3: copy changes, not frames).
//!
//! Only `gpu: Mirror` components are kept current between full syncs; everything else in the
//! copy is as of the last full sync.
use se_exec::Executor;
use se_fabric::{Fabric, PAGE, PageLoc};

/// What one sync copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UploadStats {
    pub full: bool,
    pub bytes: usize,
    pub runs: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct CopyState {
    valid: bool,
    tick: u32,
    struct_epoch: u32,
    host_epoch: u64,
    brk: usize,
}

struct Col {
    comp: u32,
    field: u16,
    ci: usize,
}

pub struct Mirror {
    comps: Vec<u32>,
    /// Asset types whose blob changes (`Runtime::update_asset`) sync the copies fully.
    assets: Vec<u32>,
    cols: Vec<Col>,
    copies: Vec<CopyState>,
    pages: Vec<u32>,
    runs: Vec<(usize, usize)>,
}

impl Mirror {
    /// Mirrors every field of `comps`, in `copies` GPU copies.
    pub fn new(f: &Fabric, comps: &[u32], copies: usize) -> Mirror {
        let s = f.schema();
        let cols =
            comps.iter().flat_map(|&c| (0..s.component(c).field_count).map(move |field| Col { comp: c, field, ci: usize::MAX })).collect();
        Mirror {
            comps: comps.to_vec(),
            assets: Vec::new(),
            cols,
            copies: vec![CopyState::default(); copies],
            pages: Vec::new(),
            runs: Vec::new(),
        }
    }

    /// Also syncs fully when a blob of one of the asset types `assets` changes without a host
    /// write (`Runtime::update_asset`, spec 11 §3.2): the GPU reads it the next frame.
    pub fn watch_assets(&mut self, assets: &[u32]) {
        self.assets = assets.to_vec();
    }

    /// Forgets what every copy holds (next syncs are full).
    pub fn invalidate(&mut self) {
        for c in &mut self.copies {
            c.valid = false;
        }
    }

    /// Forgets what copy `copy` holds (its memory was replaced).
    pub fn invalidate_copy(&mut self, copy: usize) {
        self.copies[copy].valid = false;
    }

    /// Bytes the GPU copy needs right now.
    pub fn required_bytes(f: &Fabric) -> usize {
        f.lookup_view().map(|v| v.word_count * 4).unwrap_or(usize::MAX)
    }

    /// Brings copy `copy` (the bytes at `dst`, `cap` long) up to date with the fabric.
    ///
    /// # Safety
    /// `dst` must be valid for writes of `cap` bytes, `cap >= required_bytes(f)`, and the GPU must
    /// not read this copy until the sync returns.
    pub unsafe fn sync(&mut self, copy: usize, f: &Fabric, ex: &mut Executor, host_epoch: u64, dst: *mut u8, cap: usize) -> UploadStats {
        let view = f.lookup_view().expect("arena above 16 GiB cannot be mirrored");
        let brk = view.word_count * 4;
        assert!(cap >= brk, "mirror copy too small");
        // the executor may have been swapped: re-register the watches (idempotent)
        for c in &mut self.cols {
            c.ci = ex.watch(c.comp, c.field);
        }
        let st = self.copies[copy];
        let base = view.words as *const u8;
        let tick = ex.tick();
        // structure of the mirrored streams only (spec 08 §4.4): contacts and other churn elsewhere
        // in the fabric do not force full syncs. Epochs only grow, so their sum changes with any.
        let epoch = self.comps.iter().chain(&self.assets).fold(0u32, |a, &c| a.wrapping_add(f.stream_epoch(c)));
        let full = !st.valid || st.struct_epoch != epoch || st.host_epoch != host_epoch || st.brk != brk;
        let mut stats = UploadStats { full, ..Default::default() };
        if full {
            // allocated blocks verbatim; free blocks' tails may be uncommitted (and are unused)
            f.arena().for_each_readable(|off, len| {
                unsafe { copy_par(base.add(off), dst.add(off), len) };
                stats.bytes += len;
                stats.runs += 1;
            });
        } else {
            self.runs.clear();
            let page_end = f.id_page_end();
            for c in &self.cols {
                self.pages.clear();
                ex.changed_pages(c.ci, st.tick, page_end, &mut self.pages);
                for &page in &self.pages {
                    let run = match f.page_loc(c.comp, page) {
                        Some(PageLoc::Linear { block, slot }) => {
                            let (p, size) = f.column_raw(block, c.field);
                            let rep = f.block_repeat(block) as usize;
                            let off = p as usize - base as usize + slot as usize * rep * size;
                            (off, off + PAGE as usize * rep * size)
                        }
                        Some(PageLoc::Lookup { block }) => {
                            let (p, size) = f.column_raw(block, c.field);
                            let off = p as usize - base as usize;
                            (off, off + f.block_capacity(block) as usize * size)
                        }
                        None => continue,
                    };
                    self.runs.push(run);
                }
            }
            self.runs.sort_unstable();
            let mut i = 0;
            while i < self.runs.len() {
                let (start, mut end) = self.runs[i];
                i += 1;
                while i < self.runs.len() && self.runs[i].0 <= end {
                    end = end.max(self.runs[i].1);
                    i += 1;
                }
                let end = end.min(brk);
                unsafe { std::ptr::copy_nonoverlapping(base.add(start), dst.add(start), end - start) };
                stats.bytes += end - start;
                stats.runs += 1;
            }
        }
        self.copies[copy] = CopyState { valid: true, tick, struct_epoch: epoch, host_epoch, brk };
        stats
    }
}

struct SendPtr(*mut u8);
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}

/// memcpy of `n` bytes, on several threads when large (write-combined GPU memory is bound by
/// the bus, a few streams saturate it).
unsafe fn copy_par(src: *const u8, dst: *mut u8, n: usize) {
    const CHUNK: usize = 8 << 20;
    if n < 2 * CHUNK {
        unsafe { std::ptr::copy_nonoverlapping(src, dst, n) };
        return;
    }
    let t = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1).clamp(1, 4);
    let (s, d) = (SendPtr(src as *mut u8), SendPtr(dst));
    let per = n.div_ceil(t).next_multiple_of(64);
    std::thread::scope(|sc| {
        for k in 0..t {
            let (s, d) = (&s, &d);
            sc.spawn(move || {
                let a = (k * per).min(n);
                let b = ((k + 1) * per).min(n);
                unsafe { std::ptr::copy_nonoverlapping(s.0.add(a), d.0.add(a), b - a) };
            });
        }
    });
}

/// Rust twin of `fab_locate` (fabric.slang): block start word and slot of `id` in the stream
/// with L1 block `l1`, read from mirror words. Used by tests to check that page tables in a
/// copy resolve like the GPU will resolve them.
pub fn locate(w: &[u32], shift: u32, l1: u32, id: u32) -> Option<(u32, u32)> {
    if l1 == 0 {
        return None;
    }
    let page = id >> 8;
    let l2 = *w.get(((l1 << shift) + 16 + (page >> 12)) as usize)?;
    if l2 == 0 {
        return None;
    }
    let e = ((l2 << shift) + 16 + (page & 0xFFF) * 2) as usize;
    let (blk, tag) = (w[e], w[e + 1] & 0xFF);
    if tag == 0 {
        return None;
    }
    let bw = blk << shift;
    if tag == 1 {
        let slot = id - w[bw as usize + 6];
        let bits = w[(bw + (w[bw as usize + 12] >> 2) + (slot >> 5)) as usize];
        return ((bits >> (slot & 31)) & 1 != 0).then_some((bw, slot));
    }
    let keys = (bw + (w[bw as usize + 12] >> 2)) as usize;
    let n = w[bw as usize + 8] as usize;
    let k = w[keys..keys + n].partition_point(|&x| x < id);
    (k < n && w[keys + k] == id).then_some((bw, k as u32))
}

/// Byte offset (into the mirror) of field `field`'s element `slot` in the block at word `bw`.
pub fn field_offset(w: &[u32], bw: u32, field: u16, slot: u32, size: usize) -> usize {
    let col = w[(bw + 16 + 4 * field as u32 + 1) as usize] as usize;
    bw as usize * 4 + col + slot as usize * size
}
