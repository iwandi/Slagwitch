//! Spike S5 — job model end to end:
//!   user per-slot functions (kernels/jobs.slang)
//!   -> Slang C reflection API: discover [Job] functions, params, directions, attributes
//!   -> codegen: batch loops + numthreads(1) entries for Direct/Masked/Indexed in ONE module
//!   -> slang-llvm (scalarizer patch, C layout) -> object -> DLL
//!   -> glue stand-in: strategy per job, param blocks from reflected offsets, dispatch
//!   -> compare with a Rust reference; measure Direct throughput.
mod codegen;
mod compile;
mod jobs;
mod json;
mod slang;

use codegen::{STRATEGIES, Strategy};
use compile::EntryLayout;
use jobs::{Access, JobDecl};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::Instant;

// ---------------------------------------------------------------------------
// DLL loading + ABI (S1)
// ---------------------------------------------------------------------------
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn GetLastError() -> u32;
}
#[repr(C)]
struct Cvi {
    start: [u32; 3],
    end: [u32; 3],
}
type ComputeFn = unsafe extern "C" fn(*mut Cvi, *mut c_void, *mut c_void);

fn load(path: &std::path::Path) -> *mut c_void {
    let w: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let lib = unsafe { LoadLibraryW(w.as_ptr()) };
    assert!(!lib.is_null(), "LoadLibraryW failed: {}", unsafe { GetLastError() });
    lib
}
fn entry(lib: *mut c_void, name: &str) -> ComputeFn {
    let c = format!("{name}\0");
    let p = unsafe { GetProcAddress(lib, c.as_ptr()) };
    assert!(!p.is_null(), "missing export {name}");
    unsafe { std::mem::transmute::<*mut c_void, ComputeFn>(p) }
}

#[repr(C, align(16))]
struct ParamBlock([u8; 1024]);
impl ParamBlock {
    fn put<T: Copy>(&mut self, off: usize, v: T) {
        assert!(off + size_of::<T>() <= self.0.len());
        unsafe { (self.0.as_mut_ptr().add(off) as *mut T).write_unaligned(v) }
    }
    fn buf(&mut self, off: usize, ptr: *const u8, count: usize) {
        self.put(off, ptr);
        self.put(off + 8, count);
    }
}

// ---------------------------------------------------------------------------
// World: logical ground truth + storage the fabric would hold
// ---------------------------------------------------------------------------
type F3 = [f32; 3];

