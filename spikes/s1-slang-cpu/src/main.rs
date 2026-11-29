//! Spike S1 — Slang CPU kernels called from Rust over fabric-style memory.
//!
//! Verifies (see docs/spec/02-execution.md §2.2):
//!  1. `StructuredBuffer<T>` / `RWStructuredBuffer<T>` on CPU = `{ T* data; size_t count; }`
//!  2. Entry-point uniform params = C struct in declaration order; globals = separate struct
//!  3. Exports `name`, `name_Group`, `name_Thread` with the documented signatures
//!  4. `SV_DispatchThreadID` = groupID * numthreads + groupThreadID (absolute, from startGroupID)
//!  5. Zero-copy binding: kernels write straight into a VirtualAlloc'ed, pow2-aligned "block"
//!  6. Batch dispatch by pointer rebase (spec model) and by group offset
//!  7. Re-entrancy: many threads call the same entry concurrently on disjoint batches
//!  8. Vector/struct layout: float3 = 12 B (align 4), float4 = 16 B, Transform{float3,float4} = 28 B

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

// ---------------------------------------------------------------------------
// Win32 (declared by hand to keep the spike dependency-free)
// ---------------------------------------------------------------------------
mod win {
    use std::ffi::c_void;
    pub const MEM_COMMIT: u32 = 0x1000;
    pub const MEM_RESERVE: u32 = 0x2000;
    pub const MEM_RELEASE: u32 = 0x8000;
    pub const PAGE_READWRITE: u32 = 0x04;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        pub fn GetLastError() -> u32;
        pub fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, protect: u32) -> *mut c_void;
        pub fn VirtualFree(addr: *mut c_void, size: usize, ty: u32) -> i32;
    }
}

// ---------------------------------------------------------------------------
// Slang CPU ABI — mirrors slang-cpp-types.h / generated C++
// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct U3 {
    x: u32,
    y: u32,
    z: u32,
}
impl U3 {
    const fn x(x: u32) -> Self {
        U3 { x, y: 0, z: 0 }
    }
}

/// Passed to `name` (all groups in range) and `name_Group` (only startGroupID used).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ComputeVaryingInput {
    start_group: U3,
    end_group: U3, // exclusive
}

/// Passed to `name_Thread`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ComputeThreadVaryingInput {
    group_id: U3,
    group_thread_id: U3,
}

/// `StructuredBuffer<T>` / `RWStructuredBuffer<T>` on the CPU target.
#[repr(C)]
#[derive(Clone, Copy)]
struct Buf<T> {
    data: *mut T,
    count: usize,
}
impl<T> Buf<T> {
    fn new(data: *mut T, count: usize) -> Self {
        Buf { data, count }
    }
}

type ComputeFn = unsafe extern "C" fn(*mut ComputeVaryingInput, *mut c_void, *mut c_void);
type ThreadFn = unsafe extern "C" fn(*mut ComputeThreadVaryingInput, *mut c_void, *mut c_void);

// --- parameter blocks, must match generated EntryPointParams_N / GlobalParams_0 ---
type F3 = [f32; 3];

#[repr(C)]
#[derive(Clone, Copy)]
struct Frame {
    dt: f32,
    count: u32,
}
#[repr(C)]
struct IntegrateParams {
    pos: Buf<F3>,
    vel: Buf<F3>,
    frame: Frame,
}
#[repr(C)]
struct Globals {
    g_scale: f32,
}
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct Transform {
    pos: F3,
    rot: [f32; 4],
}
#[repr(C)]
struct AosParams {
    xf: Buf<Transform>,
    count: u32,
}
#[repr(C)]
struct ProbeParams {
    outp: Buf<u32>,
}
#[repr(C)]
struct IdParams {
    outp: Buf<[u32; 4]>,
}

const GROUP: u32 = 64; // [numthreads(64,1,1)] in s1.slang

fn groups_for(n: usize) -> u32 {
    n.div_ceil(GROUP as usize) as u32
}

