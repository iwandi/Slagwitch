//! G0: frames whose jobs spawn and despawn every frame make no heap allocations after warm-up
//! (spec 04 §4.3, 10 §6.1).
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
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
fn spawning_frames_do_not_allocate_after_warm_up() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/churn");
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-exec").join("noalloc_churn");
    let opts = BuildOptions { out_dir: out, job_files: vec![data.join("jobs/churn.slang")], cpu_features: host_cpu_features() };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let p = f.schema().find_pattern("emitter").unwrap();
    f.spawn(p, 300, |_| {}).unwrap();
    let mut ex = Executor::load(m).unwrap();
    let emit = ex.job_id("emit").unwrap();
    ex.set_uniform(emit, "life", 0.25f32).unwrap();
    let solve = SolveOptions { phases: vec!["emit".into(), "age".into()], ..Default::default() };
    let mut rt = Runtime::new(f, ex, &solve, RuntimeConfig { threads: 8, reserve: 0, pin: false }).unwrap();
    // warm-up: 25 frames of 0.01 s fill the sparks' lifetime, then the live count is steady
    for _ in 0..60 {
        rt.run_frame(0.01).unwrap();
    }
    let spark = rt.fabric().schema().find_pattern("spark").unwrap();
    let live = rt.fabric().pattern_live(spark);
    TRACE.store(std::env::var_os("SE_ALLOC_TRACE").is_some(), Ordering::Relaxed);
    let before = ALLOCS.load(Ordering::Relaxed);
    let (mut spawned, mut despawned) = (0, 0);
    for _ in 0..100 {
        let st = rt.run_frame(0.01).unwrap();
        spawned += st.spawned;
        despawned += st.despawned;
    }
    let after = ALLOCS.load(Ordering::Relaxed);
    TRACE.store(false, Ordering::Relaxed);
    assert_eq!(spawned, 100 * 300 * 4);
    assert_eq!(despawned, spawned, "steady state");
    assert_eq!(rt.fabric().pattern_live(spark), live);
    assert_eq!(after - before, 0, "100 frames with {spawned} job spawns allocated {} times", after - before);
}
