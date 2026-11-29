//! Spike S4 — Slang CPU kernel throughput vs equivalent Rust loops.
//!
//! Pass criterion (06-roadmap): Slang >= 80 % of Rust speed on a 1M-slot integrate.
//! Matrix: kernel shape x MSVC config x working-set size (single thread), then
//! multi-thread scaling for the best shape with dynamic / static / pinned scheduling.
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

mod win {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(m: *mut c_void, name: *const u8) -> *mut c_void;
        pub fn GetLastError() -> u32;
        pub fn GetCurrentThread() -> *mut c_void;
        pub fn SetThreadAffinityMask(t: *mut c_void, mask: usize) -> usize;
    }
}

// ---------------------------------------------------------------------------
// ABI (S1)
// ---------------------------------------------------------------------------
#[repr(C)]
struct Cvi {
    start: [u32; 3],
    end: [u32; 3],
}
type ComputeFn = unsafe extern "C" fn(*mut Cvi, *mut c_void, *mut c_void);

#[repr(C)]
#[derive(Clone, Copy)]
struct Buf {
    data: *mut u8,
    count: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Frame {
    dt: f32,
    count: u32,
}
#[repr(C)]
struct AosBufP {
    pos: Buf,
    vel: Buf,
    frame: Frame,
}
#[repr(C)]
struct SoaBufP {
    b: [Buf; 6],
    frame: Frame,
}
#[repr(C)]
struct AosPtrP {
    pos: *mut u8,
    vel: *mut u8,
    frame: Frame,
}
#[repr(C)]
struct SoaPtrP {
    p: [*mut u8; 6],
    frame: Frame,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Layout {
    Aos,
    Soa,
}
#[derive(Clone, Copy, PartialEq)]
enum Abi {
    Buf,
    Ptr,
}

struct KDesc {
    id: &'static str,
    entry: &'static str,
    label: &'static str,
    layout: Layout,
    abi: Abi,
    threaded: bool, // numthreads(64) per-slot model vs numthreads(1) batch loop
}

const KERNELS: [KDesc; 14] = [
    KDesc { id: "A", entry: "aos_thread", label: "AoS per-thread, buffers (spec model)", layout: Layout::Aos, abi: Abi::Buf, threaded: true },
    KDesc { id: "G", entry: "aos_ptr_thread", label: "AoS per-thread, pointers", layout: Layout::Aos, abi: Abi::Ptr, threaded: true },
    KDesc { id: "B", entry: "aos_loop", label: "AoS loop, buffers", layout: Layout::Aos, abi: Abi::Buf, threaded: false },
    KDesc { id: "C", entry: "aos_loop_local", label: "AoS loop, buffer locals", layout: Layout::Aos, abi: Abi::Buf, threaded: false },
    KDesc { id: "E", entry: "aos_ptr_loop", label: "AoS loop, pointer locals", layout: Layout::Aos, abi: Abi::Ptr, threaded: false },
    KDesc { id: "H", entry: "aos_loop_fn", label: "AoS loop in fn body, buffers", layout: Layout::Aos, abi: Abi::Buf, threaded: false },
    KDesc { id: "D", entry: "soa_thread", label: "SoA per-thread, buffers", layout: Layout::Soa, abi: Abi::Buf, threaded: true },
    KDesc { id: "D2", entry: "soa_loop_local", label: "SoA loop, buffer locals", layout: Layout::Soa, abi: Abi::Buf, threaded: false },
    KDesc { id: "F", entry: "soa_ptr_loop", label: "SoA loop, pointer locals", layout: Layout::Soa, abi: Abi::Ptr, threaded: false },
    KDesc { id: "I", entry: "soa_loop_fn", label: "SoA loop in fn body, buffers", layout: Layout::Soa, abi: Abi::Buf, threaded: false },
    // Engine shape: lane-split storage, float3 view, per-slot user fn, generated loop.
    // LanesOut3 + LanesIn3 + Frame has the same C layout as SoaBufP.
    KDesc { id: "K", entry: "engine_lanes", label: "ENGINE lanes view, struct args", layout: Layout::Soa, abi: Abi::Buf, threaded: false },
    KDesc { id: "K2", entry: "engine_lanes_flat", label: "ENGINE lanes view, flattened args", layout: Layout::Soa, abi: Abi::Buf, threaded: false },
    // Value model: user fn over values (inout = written), generated load/call/store loop.
    KDesc { id: "L", entry: "engine_value_lanes", label: "ENGINE value fn, SoA lanes", layout: Layout::Soa, abi: Abi::Buf, threaded: false },
    KDesc { id: "L2", entry: "engine_value_aos", label: "ENGINE value fn, AoS float3", layout: Layout::Aos, abi: Abi::Buf, threaded: false },
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Isa {
    Base,
    Avx2,
    Avx512,
}
const CONFIGS: [(&str, Isa); 7] = [
    ("msvc", Isa::Base),
    ("msvc_avx2", Isa::Avx2),
    ("llvm", Isa::Base),
    ("llvm_avx2", Isa::Avx2),
    ("llvm_sc", Isa::Base),
    ("llvm_sc_avx2", Isa::Avx2),
    ("llvm_sc_avx512", Isa::Avx512),
];
const MSVC_AVX2: usize = 1;
const LLVM_AVX2: usize = 3;
const LLVM_SC_AVX2: usize = 5;

fn load(path: &str) -> *mut c_void {
    let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let lib = unsafe { win::LoadLibraryW(w.as_ptr()) };
    assert!(!lib.is_null(), "LoadLibraryW({path}) failed: {}", unsafe { win::GetLastError() });
    lib
}
fn sym(lib: *mut c_void, name: &str) -> ComputeFn {
    let c = format!("{name}\0");
    let p = unsafe { win::GetProcAddress(lib, c.as_ptr()) };
    assert!(!p.is_null(), "missing {name}");
    unsafe { std::mem::transmute::<*mut c_void, ComputeFn>(p) }
}

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------
const DT: f32 = 1.0 / 60.0;
type F3 = [f32; 3];

struct Data {
    n: usize,
    aos_pos: Vec<F3>,
    aos_vel: Vec<F3>,
    soa: [Vec<f32>; 6], // px py pz vx vy vz
}
impl Data {
    fn new(n: usize) -> Data {
        let mut d = Data { n, aos_pos: vec![[0.0; 3]; n], aos_vel: vec![[0.0; 3]; n], soa: std::array::from_fn(|_| vec![0.0; n]) };
        d.reset();
        d
    }
    fn reset(&mut self) {
        for i in 0..self.n {
            let f = i as f32;
            let p = [f * 0.25, -f * 0.5, 3.0 + (i % 13) as f32];
            let k = (i % 7) as f32;
            let v = [k, 0.5 * k, -0.25 * k];
            self.aos_pos[i] = p;
            self.aos_vel[i] = v;
            for c in 0..3 {
                self.soa[c][i] = p[c];
                self.soa[3 + c][i] = v[c];
            }
        }
    }
    fn ptrs(&mut self) -> Ptrs {
        Ptrs {
            aos_pos: self.aos_pos.as_mut_ptr(),
            aos_vel: self.aos_vel.as_mut_ptr(),
            soa: std::array::from_fn(|c| self.soa[c].as_mut_ptr()),
        }
    }
}

#[derive(Clone, Copy)]
struct Ptrs {
    aos_pos: *mut F3,
    aos_vel: *mut F3,
    soa: [*mut f32; 6],
}
unsafe impl Send for Ptrs {}
unsafe impl Sync for Ptrs {}

// ---------------------------------------------------------------------------
// Implementations
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
enum Impl {
    Slang { f: ComputeFn, k: &'static KDesc },
    Rust { layout: Layout, isa: Isa },
}
unsafe impl Send for Impl {}
unsafe impl Sync for Impl {}

#[inline(always)]
fn rust_aos(pos: &mut [F3], vel: &[F3], dt: f32) {
    for (p, v) in pos.iter_mut().zip(vel) {
        p[0] += v[0] * dt;
        p[1] += v[1] * dt;
        p[2] += v[2] * dt;
    }
}
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn rust_soa(a: &mut [f32], b: &mut [f32], c: &mut [f32], x: &[f32], y: &[f32], z: &[f32], dt: f32) {
    let n = a.len();
    let (b, c, x, y, z) = (&mut b[..n], &mut c[..n], &x[..n], &y[..n], &z[..n]);
    for i in 0..n {
        a[i] += x[i] * dt;
        b[i] += y[i] * dt;
        c[i] += z[i] * dt;
    }
}

unsafe fn rust_run(layout: Layout, p: &Ptrs, s: usize, n: usize) {
    unsafe {
        match layout {
            Layout::Aos => rust_aos(std::slice::from_raw_parts_mut(p.aos_pos.add(s), n), std::slice::from_raw_parts(p.aos_vel.add(s), n), DT),
            Layout::Soa => {
                let m = |c: usize| std::slice::from_raw_parts_mut(p.soa[c].add(s), n);
                rust_soa(m(0), m(1), m(2), m(3), m(4), m(5), DT)
            }
        }
    }
}
#[target_feature(enable = "avx2,fma")]
unsafe fn rust_run_avx2(layout: Layout, p: &Ptrs, s: usize, n: usize) {
    unsafe { rust_run(layout, p, s, n) }
}
#[target_feature(enable = "avx512f,avx2,fma")]
unsafe fn rust_run_avx512(layout: Layout, p: &Ptrs, s: usize, n: usize) {
    unsafe { rust_run(layout, p, s, n) }
}

impl Impl {
    fn layout(&self) -> Layout {
        match self {
            Impl::Slang { k, .. } => k.layout,
            Impl::Rust { layout, .. } => *layout,
        }
    }
    /// Process slots [s, s+n).
    fn run(&self, p: &Ptrs, s: usize, n: usize) {
        let frame = Frame { dt: DT, count: n as u32 };
        match *self {
            Impl::Rust { layout, isa } => unsafe {
                match isa {
                    Isa::Base => rust_run(layout, p, s, n),
                    Isa::Avx2 => rust_run_avx2(layout, p, s, n),
                    Isa::Avx512 => rust_run_avx512(layout, p, s, n),
                }
            },
            Impl::Slang { f, k } => {
                let groups = if k.threaded { n.div_ceil(64) as u32 } else { 1 };
                let mut vi = Cvi { start: [0; 3], end: [groups, 1, 1] };
                let mut g = [0u8; 16];
                let gp = g.as_mut_ptr() as *mut c_void;
                unsafe {
                    let ap = p.aos_pos.add(s) as *mut u8;
                    let av = p.aos_vel.add(s) as *mut u8;
                    let sp: [*mut u8; 6] = std::array::from_fn(|c| p.soa[c].add(s) as *mut u8);
                    match (k.layout, k.abi) {
                        (Layout::Aos, Abi::Buf) => {
                            let mut pp = AosBufP { pos: Buf { data: ap, count: n }, vel: Buf { data: av, count: n }, frame };
                            f(&mut vi, &mut pp as *mut _ as *mut c_void, gp)
                        }
                        (Layout::Aos, Abi::Ptr) => {
                            let mut pp = AosPtrP { pos: ap, vel: av, frame };
                            f(&mut vi, &mut pp as *mut _ as *mut c_void, gp)
                        }
                        (Layout::Soa, Abi::Buf) => {
                            let mut pp = SoaBufP { b: sp.map(|d| Buf { data: d, count: n }), frame };
                            f(&mut vi, &mut pp as *mut _ as *mut c_void, gp)
                        }
                        (Layout::Soa, Abi::Ptr) => {
                            let mut pp = SoaPtrP { p: sp, frame };
                            f(&mut vi, &mut pp as *mut _ as *mut c_void, gp)
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------------
/// Best-of-trials ns per slot, single thread.
fn bench_st(im: &Impl, d: &mut Data) -> f64 {
    let p = d.ptrs();
    let n = d.n;
    for _ in 0..2 {
        im.run(&p, 0, n);
    }
    let reps = (20_000_000 / n).clamp(1, 20_000);
    let mut best = f64::MAX;
    for _ in 0..7 {
        let t = Instant::now();
        for _ in 0..reps {
            im.run(&p, 0, n);
        }
        best = best.min(t.elapsed().as_secs_f64() * 1e9 / (reps * n) as f64);
    }
    best
}

/// Max relative error vs the Rust base implementation after one run on fresh data.
fn check(im: &Impl) -> (f32, bool) {
    let n = 10_007;
    let mut want = Data::new(n);
    let wp = want.ptrs();
    Impl::Rust { layout: im.layout(), isa: Isa::Base }.run(&wp, 0, n);
    let mut got = Data::new(n);
    let gp = got.ptrs();
    im.run(&gp, 0, n);
    let (a, b): (Vec<f32>, Vec<f32>) = match im.layout() {
        Layout::Aos => (got.aos_pos.concat(), want.aos_pos.concat()),
        Layout::Soa => (got.soa[..3].concat(), want.soa[..3].concat()),
    };
    let mut err = 0.0f32;
    let mut exact = true;
    for (x, y) in a.iter().zip(&b) {
        err = err.max((x - y).abs() / y.abs().max(1.0));
        exact &= x.to_bits() == y.to_bits();
    }
    (err, exact)
}

struct SpinBarrier {
    n: usize,
    count: AtomicUsize,
    generation: AtomicUsize,
}
impl SpinBarrier {
    fn new(n: usize) -> Self {
        SpinBarrier { n, count: AtomicUsize::new(0), generation: AtomicUsize::new(0) }
    }
    fn wait(&self) {
        let g = self.generation.load(Ordering::Acquire);
        if self.count.fetch_add(1, Ordering::AcqRel) + 1 == self.n {
            self.count.store(0, Ordering::Relaxed);
            self.generation.fetch_add(1, Ordering::Release);
        } else {
            while self.generation.load(Ordering::Acquire) == g {
                std::hint::spin_loop();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sched {
    Dynamic, // atomic batch counter (work-queue)
    Static,  // contiguous chunk per worker, same chunk every rep
    Pinned,  // Static + thread affinity to logical CPU t
}

/// Persistent worker pool; main thread is worker 0. Returns ms per rep (best of 5 trials).
fn bench_mt(im: &Impl, d: &mut Data, threads: usize, sched: Sched, batch: usize) -> f64 {
    let p = d.ptrs();
    let n = d.n;
    let reps = (200_000_000 / n).clamp(4, 2000);
    let trials = 5;
    let next = AtomicUsize::new(0);
    let bar = SpinBarrier::new(threads);
    let work = |t: usize| match sched {
        Sched::Dynamic => loop {
            let s = next.fetch_add(batch, Ordering::Relaxed);
            if s >= n {
                break;
            }
            im.run(&p, s, batch.min(n - s));
        },
        Sched::Static | Sched::Pinned => {
            let (lo, hi) = (n * t / threads, n * (t + 1) / threads);
            let mut s = lo;
            while s < hi {
                let len = batch.min(hi - s);
                im.run(&p, s, len);
                s += len;
            }
        }
    };
    let pin = |t: usize| {
        if sched == Sched::Pinned {
            // SMT-aware: fill one logical CPU per physical core first (Windows numbers
            // SMT siblings adjacently: 2c, 2c+1), then the second hardware threads.
            let cores = num_cpus() / 2;
            let cpu = if t < cores { 2 * t } else { 2 * (t - cores) + 1 };
            unsafe { win::SetThreadAffinityMask(win::GetCurrentThread(), 1usize << cpu) };
        }
    };
    let unpin = || unsafe { win::SetThreadAffinityMask(win::GetCurrentThread(), usize::MAX >> (64 - num_cpus())) };
    let mut best = f64::MAX;
    std::thread::scope(|s| {
        for t in 1..threads {
            let (work, bar, pin) = (&work, &bar, &pin);
            s.spawn(move || {
                pin(t);
                for _ in 0..trials * (reps + 1) {
                    bar.wait();
                    work(t);
                    bar.wait();
                }
            });
        }
        pin(0);
        for _ in 0..trials {
            // one warm-up rep, then timed reps
            let mut t0 = Instant::now();
            for r in 0..reps + 1 {
                if r == 1 {
                    t0 = Instant::now();
                }
                next.store(0, Ordering::Relaxed);
                bar.wait();
                work(0);
                bar.wait();
            }
            best = best.min(t0.elapsed().as_secs_f64() * 1e3 / reps as f64);
        }
        unpin();
    });
    best
}

fn num_cpus() -> usize {
    std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1)
}

fn isa_ok(isa: Isa) -> bool {
    match isa {
        Isa::Base => true,
        Isa::Avx2 => is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma"),
        Isa::Avx512 => is_x86_feature_detected!("avx512f"),
    }
}

fn main() {
    let out = env!("S4_OUT");
    println!("Spike S4 — Slang CPU throughput\n  slangc: {}\n  build dir: {out}\n  logical CPUs: {}\n", env!("S4_SLANGC"), num_cpus());
    let libs: Vec<_> = CONFIGS.iter().map(|(c, _)| load(&format!("{out}/s4_{c}.dll"))).collect();
    let slang = |ci: usize, k: &'static KDesc| Impl::Slang { f: sym(libs[ci], k.entry), k };

    // ---- correctness -----------------------------------------------------------------
    println!("[1] Correctness vs Rust base (max rel err, bit-exact?)");
    let mut bad = 0;
    for k in KERNELS.iter() {
        let mut row = format!("    {:<3} {:<38}", k.id, k.label);
        for (ci, (_, isa)) in CONFIGS.iter().enumerate() {
            if !isa_ok(*isa) {
                row += "      n/a      ";
                continue;
            }
            if std::env::var_os("S4_DEBUG").is_some() {
                eprintln!("      check {} {}", k.id, CONFIGS[ci].0);
            }
            let (e, exact) = check(&slang(ci, k));
            if e > 1e-5 {
                bad += 1;
            }
            row += &format!(" {:>8.1e}{:<5}", e, if exact { " =" } else { " ~" });
        }
        println!("{row}");
    }
    println!("    (= bit-exact, ~ within tolerance; columns: {})", CONFIGS.map(|c| c.0).join(", "));

    // ---- single-thread matrix -------------------------------------------------------
    let sizes = [("L2 32K", 32 * 1024), ("L3 1M", 1 << 20), ("DRAM 16M", 16 << 20)];
    let mut best_aos: Option<(f64, &'static KDesc)> = None;
    for (si, (sname, n)) in sizes.iter().enumerate() {
        println!("\n[{}] Single thread, {sname} slots — ns/slot (% of Rust, same layout + ISA)", 2 + si);
        let mut d = Data::new(*n);
        let mut rust = std::collections::BTreeMap::new();
        let mut hdr = format!("    {:<42}", "");
        for (c, _) in CONFIGS {
            hdr += &format!("{c:>18}");
        }
        println!("{hdr}");
        for layout in [Layout::Aos, Layout::Soa] {
            let mut row = format!("    R   {:<38}", format!("Rust {layout:?} loop"));
            for (_, isa) in CONFIGS {
                if !isa_ok(isa) {
                    row += &format!("{:>18}", "n/a");
                    continue;
                }
                let t = *rust.entry((layout, isa)).or_insert_with(|| bench_st(&Impl::Rust { layout, isa }, &mut d));
                row += &format!("{:>18}", format!("{t:.3}"));
            }
            println!("{row}");
        }
        for k in KERNELS.iter() {
            let mut row = format!("    {:<3} {:<38}", k.id, k.label);
            for (ci, (cname, isa)) in CONFIGS.iter().enumerate() {
                if !isa_ok(*isa) {
                    row += &format!("{:>18}", "n/a");
                    continue;
                }
                let t = bench_st(&slang(ci, k), &mut d);
                let r = rust[&(k.layout, *isa)];
                row += &format!("{:>18}", format!("{t:.3} ({:.0}%)", 100.0 * r / t));
                if si == 1 && *cname == "llvm_sc_avx2" && k.layout == Layout::Aos && !k.threaded && best_aos.is_none_or(|(b, _)| t < b) {
                    best_aos = Some((t, k));
                }
            }
            println!("{row}");
        }
    }

    // ---- dispatch overhead ------------------------------------------------------------
    println!("\n[5] Dispatch overhead: one call over 64 slots (ns/call, msvc_avx2)");
    let mut small = Data::new(64);
    for id in ["A", "H"] {
        let k = KERNELS.iter().find(|k| k.id == id).unwrap();
        let im = slang(MSVC_AVX2, k);
        let p = small.ptrs();
        let calls = 2_000_000;
        let t = Instant::now();
        for _ in 0..calls {
            im.run(&p, 0, 64);
        }
        println!("    {:<3} {:<38} {:>7.1} ns/call", k.id, k.label, t.elapsed().as_secs_f64() * 1e9 / calls as f64);
    }
    small.reset();

    // ---- multi-thread scaling -----------------------------------------------------------
    if let Some((t, k)) = best_aos {
        println!("\n    fastest Slang AoS loop kernel at 1M / llvm_sc_avx2: {} ({t:.3} ns/slot)", k.id);
    }
    let kd = |id: &str| KERNELS.iter().find(|k| k.id == id).unwrap();
    let candidates = [
        ("Rust AoS avx2".to_string(), Impl::Rust { layout: Layout::Aos, isa: Isa::Avx2 }),
        ("Rust SoA avx2".to_string(), Impl::Rust { layout: Layout::Soa, isa: Isa::Avx2 }),
        ("Slang L msvc_avx2 (value, lanes)".to_string(), slang(MSVC_AVX2, kd("L"))),
        ("Slang I llvm_avx2 (scalar SoA)".to_string(), slang(LLVM_AVX2, kd("I"))),
        ("Slang L2 llvm_sc_avx2 (value, AoS)".to_string(), slang(LLVM_SC_AVX2, kd("L2"))),
        ("Slang L llvm_sc_avx2 (value, lanes)".to_string(), slang(LLVM_SC_AVX2, kd("L"))),
    ];
    let threads: Vec<usize> = [1, 2, 4, 8, 16, 32].into_iter().filter(|&t| t <= num_cpus()).collect();
    for (si, (sname, n)) in [("L3 1M", 1usize << 20), ("DRAM 16M", 16 << 20)].iter().enumerate() {
        println!("\n[{}] Multi-thread, {sname} slots, batch 16384 — ms/iter (GB/s at 36 B/slot)", 6 + si);
        let mut d = Data::new(*n);
        let mut hdr = format!("    {:<34}{:<9}", "", "sched");
        for t in &threads {
            hdr += &format!("{:>16}", format!("{t} thr"));
        }
        println!("{hdr}");
        for (name, im) in &candidates {
            for sched in [Sched::Dynamic, Sched::Static, Sched::Pinned] {
                let mut row = format!("    {name:<34}{:<9}", format!("{sched:?}"));
                for &t in &threads {
                    let ms = bench_mt(im, &mut d, t, sched, 16384);
                    let gbs = (*n as f64 * 36.0) / (ms * 1e-3) / 1e9;
                    row += &format!("{:>16}", format!("{ms:.3} ({gbs:.0})"));
                }
                println!("{row}");
            }
        }
    }

    println!("\ncorrectness failures: {bad}");
    std::process::exit(if bad == 0 { 0 } else { 1 });
}
