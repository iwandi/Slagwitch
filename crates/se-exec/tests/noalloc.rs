//! Dispatch makes no heap allocations after warm-up (spec 04 §4.3, 03 §3).
mod common;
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
fn dispatch_does_not_allocate_after_warm_up() {
    let (mut f, mut ex) = common::setup("noalloc");
    let units = common::spawn(&mut f, "unit", 30_000);
    common::spawn(&mut f, "statue", 1_000);
    common::init_motion(&mut f, &units);
    for &id in units.iter().step_by(5) {
        f.despawn(f.handle(id)).unwrap(); // Masked batches too
    }
    let jobs = [ex.job_id("drag").unwrap(), ex.job_id("integrate").unwrap(), ex.job_id("age").unwrap()];
    ex.set_uniform(jobs[0], "k", 0.1f32).unwrap();
    ex.set_uniform(jobs[1], "frame.dt", 0.01f32).unwrap();
    for &j in &jobs {
        ex.run(j, &mut f); // warm-up: scratch vectors reach their size
    }
    let before = ALLOCS.load(Ordering::Relaxed);
    let mut batches = 0;
    for _ in 0..50 {
        for &j in &jobs {
            let st = ex.run(j, &mut f);
            batches += st.direct_batches + st.masked_batches;
        }
    }
    let after = ALLOCS.load(Ordering::Relaxed);
    assert!(batches > 0);
    assert_eq!(after - before, 0, "dispatch allocated {} times", after - before);
}