#[derive(Clone, PartialEq, Debug)]
struct Logical {
    pos: Vec<Option<F3>>,
    vel: Vec<Option<F3>>,
    health: Vec<Option<(f32, f32)>>,
    age: Vec<Option<u32>>,
    alive: Vec<bool>,
    frozen: Vec<bool>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Format {
    Linear,
    Lookup,
}

enum Kind {
    Linear { present: Vec<bool> },
    Lookup { keys: Vec<u32> },
}

struct Comp {
    kind: Kind,
    fields: BTreeMap<String, (usize, Vec<u8>)>,
}

impl Comp {
    fn has(&self, id: u32) -> bool {
        match &self.kind {
            Kind::Linear { present } => present[id as usize],
            Kind::Lookup { keys } => keys.binary_search(&id).is_ok(),
        }
    }
    fn slot(&self, id: u32) -> u32 {
        match &self.kind {
            Kind::Linear { .. } => id,
            Kind::Lookup { keys } => keys.binary_search(&id).unwrap() as u32,
        }
    }
    fn len(&self) -> usize {
        match &self.kind {
            Kind::Linear { present } => present.len(),
            Kind::Lookup { keys } => keys.len(),
        }
    }
    fn is_lookup(&self) -> bool {
        matches!(self.kind, Kind::Lookup { .. })
    }
}

fn to_bytes<T: Copy>(v: &[T]) -> Vec<u8> {
    let mut b = vec![0u8; size_of_val(v)];
    unsafe { std::ptr::copy_nonoverlapping(v.as_ptr() as *const u8, b.as_mut_ptr(), b.len()) };
    b
}
fn read<T: Copy>(b: &[u8], i: usize) -> T {
    unsafe { (b.as_ptr() as *const T).add(i).read_unaligned() }
}

fn store<T: Copy + Default>(fmt: Format, vals: &[Option<T>], fields: &[(&str, usize, fn(&T) -> Vec<u8>)]) -> Comp {
    let (kind, items): (Kind, Vec<T>) = match fmt {
        Format::Linear => (Kind::Linear { present: vals.iter().map(Option::is_some).collect() }, vals.iter().map(|v| v.unwrap_or_default()).collect()),
        Format::Lookup => {
            let keys: Vec<u32> = (0..vals.len() as u32).filter(|&i| vals[i as usize].is_some()).collect();
            let items = keys.iter().map(|&i| vals[i as usize].unwrap()).collect();
            (Kind::Lookup { keys }, items)
        }
    };
    let fields = fields.iter().map(|(n, sz, f)| (n.to_string(), (*sz, items.iter().flat_map(f).collect()))).collect();
    Comp { kind, fields }
}

struct Store {
    n: usize,
    comps: BTreeMap<String, Comp>,
}

impl Store {
    fn build(w: &Logical, vel: Format, health: Format, age: Format) -> Store {
        let mut c = BTreeMap::new();
        c.insert("Transform".into(), store(Format::Linear, &w.pos, &[("pos", 12, |p: &F3| to_bytes(p))]));
        c.insert("Velocity".into(), store(vel, &w.vel, &[("linear", 12, |v: &F3| to_bytes(v))]));
        c.insert(
            "Health".into(),
            store(health, &w.health, &[("hp", 4, |h: &(f32, f32)| to_bytes(&[h.0])), ("max", 4, |h: &(f32, f32)| to_bytes(&[h.1]))]),
        );
        c.insert("Age".into(), store(age, &w.age, &[("ticks", 4, |a: &u32| to_bytes(&[*a]))]));
        c.insert("Alive".into(), Comp { kind: Kind::Linear { present: w.alive.clone() }, fields: BTreeMap::new() });
        c.insert("Frozen".into(), Comp { kind: Kind::Linear { present: w.frozen.clone() }, fields: BTreeMap::new() });
        Store { n: w.alive.len(), comps: c }
    }