// ---------------------------------------------------------------------------
// Kernel library
// ---------------------------------------------------------------------------
struct Kernels {
    integrate: ComputeFn,
    integrate_group: ComputeFn,
    integrate_thread: ThreadFn,
    aos_touch: ComputeFn,
    layout_probe: ComputeFn,
    id_probe: ComputeFn,
}

unsafe fn sym<T: Copy>(lib: *mut c_void, name: &str) -> T {
    let cname = format!("{name}\0");
    let p = unsafe { win::GetProcAddress(lib, cname.as_ptr()) };
    assert!(!p.is_null(), "missing export `{name}`");
    assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    unsafe { std::mem::transmute_copy(&p) }
}

impl Kernels {
    fn load(path: &str) -> Kernels {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let lib = unsafe { win::LoadLibraryW(wide.as_ptr()) };
        if lib.is_null() {
            panic!("LoadLibraryW({path}) failed: {}", unsafe { win::GetLastError() });
        }
        unsafe {
            Kernels {
                integrate: sym(lib, "integrate"),
                integrate_group: sym(lib, "integrate_Group"),
                integrate_thread: sym(lib, "integrate_Thread"),
                aos_touch: sym(lib, "aos_touch"),
                layout_probe: sym(lib, "layout_probe"),
                id_probe: sym(lib, "id_probe"),
            }
        }
    }
}

/// Call a full-range entry (`name`) over groups [g0, g1).
unsafe fn dispatch<P, G>(f: ComputeFn, g0: u32, g1: u32, params: &mut P, globals: &mut G) {
    let mut vi = ComputeVaryingInput { start_group: U3::x(g0), end_group: U3 { x: g1, y: 1, z: 1 } };
    unsafe { f(&mut vi, params as *mut P as *mut c_void, globals as *mut G as *mut c_void) }
}

// ---------------------------------------------------------------------------
// Minimal fabric stand-in: pow2-aligned blocks with a 64-byte header
// ---------------------------------------------------------------------------
const BLOCK_ORDER: u32 = 24; // 16 MiB
const BLOCK_SIZE: usize = 1 << BLOCK_ORDER;
const HEADER: usize = 64;

struct Arena {
    raw: *mut c_void,
    base: *mut u8, // aligned to BLOCK_SIZE
    blocks: usize,
}

impl Arena {
    fn new(blocks: usize) -> Arena {
        let size = blocks * BLOCK_SIZE;
        unsafe {
            // Reserve size + one block so we can align up to the block size, then commit.
            let raw = win::VirtualAlloc(ptr::null_mut(), size + BLOCK_SIZE, win::MEM_RESERVE, win::PAGE_READWRITE);
            assert!(!raw.is_null(), "reserve failed");
            let base = ((raw as usize + BLOCK_SIZE - 1) & !(BLOCK_SIZE - 1)) as *mut u8;
            let c = win::VirtualAlloc(base as *mut c_void, size, win::MEM_COMMIT, win::PAGE_READWRITE);
            assert!(!c.is_null(), "commit failed");
            Arena { raw, base, blocks }
        }
    }
    /// Payload column of block `i`, 64-byte aligned right after the header.
    fn column<T>(&self, i: usize) -> *mut T {
        assert!(i < self.blocks);
        unsafe {
            let block = self.base.add(i * BLOCK_SIZE);
            ptr::write_bytes(block, 0, HEADER);
            *(block as *mut u32) = 0x5E_FA_B0_00 | BLOCK_ORDER; // fake magic|order
            block.add(HEADER) as *mut T
        }
    }
    fn capacity<T>(&self) -> usize {
        (BLOCK_SIZE - HEADER) / size_of::<T>()
    }
}
impl Drop for Arena {
    fn drop(&mut self) {
        unsafe { win::VirtualFree(self.raw, 0, win::MEM_RELEASE) };
    }
}

