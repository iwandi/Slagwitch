//! A parallel frame (plan, pool, sync point) makes no heap allocations after warm-up.
mod common;
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn frames_do_not_allocate_after_warm_up() {
    let (f, m) = common::build("noalloc_frame");
    let mut ex = Executor::load(m).unwrap();
    let drag = ex.job_id("drag").unwrap();
    ex.set_uniform(drag, "k", 0.2f32).unwrap();
    let opts = SolveOptions { phases: vec!["simulate".into()], ..Default::default() };
    let mut rt = Runtime::new(f, ex, &opts, RuntimeConfig { threads: 8, reserve: 0, pin: false }).unwrap();
    let ids = common::spawn(rt.fabric_mut(), "crowd", 50_000);
    common::init_motion(rt.fabric_mut(), &ids);
    for _ in 0..3 {
        rt.run_frame(0.01).unwrap(); // warm-up
    }
    let before = ALLOCS.load(Ordering::Relaxed);
    let mut batches = 0;
    for _ in 0..100 {
        batches += rt.run_frame(0.01).unwrap().batches;
    }
    let after = ALLOCS.load(Ordering::Relaxed);
    assert!(batches > 0);
    assert_eq!(after - before, 0, "100 parallel frames allocated {} times", after - before);
}