    fn to_logical(&self, like: &Logical) -> Logical {
        let mut w = like.clone();
        let f = |c: &str, f: &str| &self.comps[c].fields[f].1;
        for id in 0..self.n as u32 {
            let i = id as usize;
            let t = &self.comps["Transform"];
            if t.has(id) {
                w.pos[i] = Some(read(f("Transform", "pos"), t.slot(id) as usize));
            }
            let v = &self.comps["Velocity"];
            if v.has(id) {
                w.vel[i] = Some(read(f("Velocity", "linear"), v.slot(id) as usize));
            }
            let h = &self.comps["Health"];
            if h.has(id) {
                let s = h.slot(id) as usize;
                w.health[i] = Some((read(f("Health", "hp"), s), read(f("Health", "max"), s)));
            }
            let a = &self.comps["Age"];
            if a.has(id) {
                w.age[i] = Some(read(f("Age", "ticks"), a.slot(id) as usize));
            }
        }
        w
    }
}

// ---------------------------------------------------------------------------
// Rust reference semantics
// ---------------------------------------------------------------------------
fn ref_drag(w: &mut Logical, k: f32) {
    for i in 0..w.alive.len() {
        if let (true, Some(v), Some((hp, max))) = (w.alive[i], w.vel[i].as_mut(), w.health[i]) {
            let s = 1.0 - k * (1.0 - hp / max);
            for c in v.iter_mut() {
                *c *= s;
            }
        }
    }
}
fn ref_integrate(w: &mut Logical, dt: f32) {
    for i in 0..w.alive.len() {
        if !w.alive[i] || w.frozen[i] {
            continue;
        }
        if let (Some(p), Some(v)) = (w.pos[i].as_mut(), w.vel[i]) {
            for c in 0..3 {
                p[c] += v[c] * dt;
            }
        }
    }
}
fn ref_age(w: &mut Logical, frame_index: u32) {
    for i in 0..w.alive.len() {
        if let (true, Some(a)) = (w.alive[i], w.age[i].as_mut()) {
            *a = i as u32 * 3 + frame_index;
        }
    }
}

// ---------------------------------------------------------------------------
// Glue stand-in: strategy planning (03 §2.2) and dispatch
// ---------------------------------------------------------------------------
enum Plan {
    Direct,
    Masked { bits: Vec<u32> },
    Indexed { ids: Vec<u32>, idx: Vec<Vec<u32>> }, // idx per column component (job order)
}
impl Plan {
    fn strategy(&self) -> Strategy {
        match self {
            Plan::Direct => Strategy::Direct,
            Plan::Masked { .. } => Strategy::Masked,
            Plan::Indexed { .. } => Strategy::Indexed,
        }
    }
    fn len(&self, n: usize) -> usize {
        match self {
            Plan::Indexed { ids, .. } => ids.len(),
            _ => n,
        }
    }
}

fn plan(job: &JobDecl, s: &Store) -> Plan {
    let req = job.required_components();
    let excluded = |id: u32| job.without.iter().any(|c| s.comps[c].has(id));
    let lookups: Vec<&String> = req.iter().filter(|c| s.comps[*c].is_lookup()).collect();
    if lookups.is_empty() {
        let active: Vec<bool> = (0..s.n as u32).map(|id| req.iter().all(|c| s.comps[c].has(id)) && !excluded(id)).collect();
        if active.iter().all(|&a| a) {
            return Plan::Direct;
        }
        let mut bits = vec![0u32; s.n.div_ceil(32)];
        for (i, a) in active.iter().enumerate() {
            if *a {
                bits[i / 32] |= 1 << (i % 32);
            }
        }
        return Plan::Masked { bits };
    }
    let driver = lookups.iter().min_by_key(|c| s.comps[**c].len()).unwrap();
    let Kind::Lookup { keys } = &s.comps[*driver].kind else { unreachable!() };
    let ids: Vec<u32> = keys.iter().copied().filter(|&id| req.iter().all(|c| s.comps[c].has(id)) && !excluded(id)).collect();
    let idx = job.column_components().iter().map(|c| ids.iter().map(|&id| s.comps[c].slot(id)).collect()).collect();
    Plan::Indexed { ids, idx }
}

#[derive(Clone, Copy)]
enum Value {
    F32(f32),
    U32(u32),
}

fn batch_size(job: &JobDecl) -> usize {
    (job.batch_bytes.unwrap_or(16384) / job.bytes_per_slot().max(1)).clamp(64, 16384) / 64 * 64
}

/// Dispatches one job over its plan; uniforms are (param name [. field], value).
fn dispatch(job: &JobDecl, f: ComputeFn, layout: &EntryLayout, s: &mut Store, p: &Plan, uniforms: &[(&str, Value)], bs: usize) -> usize {
    assert!(layout.size <= 1024);
    let total = p.len(s.n);
    let mut globals = [0u8; 16];
    let comps = job.column_components();
    let (mut start, mut batches) = (0, 0);
    while start < total {
        let len = bs.min(total - start);
        let mut pb = ParamBlock([0; 1024]);
        let off = |n: &str| layout.params.get(n).unwrap_or_else(|| panic!("{}: no entry param {n}", job.name)).offset;
        for (k, c) in job.columns.iter().enumerate() {
            let comp = s.comps.get_mut(c.component()).unwrap();
            let (size, bytes) = comp.fields.get_mut(c.path.split('.').nth(1).unwrap()).unwrap();
            assert_eq!(*size, c.size, "{}: schema/kernel size mismatch", c.path);
            match p {
                Plan::Indexed { .. } => pb.buf(off(&format!("c{k}")), bytes.as_mut_ptr(), bytes.len() / *size),
                _ => pb.buf(off(&format!("c{k}")), unsafe { bytes.as_mut_ptr().add(start * *size) }, len),
            }
        }
        match p {
            Plan::Direct => {}
            Plan::Masked { bits } => pb.buf(off("mask"), bits[start / 32..].as_ptr() as *const u8, len.div_ceil(32)),
            Plan::Indexed { ids, idx } => {
                for j in 0..comps.len() {
                    pb.buf(off(&format!("x{j}")), idx[j][start..].as_ptr() as *const u8, len);
                }
                if job.uses_instance_id() {
                    pb.buf(off("ids"), ids[start..].as_ptr() as *const u8, len);
                }
            }
        }
        for (name, v) in uniforms {
            let (pname, field) = name.split_once('.').map_or((*name, None), |(a, b)| (a, Some(b)));
            let pl = &layout.params[&format!("u_{pname}")];
            let o = field.map_or(pl.offset, |f| pl.fields[f]);
            match v {
                Value::F32(x) => pb.put(o, *x),
                Value::U32(x) => pb.put(o, *x),
            }
        }
        pb.put(off("count"), len as u32);
        pb.put(off("id_start"), if matches!(p, Plan::Indexed { .. }) { 0 } else { start as u32 });
        let mut vi = Cvi { start: [0; 3], end: [1, 1, 1] };
        unsafe { f(&mut vi, pb.0.as_mut_ptr() as *mut c_void, globals.as_mut_ptr() as *mut c_void) };
        start += len;
        batches += 1;
    }
    batches
}

/// Job order from conflicts + [After] (03 §4.1, reduced).
fn order(jobs: &[JobDecl]) -> Result<Vec<String>, String> {
    for (i, a) in jobs.iter().enumerate() {
        for b in &jobs[i + 1..] {
            let (sa, sb) = (a.access_set(), b.access_set());
            if let Some((f, _)) = sa.iter().find(|(fa, xa)| sb.iter().any(|(fb, xb)| fa == fb && (xa.writes() || xb.writes()))) {
                if !(a.after.contains(&b.name) || b.after.contains(&a.name)) {
                    return Err(format!("ambiguity: {} and {} conflict on {f}", a.name, b.name));
                }
                println!("    conflict {} <-> {} on {f}: ordered by [After]", a.name, b.name);
            }
        }
    }
    let mut done: Vec<String> = Vec::new();
    while done.len() < jobs.len() {
        let next = jobs
            .iter()
            .find(|j| !done.contains(&j.name) && j.after.iter().all(|d| done.contains(d) || !jobs.iter().any(|x| &x.name == d)))
            .ok_or("cycle")?;
        done.push(next.name.clone());
    }
    Ok(done)
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------
#[derive(Default)]
struct Report {
    pass: u32,
    fail: u32,
}
impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: impl AsRef<str>) {
        if ok { self.pass += 1 } else { self.fail += 1 }
        println!("  {}  {name}  {}", if ok { "PASS" } else { "FAIL" }, detail.as_ref());
    }
}