// ---------------------------------------------------------------------------
// Test harness
// ---------------------------------------------------------------------------
#[derive(Default)]
struct Report {
    pass: u32,
    fail: u32,
}
impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl AsRef<str>) {
        if ok {
            self.pass += 1;
            println!("  PASS  {name}  {}", detail.as_ref());
        } else {
            self.fail += 1;
            println!("  FAIL  {name}  {}", detail.as_ref());
        }
    }
}

const DT: f32 = 1.0 / 60.0;
const SCALE: f32 = 0.5;
const SENTINEL: F3 = [f32::MAX, -f32::MAX, 12345.0];

fn init(pos: &mut [F3], vel: &mut [F3]) {
    for (i, (p, v)) in pos.iter_mut().zip(vel.iter_mut()).enumerate() {
        let f = i as f32;
        *p = [f * 0.25, f * -0.5, 3.0 + (i % 13) as f32];
        let k = (i % 7) as f32;
        *v = [1.0 * k, 0.5 * k, -0.25 * k];
    }
}

fn reference(pos: &mut [F3], vel: &[F3]) {
    let s = DT * SCALE;
    for (p, v) in pos.iter_mut().zip(vel) {
        for c in 0..3 {
            p[c] += v[c] * s;
        }
    }
}

/// Returns (mismatches, max_abs_err, bit_exact).
fn compare(a: &[F3], b: &[F3]) -> (usize, f32, bool) {
    let mut bad = 0;
    let mut max_err = 0.0f32;
    let mut exact = true;
    for (x, y) in a.iter().zip(b) {
        for c in 0..3 {
            let e = (x[c] - y[c]).abs();
            max_err = max_err.max(e);
            if x[c].to_bits() != y[c].to_bits() {
                exact = false;
            }
            if e > 1e-4 * y[c].abs().max(1.0) {
                bad += 1;
            }
        }
    }
    (bad, max_err, exact)
}

