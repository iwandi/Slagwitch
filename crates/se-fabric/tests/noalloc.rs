//! Invariant 8 (spec 01 §10, 04 §4.3): steady-state fabric operations make zero heap allocations.
//! This test binary installs a counting global allocator.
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
fn fabric_operations_do_not_allocate() {
    // Load time may allocate (schema builder).
    let mut f = common::fabric();
    let unit = f.schema().find_pattern("unit").unwrap();
    let bullet = f.schema().find_pattern("bullet").unwrap();
    let (pos, hp) = (f.field("Transform.pos").unwrap(), f.field("Health.hp").unwrap());

    let before = ALLOCS.load(Ordering::Relaxed);
    let mut sum = 0u64;
    for round in 0..20u32 {
        let mut first = u32::MAX;
        f.spawn(unit, 3_000, |r| first = first.min(r.start)).unwrap();
        f.spawn(bullet, 1_000, |_| {}).unwrap();
        for id in first..first + 3_000 {
            f.write(id, pos, [id as f32, 1.0f32, 2.0f32]);
            sum += f.read::<f32>(id, hp).unwrap_or(0.0) as u64;
        }
        for id in (first..first + 3_000).step_by(2) {
            let h = f.handle(id);
            f.despawn(h).unwrap();
        }
        let t = f.schema().find_component("Transform").unwrap();
        f.for_each_block(t, |b| sum += b.live as u64);
        if round % 5 == 0 {
            f.validate().unwrap();
        }
    }
    let after = ALLOCS.load(Ordering::Relaxed);
    assert!(sum > 0);
    assert_eq!(after - before, 0, "fabric operations allocated {} times on the Rust heap", after - before);
}