#[allow(clippy::too_many_arguments)]
fn logical(n: usize, alive: impl Fn(usize) -> bool, frozen: impl Fn(usize) -> bool, vel: impl Fn(usize) -> bool, hp: impl Fn(usize) -> bool, age: impl Fn(usize) -> bool) -> Logical {
    Logical {
        pos: (0..n).map(|i| Some([i as f32, -(i as f32) * 0.5, 7.0])).collect(),
        vel: (0..n).map(|i| vel(i).then(|| [1.0 + (i % 5) as f32, 2.0, -0.5 * (i % 3) as f32])).collect(),
        health: (0..n).map(|i| hp(i).then(|| (10.0 + (i % 90) as f32, 100.0))).collect(),
        age: (0..n).map(|i| age(i).then_some(0)).collect(),
        alive: (0..n).map(alive).collect(),
        frozen: (0..n).map(frozen).collect(),
    }
}

fn main() {
    let (slangc, kernels, link) = (env!("S5_SLANGC"), env!("S5_KERNELS"), env!("S5_LINK"));
    let user_file = format!("{kernels}/jobs.slang");
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("s5gen");
    let mut r = Report::default();
    println!("Spike S5 — job model end to end\n  slangc: {slangc}\n");

    // ---- 1. discovery via the Slang C reflection API --------------------------------------
    println!("[1] Discover [Job] functions (Slang C reflection API)");
    let t = Instant::now();
    let jobs = jobs::discover(kernels, &user_file).unwrap_or_else(|e| panic!("discovery failed:\n{e}"));
    println!("    reflected {} jobs in {:?}", jobs.len(), t.elapsed());
    for j in &jobs {
        let params: Vec<String> = j
            .params
            .iter()
            .map(|p| match &p.kind {
                jobs::ParamKind::Field { col } => format!("{}:{:?}({})", p.name, j.columns[*col].access, j.columns[*col].path),
                jobs::ParamKind::Component { ty, .. } => format!("{}:{ty}{{component}}", p.name),
                jobs::ParamKind::InstanceId => format!("{}:InstanceId", p.name),
                jobs::ParamKind::Uniform { ty } => format!("{}:uniform {ty}", p.name),
            })
            .collect();
        println!("    {:<10} fn {:<10} phase={} with={:?} without={:?} after={:?} batch_bytes={:?}\n               params: {}", j.name, j.func, j.phase, j.with, j.without, j.after, j.batch_bytes, params.join(", "));
    }
    let job = |n: &str| jobs.iter().find(|j| j.name == n).unwrap_or_else(|| panic!("job {n} not found"));
    r.check("3 jobs discovered without listing them anywhere", jobs.len() == 3, jobs.iter().map(|j| j.name.as_str()).collect::<Vec<_>>().join(", "));
    let set = |v: &[(&str, Access)]| v.iter().map(|(a, b)| (a.to_string(), *b)).collect::<Vec<_>>();
    r.check("drag access set", job("drag").access_set() == set(&[("Health.hp", Access::Read), ("Health.max", Access::Read), ("Velocity.linear", Access::ReadWrite)]), format!("{:?}", job("drag").access_set()));
    r.check("integrate access set", job("integrate").access_set() == set(&[("Transform.pos", Access::ReadWrite), ("Velocity.linear", Access::Read)]), format!("{:?}", job("integrate").access_set()));
    r.check("age access set (out = write-only)", job("age").access_set() == set(&[("Age.ticks", Access::Write)]), format!("{:?}", job("age").access_set()));
    let ig = job("integrate");
    r.check("integrate attributes", ig.phase == "simulate" && ig.with == ["Alive"] && ig.without == ["Frozen"] && ig.after == ["drag"] && ig.batch_bytes == Some(32768), "");
    r.check("age uses [InstanceId]", job("age").uses_instance_id(), "");

    // ---- 2. codegen + compile ---------------------------------------------------------------
    println!("[2] Generate batch entries, compile as one module via slang-llvm (+scalarizer), link");
    let src = codegen::generate(&jobs, &["fabric", "schema"]);
    let compiled = compile::compile(slangc, kernels, &user_file, &src, &out_dir, link).unwrap_or_else(|e| panic!("{e}"));
    println!("    generated {} lines -> {}  (compile+link {:.0} ms)", src.lines().count(), out_dir.join("jobs_generated.slang").display(), compiled.compile_ms);
    let want: Vec<String> = jobs.iter().flat_map(|j| STRATEGIES.map(|s| codegen::entry_name(j, s))).collect();
    let have: Vec<&String> = compiled.entries.keys().collect();
    r.check("one module holds all job x strategy entries", want.iter().all(|w| compiled.entries.contains_key(w)), format!("{} entries: {:?}", have.len(), have));
    let lib = load(&compiled.dll);

    // ---- 3. ordering ---------------------------------------------------------------------------
    println!("[3] Ordering from access sets + [After]");
    let ord = order(&jobs);
    r.check("order", ord.as_ref().is_ok_and(|o| o.iter().position(|x| x == "drag") < o.iter().position(|x| x == "integrate")), format!("{ord:?}"));
    let ord = ord.unwrap_or_default();

    // ---- 4. scenarios -----------------------------------------------------------------------
    let n = 10_000;
    struct Sc {
        name: &'static str,
        w: Logical,
        f: (Format, Format, Format),
        expect: [(&'static str, Strategy); 3],
    }
    use Format::*;
    use Strategy::*;
    let scs = [
        Sc { name: "all linear, all present", w: logical(n, |_| true, |_| false, |_| true, |_| true, |_| true), f: (Linear, Linear, Linear), expect: [("drag", Direct), ("integrate", Direct), ("age", Direct)] },
        Sc { name: "linear with Alive/Frozen holes", w: logical(n, |i| i % 5 != 0, |i| i % 7 == 0, |_| true, |_| true, |_| true), f: (Linear, Linear, Linear), expect: [("drag", Masked), ("integrate", Masked), ("age", Masked)] },
        Sc { name: "Health sparse", w: logical(n, |i| i % 11 != 0, |i| i % 13 == 0, |_| true, |i| i % 3 == 0, |_| true), f: (Linear, Lookup, Linear), expect: [("drag", Indexed), ("integrate", Masked), ("age", Masked)] },
        Sc { name: "Velocity, Health, Age sparse", w: logical(n, |i| i % 11 != 0, |i| i % 13 == 0, |i| i % 2 == 0, |i| i % 3 == 0, |i| i % 4 == 1), f: (Lookup, Lookup, Lookup), expect: [("drag", Indexed), ("integrate", Indexed), ("age", Indexed)] },
    ];
    let (k, dt, fidx) = (0.3f32, 1.0f32 / 60.0, 7u32);
    for (si, sc) in scs.iter().enumerate() {
        println!("[{}] Scenario: {}", 4 + si, sc.name);
        let mut s = Store::build(&sc.w, sc.f.0, sc.f.1, sc.f.2);
        let mut want = sc.w.clone();
        for name in &ord {
            let j = job(name);
            let p = plan(j, &s);
            let st = p.strategy();
            let e = codegen::entry_name(j, st);
            let uniforms: Vec<(&str, Value)> = match name.as_str() {
                "drag" => vec![("k", Value::F32(k))],
                _ => vec![("frame.dt", Value::F32(dt)), ("frame.index", Value::U32(fidx))],
            };
            let b = dispatch(j, entry(lib, &e), &compiled.entries[&e], &mut s, &p, &uniforms, batch_size(j));
            let exp = sc.expect.iter().find(|(x, _)| x == name).unwrap().1;
            r.check(&format!("{name}: strategy"), st == exp, format!("{st:?} (expect {exp:?}), {} items, {b} batches", p.len(s.n)));
            match name.as_str() {
                "drag" => ref_drag(&mut want, k),
                "integrate" => ref_integrate(&mut want, dt),
                _ => ref_age(&mut want, fidx),
            }
        }
        let got = s.to_logical(&sc.w);
        let wrong = (0..n).filter(|&i| got.pos[i] != want.pos[i] || got.vel[i] != want.vel[i] || got.age[i] != want.age[i]).count();
        r.check("result == Rust reference (bit-exact)", wrong == 0, format!("{wrong} of {n} instances differ"));
    }

    // ---- 8. throughput of a generated Direct entry -------------------------------------------
    println!("[8] Throughput: generated integrate__Direct vs Rust AVX2 loop (1M slots, 1 thread)");
    let n = 1 << 20;
    let w = logical(n, |_| true, |_| false, |_| true, |_| true, |_| true);
    let mut s = Store::build(&w, Linear, Linear, Linear);
    let j = job("integrate");
    let e = codegen::entry_name(j, Direct);
    let (f, lay) = (entry(lib, &e), &compiled.entries[&e]);
    let unis = [("frame.dt", Value::F32(dt)), ("frame.index", Value::U32(0))];
    let reps = 50;
    let mut best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        for _ in 0..reps {
            dispatch(j, f, lay, &mut s, &Plan::Direct, &unis, 16384);
        }
        best = best.min(t.elapsed().as_secs_f64() * 1e9 / (reps * n) as f64);
    }
    let mut pos: Vec<F3> = w.pos.iter().map(|p| p.unwrap()).collect();
    let vel: Vec<F3> = w.vel.iter().map(|v| v.unwrap()).collect();
    #[target_feature(enable = "avx2,fma")]
    fn rust_integrate(pos: &mut [F3], vel: &[F3], dt: f32) {
        for (p, v) in pos.iter_mut().zip(vel) {
            p[0] += v[0] * dt;
            p[1] += v[1] * dt;
            p[2] += v[2] * dt;
        }
    }
    let mut rbest = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        for _ in 0..reps {
            for (pc, vc) in pos.chunks_mut(16384).zip(vel.chunks(16384)) {
                unsafe { rust_integrate(pc, vc, dt) };
            }
            std::hint::black_box(&pos[0]);
        }
        rbest = rbest.min(t.elapsed().as_secs_f64() * 1e9 / (reps * n) as f64);
    }
    println!("    generated: {best:.3} ns/slot   rust avx2: {rbest:.3} ns/slot   ({:.0}% of Rust)", 100.0 * rbest / best);
    r.check("generated per-slot job >= 80% of Rust", rbest / best >= 0.8, "");

    println!("\n{} passed, {} failed", r.pass, r.fail);
    std::process::exit(if r.fail == 0 { 0 } else { 1 });
}