struct SendPtr<T>(*mut T);
unsafe impl<T> Send for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}
impl<T> SendPtr<T> {
    fn get(&self) -> *mut T {
        self.0
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
fn t_rust_layout(r: &mut Report) {
    println!("[1] Rust-side ABI struct sizes");
    r.check("Buf<T> = {T*, size_t}", size_of::<Buf<F3>>() == 16, format!("{} B", size_of::<Buf<F3>>()));
    r.check("IntegrateParams", size_of::<IntegrateParams>() == 40, format!("{} B", size_of::<IntegrateParams>()));
    r.check("AosParams", size_of::<AosParams>() == 24, format!("{} B", size_of::<AosParams>()));
    r.check("ComputeVaryingInput", size_of::<ComputeVaryingInput>() == 24, format!("{} B", size_of::<ComputeVaryingInput>()));
}

fn t_slang_layout(k: &Kernels, r: &mut Report) {
    println!("[2] Slang-side layout probe");
    let mut out = [0u32; 9];
    let mut p = ProbeParams { outp: Buf::new(out.as_mut_ptr(), out.len()) };
    let mut g = Globals { g_scale: 0.0 };
    unsafe { dispatch(k.layout_probe, 0, 1, &mut p, &mut g) };
    let expect = [12, 4, 16, 4, 28, 4, 8, 9, 4];
    let names = ["sizeof float3", "alignof float3", "sizeof float4", "alignof float4", "sizeof Transform",
        "alignof Transform", "sizeof Frame", "GetDimensions count", "GetDimensions stride"];
    for i in 0..9 {
        r.check(names[i], out[i] == expect[i], format!("{} (expect {})", out[i], expect[i]));
    }
}

fn t_ids(k: &Kernels, r: &mut Report) {
    println!("[3] SV_DispatchThreadID with batches by startGroupID offset");
    let m = 64 * 10 + 5;
    let mut out = vec![[0u32; 4]; m];
    let mut p = IdParams { outp: Buf::new(out.as_mut_ptr(), m) };
    let mut g = Globals { g_scale: 0.0 };
    for (g0, g1) in [(0, 3), (3, 7), (7, groups_for(m))] {
        unsafe { dispatch(k.id_probe, g0, g1, &mut p, &mut g) };
    }
    let bad = (0..m)
        .filter(|&i| out[i] != [i as u32, i as u32 / 64, i as u32 % 64, 0xC0FFEE])
        .count();
    r.check("tid = gid*64 + lid, absolute", bad == 0, format!("{m} slots, {bad} wrong"));
}

fn t_integrate_full(k: &Kernels, arena: &Arena, r: &mut Report, n: usize) {
    println!("[4] Zero-copy integrate over fabric blocks, one call (N = {n})");
    let pos_p = arena.column::<F3>(0);
    let vel_p = arena.column::<F3>(1);
    let pos = unsafe { std::slice::from_raw_parts_mut(pos_p, n + 1) };
    let vel = unsafe { std::slice::from_raw_parts_mut(vel_p, n) };
    init(&mut pos[..n], vel);
    pos[n] = SENTINEL;
    let mut want = pos[..n].to_vec();
    reference(&mut want, vel);

    let mut p = IntegrateParams {
        pos: Buf::new(pos_p, n),
        vel: Buf::new(vel_p, n),
        frame: Frame { dt: DT, count: n as u32 },
    };
    let mut g = Globals { g_scale: SCALE };
    unsafe { dispatch(k.integrate, 0, groups_for(n), &mut p, &mut g) };

    let (bad, err, exact) = compare(&pos[..n], &want);
    r.check("results match Rust reference", bad == 0, format!("mismatch {bad}, max err {err:e}, bit-exact {exact}"));
    r.check("tail early-out (no write past count)", pos[n] == SENTINEL, "sentinel intact");
    r.check("column is 64-B aligned", pos_p as usize % 64 == 0, format!("{:p}", pos_p));
    r.check("block is 2^24 aligned", (pos_p as usize - HEADER) % BLOCK_SIZE == 0, "");
}

fn t_group_thread(k: &Kernels, r: &mut Report) {
    println!("[5] name_Group / name_Thread exports");
    let n = 1024;
    let mut pos = vec![[0f32; 3]; n];
    let mut vel = vec![[0f32; 3]; n];
    init(&mut pos, &mut vel);
    let before = pos.clone();
    let mut want = pos.clone();
    reference(&mut want, &vel);

    let mut p = IntegrateParams {
        pos: Buf::new(pos.as_mut_ptr(), n),
        vel: Buf::new(vel.as_mut_ptr(), n),
        frame: Frame { dt: DT, count: n as u32 },
    };
    let mut g = Globals { g_scale: SCALE };
    let pp = &mut p as *mut _ as *mut c_void;
    let gp = &mut g as *mut _ as *mut c_void;
    unsafe {
        let mut vi = ComputeVaryingInput { start_group: U3::x(5), end_group: U3::default() };
        (k.integrate_group)(&mut vi, pp, gp); // slots 320..384
        let mut ti = ComputeThreadVaryingInput { group_id: U3::x(7), group_thread_id: U3::x(3) };
        (k.integrate_thread)(&mut ti, pp, gp); // slot 451
    }
    let changed: Vec<usize> = (0..n).filter(|&i| pos[i] != before[i]).collect();
    let expect: Vec<usize> = (320..384).chain([451]).filter(|&i| want[i] != before[i]).collect();
    let values_ok = changed.iter().all(|&i| pos[i] == want[i]);
    r.check("_Group runs exactly one group, _Thread one slot", changed == expect && values_ok,
        format!("{} slots changed", changed.len()));
}

fn t_batches_rebase(k: &Kernels, r: &mut Report) {
    println!("[6] Batches by pointer rebase (spec model: startGroup = 0, count = batch len)");
    let n = 100_000;
    let batch = 4096 + 17; // deliberately not a multiple of 64
    let mut pos = vec![[0f32; 3]; n];
    let mut vel = vec![[0f32; 3]; n];
    init(&mut pos, &mut vel);
    let mut want = pos.clone();
    reference(&mut want, &vel);
    let mut g = Globals { g_scale: SCALE };
    let mut start = 0;
    let mut batches = 0;
    while start < n {
        let len = batch.min(n - start);
        let mut p = IntegrateParams {
            pos: Buf::new(unsafe { pos.as_mut_ptr().add(start) }, len),
            vel: Buf::new(unsafe { vel.as_mut_ptr().add(start) }, len),
            frame: Frame { dt: DT, count: len as u32 },
        };
        unsafe { dispatch(k.integrate, 0, groups_for(len), &mut p, &mut g) };
        start += len;
        batches += 1;
    }
    let (bad, err, _) = compare(&pos, &want);
    r.check("rebased batches match reference", bad == 0, format!("{batches} batches, max err {err:e}"));
}

/// Runs `integrate` over n slots on `threads` workers pulling batches from an atomic counter.
fn run_mt(k: &Kernels, pos: *mut F3, vel: *mut F3, n: usize, batch: usize, threads: usize) {
    let next = AtomicUsize::new(0);
    let (pos, vel) = (SendPtr(pos), SendPtr(vel));
    let f = k.integrate;
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                // Param blocks live on this worker's stack: no allocation per batch.
                let mut g = Globals { g_scale: SCALE };
                loop {
                    let start = next.fetch_add(batch, Ordering::Relaxed);
                    if start >= n {
                        break;
                    }
                    let len = batch.min(n - start);
                    let mut p = IntegrateParams {
                        pos: Buf::new(unsafe { pos.get().add(start) }, len),
                        vel: Buf::new(unsafe { vel.get().add(start) }, len),
                        frame: Frame { dt: DT, count: len as u32 },
                    };
                    unsafe { dispatch(f, 0, groups_for(len), &mut p, &mut g) };
                }
            });
        }
    });
}

