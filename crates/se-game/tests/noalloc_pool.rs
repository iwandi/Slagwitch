//! G5 (spec 10 §6.2): frames whose jobs spawn into and release back to a pool make no heap
//! allocations once the pool has reached its working size.
mod common;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Counting;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static TRACE: AtomicBool = AtomicBool::new(false);
thread_local!(static IN_TRACE: Cell<bool> = const { Cell::new(false) });

fn count() {
    ALLOCS.fetch_add(1, Ordering::Relaxed);
    if TRACE.load(Ordering::Relaxed) && !IN_TRACE.with(|t| t.replace(true)) {
        eprintln!("allocation:\n{}", std::backtrace::Backtrace::force_capture());
        IN_TRACE.with(|t| t.set(false));
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn pooled_churn_does_not_allocate() {
    let (mut rt, _game) = common::setup("noalloc_pool", &common::arena(), 4);
    common::set_emit(&mut rt, true);
    for _ in 0..40 {
        rt.run_frame(0.01).unwrap();
    }
    TRACE.store(std::env::var_os("SE_ALLOC_TRACE").is_some(), Ordering::Relaxed);
    let before = ALLOCS.load(Ordering::Relaxed);
    let (mut spawned, mut despawned, mut grown) = (0, 0, 0);
    for _ in 0..100 {
        let st = rt.run_frame(0.01).unwrap();
        spawned += st.spawned;
        despawned += st.despawned;
        grown += st.pool_grown;
    }
    let after = ALLOCS.load(Ordering::Relaxed);
    TRACE.store(false, Ordering::Relaxed);
    assert_eq!((spawned, despawned, grown), (100 * 100, 100 * 100, 0));
    assert_eq!(after - before, 0, "100 frames with {spawned} pooled spawns allocated {} times", after - before);
}