fn t_multithread(k: &Kernels, arena: &Arena, r: &mut Report, n: usize, threads: usize) {
    println!("[7] Concurrent dispatch: {threads} threads, disjoint batches (N = {n})");
    let pos_p = arena.column::<F3>(0);
    let vel_p = arena.column::<F3>(1);
    let pos = unsafe { std::slice::from_raw_parts_mut(pos_p, n) };
    let vel = unsafe { std::slice::from_raw_parts_mut(vel_p, n) };
    init(pos, vel);
    let mut want = pos.to_vec();
    reference(&mut want, vel);
    run_mt(k, pos_p, vel_p, n, 16384, threads);
    let (bad, err, _) = compare(pos, &want);
    r.check("multi-threaded result matches reference", bad == 0, format!("max err {err:e}"));
}

fn t_aos(k: &Kernels, r: &mut Report) {
    println!("[8] AoS component struct (Transform = float3 + float4)");
    let n = 10_000;
    let mut xf: Vec<Transform> = (0..n)
        .map(|i| {
            let f = i as f32;
            Transform { pos: [f, f + 0.5, -f], rot: [f, 2.0 * f, 3.0 * f, 4.0 * f] }
        })
        .collect();
    let want: Vec<Transform> = xf
        .iter()
        .map(|t| Transform {
            pos: [t.pos[0] + 1.0, t.pos[1] + 2.0, t.pos[2] + 3.0],
            rot: [t.rot[3], t.rot[0], t.rot[1], t.rot[2]], // .wxyz
        })
        .collect();
    let mut p = AosParams { xf: Buf::new(xf.as_mut_ptr(), n), count: n as u32 };
    let mut g = Globals { g_scale: 0.0 };
    unsafe { dispatch(k.aos_touch, 0, groups_for(n), &mut p, &mut g) };
    let bad = xf.iter().zip(&want).filter(|(a, b)| a != b).count();
    r.check("AoS stride 28 B, fields in order", bad == 0, format!("{bad} wrong of {n}"));
}

fn bench(k: &Kernels, arena: &Arena, n: usize, threads: usize) {
    println!("[9] Timing preview (informational, real numbers belong to spike S4)");
    let pos_p = arena.column::<F3>(0);
    let vel_p = arena.column::<F3>(1);
    let pos = unsafe { std::slice::from_raw_parts_mut(pos_p, n) };
    let vel = unsafe { std::slice::from_raw_parts_mut(vel_p, n) };
    init(pos, vel);
    let reps = 50;
    let bytes = (n * 36) as f64; // read pos+vel, write pos
    let report = |name: &str, secs: f64| {
        let per = secs / reps as f64;
        println!("    {name:<28} {:>8.3} ms/iter  {:>6.2} ns/slot  {:>6.1} GB/s",
            per * 1e3, per * 1e9 / n as f64, bytes / per / 1e9);
    };

    let mut g = Globals { g_scale: SCALE };
    let t = Instant::now();
    for _ in 0..reps {
        let mut p = IntegrateParams {
            pos: Buf::new(pos_p, n),
            vel: Buf::new(vel_p, n),
            frame: Frame { dt: DT, count: n as u32 },
        };
        unsafe { dispatch(k.integrate, 0, groups_for(n), &mut p, &mut g) };
    }
    report("slang, 1 thread", t.elapsed().as_secs_f64());

    let t = Instant::now();
    for _ in 0..reps {
        reference(pos, vel);
        std::hint::black_box(&pos[0]);
    }
    report("rust loop, 1 thread", t.elapsed().as_secs_f64());

    // Persistent workers + barrier per rep, so thread spawn cost is not measured.
    let batch = 16384;
    let next = AtomicUsize::new(0);
    let barrier = std::sync::Barrier::new(threads + 1);
    let (ps, vs) = (SendPtr(pos_p), SendPtr(vel_p));
    let f = k.integrate;
    let secs = std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut g = Globals { g_scale: SCALE };
                for _ in 0..reps {
                    barrier.wait(); // start of rep
                    loop {
                        let start = next.fetch_add(batch, Ordering::Relaxed);
                        if start >= n {
                            break;
                        }
                        let len = batch.min(n - start);
                        let mut p = IntegrateParams {
                            pos: Buf::new(unsafe { ps.get().add(start) }, len),
                            vel: Buf::new(unsafe { vs.get().add(start) }, len),
                            frame: Frame { dt: DT, count: len as u32 },
                        };
                        unsafe { dispatch(f, 0, groups_for(len), &mut p, &mut g) };
                    }
                    barrier.wait(); // end of rep
                }
            });
        }
        let t = Instant::now();
        for _ in 0..reps {
            next.store(0, Ordering::Relaxed);
            barrier.wait();
            barrier.wait();
        }
        t.elapsed().as_secs_f64()
    });
    report(&format!("slang, {threads} workers"), secs);
}

fn main() {
    let dll = env!("S1_KERNEL_DLL");
    println!("Spike S1 — Slang CPU ABI\n  kernels: {dll}\n  generated C++: {}\n", env!("S1_GENERATED_CPP"));
    let k = Kernels::load(dll);
    let arena = Arena::new(2);
    let n = 1_000_003.min(arena.capacity::<F3>() - 1);
    let threads = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);

    let mut r = Report::default();
    t_rust_layout(&mut r);
    t_slang_layout(&k, &mut r);
    t_ids(&k, &mut r);
    t_integrate_full(&k, &arena, &mut r, n);
    t_group_thread(&k, &mut r);
    t_batches_rebase(&k, &mut r);
    t_multithread(&k, &arena, &mut r, n, threads);
    t_aos(&k, &mut r);
    bench(&k, &arena, n, threads);

    println!("\n{} passed, {} failed", r.pass, r.fail);
    std::process::exit(if r.fail == 0 { 0 } else { 1 });
}
