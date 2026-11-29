//! Spike S2: job metadata from Slang reflection, and Direct/Masked/Indexed specializations.
//!
//! Pass criterion (06-roadmap S1 table): the glue can read access sets from reflection and
//! produce `Direct` / `Masked` / `Indexed` entries.
//!
//! Flow, mirroring spec 03-glue:
//!   reflection JSON -> JobInfo (attributes, access set, binding plan from offsets only)
//!   -> static ordering check (conflicts + [After])
//!   -> per scenario: choose strategy per job from storage formats and filters (03 §2.2)
//!   -> bind param blocks from reflection offsets -> dispatch -> compare with a Rust reference.
mod json;
mod reflect;

use reflect::{Access, JobInfo};
use std::collections::BTreeMap;
use std::ffi::c_void;

// ---------------------------------------------------------------------------
// Win32 + Slang CPU ABI (confirmed in S1)
// ---------------------------------------------------------------------------
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn GetLastError() -> u32;
}

#[repr(C)]
struct ComputeVaryingInput {
    start: [u32; 3],
    end: [u32; 3],
}
type ComputeFn = unsafe extern "C" fn(*mut ComputeVaryingInput, *mut c_void, *mut c_void);

struct Module {
    lib: *mut c_void,
}
impl Module {
    fn load(path: &str) -> Module {
        let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let lib = unsafe { LoadLibraryW(w.as_ptr()) };
        assert!(!lib.is_null(), "LoadLibraryW({path}) failed: {}", unsafe { GetLastError() });
        Module { lib }
    }
    fn entry(&self, name: &str) -> ComputeFn {
        let c = format!("{name}\0");
        let p = unsafe { GetProcAddress(self.lib, c.as_ptr()) };
        assert!(!p.is_null(), "missing export {name}");
        unsafe { std::mem::transmute::<*mut c_void, ComputeFn>(p) }
    }
}

/// Fixed-size, stack-resident parameter block written purely from reflection offsets.
#[repr(C, align(16))]
struct ParamBlock([u8; 512]);
impl ParamBlock {
    fn put<T: Copy>(&mut self, off: usize, v: T) {
        assert!(off + size_of::<T>() <= self.0.len());
        unsafe { (self.0.as_mut_ptr().add(off) as *mut T).write_unaligned(v) }
    }
    /// StructuredBuffer<T> = { T* data; size_t count; }
    fn buf(&mut self, off: usize, ptr: *const u8, count: usize) {
        self.put(off, ptr);
        self.put(off + 8, count);
    }
}

// ---------------------------------------------------------------------------
// Logical world (ground truth) and storage world (what the fabric would hold)
// ---------------------------------------------------------------------------
type F3 = [f32; 3];

#[derive(Clone, PartialEq, Debug)]
struct Logical {
    pos: Vec<Option<F3>>,
    vel: Vec<Option<F3>>,
    health: Vec<Option<(f32, f32)>>, // (hp, max)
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
    Lookup { keys: Vec<u32> }, // sorted
}

struct Comp {
    kind: Kind,
    fields: BTreeMap<String, (usize, Vec<u8>)>, // field -> (elem size, bytes)
}

struct Store {
    n: usize,
    comps: BTreeMap<String, Comp>,
}

fn bytes_of<T: Copy>(v: &[T]) -> Vec<u8> {
    let mut b = vec![0u8; size_of_val(v)];
    unsafe { std::ptr::copy_nonoverlapping(v.as_ptr() as *const u8, b.as_mut_ptr(), b.len()) };
    b
}
fn read<T: Copy>(b: &[u8], i: usize) -> T {
    unsafe { (b.as_ptr() as *const T).add(i).read_unaligned() }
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
    fn format(&self) -> Format {
        match self.kind {
            Kind::Linear { .. } => Format::Linear,
            Kind::Lookup { .. } => Format::Lookup,
        }
    }
    fn len(&self) -> usize {
        match &self.kind {
            Kind::Linear { present } => present.len(),
            Kind::Lookup { keys } => keys.len(),
        }
    }
}

/// Builds one component's storage from per-id optional values.
fn store_comp<T: Copy + Default>(fmt: Format, vals: &[Option<T>], split: &[(&str, fn(&T) -> Vec<u8>, usize)]) -> Comp {
    let (kind, items): (Kind, Vec<T>) = match fmt {
        Format::Linear => (
            Kind::Linear { present: vals.iter().map(Option::is_some).collect() },
            vals.iter().map(|v| v.unwrap_or_default()).collect(),
        ),
        Format::Lookup => {
            let keys: Vec<u32> = (0..vals.len() as u32).filter(|&i| vals[i as usize].is_some()).collect();
            let items = keys.iter().map(|&i| vals[i as usize].unwrap()).collect();
            (Kind::Lookup { keys }, items)
        }
    };
    let fields = split
        .iter()
        .map(|(name, f, size)| (name.to_string(), (*size, items.iter().flat_map(f).collect())))
        .collect();
    Comp { kind, fields }
}

fn tag(vals: &[bool]) -> Comp {
    Comp { kind: Kind::Linear { present: vals.to_vec() }, fields: BTreeMap::new() }
}

impl Store {
    fn build(w: &Logical, vel_fmt: Format, health_fmt: Format) -> Store {
        let mut comps = BTreeMap::new();
        comps.insert("Transform".into(), store_comp(Format::Linear, &w.pos, &[("pos", |p: &F3| bytes_of(p), 12)]));
        comps.insert("Velocity".into(), store_comp(vel_fmt, &w.vel, &[("linear", |v: &F3| bytes_of(v), 12)]));
        comps.insert(
            "Health".into(),
            store_comp(health_fmt, &w.health, &[
                ("hp", |h: &(f32, f32)| bytes_of(&[h.0]), 4),
                ("max", |h: &(f32, f32)| bytes_of(&[h.1]), 4),
            ]),
        );
        comps.insert("Alive".into(), tag(&w.alive));
        comps.insert("Frozen".into(), tag(&w.frozen));
        Store { n: w.alive.len(), comps }
    }

    /// Reads storage back into the logical form (presence is unchanged by these jobs).
    fn to_logical(&self, like: &Logical) -> Logical {
        let mut w = like.clone();
        let get = |c: &str, f: &str| &self.comps[c].fields[f].1;
        for id in 0..self.n as u32 {
            let i = id as usize;
            let t = &self.comps["Transform"];
            if t.has(id) {
                w.pos[i] = Some(read::<F3>(get("Transform", "pos"), t.slot(id) as usize));
            }
            let v = &self.comps["Velocity"];
            if v.has(id) {
                w.vel[i] = Some(read::<F3>(get("Velocity", "linear"), v.slot(id) as usize));
            }
            let h = &self.comps["Health"];
            if h.has(id) {
                let s = h.slot(id) as usize;
                w.health[i] = Some((read::<f32>(get("Health", "hp"), s), read::<f32>(get("Health", "max"), s)));
            }
        }
        w
    }
}

// ---------------------------------------------------------------------------
// Rust reference semantics of the two jobs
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

// ---------------------------------------------------------------------------
// Glue stand-in: strategy choice (03-glue §2.2) and dispatch
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Strategy {
    Direct,
    Masked,
    Indexed,
}
const STRATEGIES: [Strategy; 3] = [Strategy::Direct, Strategy::Masked, Strategy::Indexed];

enum Plan {
    Direct,
    Masked { bits: Vec<u32> },
    Indexed { ids: Vec<u32>, idx: BTreeMap<String, Vec<u32>> },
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

fn plan(job: &JobInfo, s: &Store) -> Plan {
    let req = job.required_components();
    let lookups: Vec<&String> = req.iter().filter(|c| s.comps[*c].format() == Format::Lookup).collect();
    let excluded = |id: u32| job.without.iter().any(|c| s.comps[c].has(id));

    if lookups.is_empty() {
        let active: Vec<bool> = (0..s.n as u32).map(|id| req.iter().all(|c| s.comps[c].has(id)) && !excluded(id)).collect();
        if active.iter().all(|&a| a) {
            return Plan::Direct;
        }
        let mut bits = vec![0u32; s.n.div_ceil(32)];
        for (i, _) in active.iter().enumerate().filter(|(_, a)| **a) {
            bits[i / 32] |= 1 << (i % 32);
        }
        return Plan::Masked { bits };
    }
    // Driver = sparsest lookup stream; every other required component is resolved per id.
    let driver = lookups.iter().min_by_key(|c| s.comps[**c].len()).unwrap();
    let Kind::Lookup { keys } = &s.comps[*driver].kind else { unreachable!() };
    let ids: Vec<u32> = keys.iter().copied().filter(|&id| req.iter().all(|c| s.comps[c].has(id)) && !excluded(id)).collect();
    let mut idx = BTreeMap::new();
    for c in job.columns.iter().map(|c| c.component().to_string()) {
        idx.entry(c.clone()).or_insert_with(|| ids.iter().map(|&id| s.comps[&c].slot(id)).collect());
    }
    Plan::Indexed { ids, idx }
}

enum Uniform {
    F32(f32),
    U32(u32),
}

fn batch_size(job: &JobInfo) -> usize {
    let target = job.batch_bytes.unwrap_or(16 * 1024);
    (target / job.bytes_per_slot().max(1)).clamp(64, 16384) / 64 * 64
}

/// Dispatches `job` over the planned items. Returns the number of batches.
fn dispatch(job: &JobInfo, f: ComputeFn, s: &mut Store, plan: &Plan, uniforms: &[(&str, Uniform)]) -> usize {
    assert!(job.params_size <= 512, "param block too small");
    let total = plan.len(s.n);
    let bs = batch_size(job);
    let mut globals = [0u8; 16];
    let mut batches = 0;
    let mut start = 0;
    while start < total {
        let len = bs.min(total - start);
        let mut pb = ParamBlock([0; 512]);
        pb.put(job.batch.count_off, len as u32);
        pb.put(job.batch.id_start_off, if matches!(plan, Plan::Indexed { .. }) { 0 } else { start as u32 });
        if let (Plan::Masked { bits }, Some(off)) = (plan, job.batch.mask_off) {
            // batch starts are multiples of 64, so mask words slice cleanly
            pb.buf(off, bits[start / 32..].as_ptr() as *const u8, len.div_ceil(32));
        }
        for col in &job.columns {
            let comp = s.comps.get_mut(col.component()).unwrap();
            let fname = col.field.split('.').nth(1).unwrap();
            let (esz, bytes) = comp.fields.get_mut(fname).unwrap_or_else(|| panic!("no field {}", col.field));
            assert_eq!(*esz, col.elem_size, "{}: schema/kernel element size mismatch", col.field);
            match plan {
                Plan::Indexed { idx, .. } => {
                    pb.buf(col.data_off, bytes.as_mut_ptr(), bytes.len() / *esz);
                    let ix = &idx[col.component()][start..start + len];
                    pb.buf(col.idx_off.expect("Indexed view without idx"), ix.as_ptr() as *const u8, len);
                }
                _ => pb.buf(col.data_off, unsafe { bytes.as_mut_ptr().add(start * *esz) }, len),
            }
        }
        for (name, v) in uniforms {
            let (uname, fname) = name.split_once('.').map_or((*name, None), |(a, b)| (a, Some(b)));
            let u = job.uniforms.iter().find(|u| u.name == uname).unwrap_or_else(|| panic!("{}: no uniform {uname}", job.name));
            let off = match fname {
                Some(fname) => u.fields.iter().find(|(n, _)| n == fname).map(|(_, o)| *o).expect("uniform field"),
                None => u.off,
            };
            match v {
                Uniform::F32(x) => pb.put(off, *x),
                Uniform::U32(x) => pb.put(off, *x),
            }
        }
        let mut vi = ComputeVaryingInput { start: [0; 3], end: [(len as u32).div_ceil(job.group_size), 1, 1] };
        unsafe { f(&mut vi, pb.0.as_mut_ptr() as *mut c_void, globals.as_mut_ptr() as *mut c_void) };
        batches += 1;
        start += len;
    }
    batches
}

// ---------------------------------------------------------------------------
// Static ordering (03-glue §4.1, reduced): conflicts must be ordered by [After]
// ---------------------------------------------------------------------------
fn order(jobs: &[JobInfo]) -> Result<Vec<String>, String> {
    for (i, a) in jobs.iter().enumerate() {
        for b in &jobs[i + 1..] {
            if a.phase != b.phase {
                continue;
            }
            let (sa, sb) = (a.access_set(), b.access_set());
            let conflict = sa.iter().find(|(fa, xa)| {
                sb.iter().any(|(fb, xb)| fa == fb && (*xa == Access::ReadWrite || *xb == Access::ReadWrite))
            });
            if let Some((field, _)) = conflict {
                let ordered = a.after.contains(&b.name) || b.after.contains(&a.name);
                if !ordered {
                    return Err(format!("ambiguity: {} and {} conflict on {field} without ordering", a.name, b.name));
                }
                println!("    conflict {} <-> {} on {field}: ordered by [After]", a.name, b.name);
            }
        }
    }
    // Kahn sort over [After] edges.
    let mut done: Vec<String> = Vec::new();
    while done.len() < jobs.len() {
        let next = jobs
            .iter()
            .find(|j| !done.contains(&j.name) && j.after.iter().all(|d| done.contains(d) || !jobs.iter().any(|x| &x.name == d)))
            .ok_or("cycle in [After] graph")?;
        done.push(next.name.clone());
    }
    Ok(done)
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
            self.pass += 1
        } else {
            self.fail += 1
        }
        println!("  {}  {name}  {}", if ok { "PASS" } else { "FAIL" }, detail.as_ref());
    }
}

fn logical(n: usize, alive: impl Fn(usize) -> bool, frozen: impl Fn(usize) -> bool, has_vel: impl Fn(usize) -> bool, has_hp: impl Fn(usize) -> bool) -> Logical {
    Logical {
        pos: (0..n).map(|i| Some([i as f32, -(i as f32) * 0.5, 7.0])).collect(),
        vel: (0..n).map(|i| has_vel(i).then(|| [1.0 + (i % 5) as f32, 2.0, -0.5 * (i % 3) as f32])).collect(),
        health: (0..n).map(|i| has_hp(i).then(|| (10.0 + (i % 90) as f32, 100.0))).collect(),
        alive: (0..n).map(alive).collect(),
        frozen: (0..n).map(frozen).collect(),
    }
}

struct Scenario {
    name: &'static str,
    world: Logical,
    vel_fmt: Format,
    health_fmt: Format,
    expect: [(&'static str, Strategy); 2],
}

fn main() {
    let out = env!("S2_OUT");
    let mut r = Report::default();
    println!("Spike S2 — reflection-driven jobs\n  build dir: {out}\n");

    // ---- 1. Reflection -> JobInfo for every strategy --------------------------------------
    println!("[1] Reflection per strategy");
    let mut infos: BTreeMap<Strategy, Vec<JobInfo>> = BTreeMap::new();
    let mut mods: BTreeMap<Strategy, Module> = BTreeMap::new();
    for s in STRATEGIES {
        let text = std::fs::read_to_string(format!("{out}/jobs_{s:?}.json")).expect("reflection json");
        let jobs = reflect::parse_module(&json::parse(&text).expect("valid json")).expect("reflection parse");
        r.check(&format!("{s:?}: entries found"), jobs.len() == 2, jobs.iter().map(|j| j.entry.as_str()).collect::<Vec<_>>().join(", "));
        infos.insert(s, jobs);
        mods.insert(s, Module::load(&format!("{out}/jobs_{s:?}.dll")));
    }
    let find = |s: Strategy, name: &str| infos[&s].iter().find(|j| j.name == name).unwrap().clone();

    // ---- 2. Attributes -------------------------------------------------------------------
    println!("[2] Job attributes from [Job]/[Phase]/[With]/[Without]/[After]/[BatchBytes]");
    let ig = find(Strategy::Direct, "integrate");
    let dr = find(Strategy::Direct, "drag");
    r.check("integrate: phase", ig.phase == "simulate", &ig.phase);
    r.check("integrate: with/without", ig.with == ["Alive"] && ig.without == ["Frozen"], format!("{:?} / {:?}", ig.with, ig.without));
    r.check("integrate: after", ig.after == ["drag"], format!("{:?}", ig.after));
    r.check("integrate: batch bytes", ig.batch_bytes == Some(32768), format!("{:?}", ig.batch_bytes));
    r.check("integrate: numthreads", ig.group_size == 64, format!("{}", ig.group_size));
    r.check("drag: phase + with", dr.phase == "simulate" && dr.with == ["Alive"] && dr.without.is_empty(), format!("{} {:?}", dr.phase, dr.with));

    // ---- 3. Access sets ------------------------------------------------------------------
    println!("[3] Access sets (field level, from buffer access + [Field] / component view names)");
    let want_ig = vec![("Transform.pos".to_string(), Access::ReadWrite), ("Velocity.linear".to_string(), Access::Read)];
    let want_dr = vec![
        ("Health.hp".to_string(), Access::Read),
        ("Health.max".to_string(), Access::Read),
        ("Velocity.linear".to_string(), Access::ReadWrite),
    ];
    r.check("integrate access set (field-level params)", ig.access_set() == want_ig, format!("{:?}", ig.access_set()));
    r.check("drag access set (component views)", dr.access_set() == want_dr, format!("{:?}", dr.access_set()));
    for s in [Strategy::Masked, Strategy::Indexed] {
        let same = find(s, "integrate").access_set() == want_ig && find(s, "drag").access_set() == want_dr;
        r.check(&format!("{s:?}: access sets identical to Direct"), same, "");
    }

    // ---- 4. Binding plans differ per strategy as expected --------------------------------
    println!("[4] Binding plans (offsets straight from reflection)");
    for s in STRATEGIES {
        for name in ["integrate", "drag"] {
            let j = find(s, name);
            let cols: Vec<String> = j
                .columns
                .iter()
                .map(|c| format!("{}@{}{}", c.field, c.data_off, c.idx_off.map(|o| format!("+idx@{o}")).unwrap_or_default()))
                .collect();
            println!("    {s:<8?} {name:<9} size {:>3}  batch.count@{} mask@{:?}  {}", j.params_size, j.batch.count_off, j.batch.mask_off, cols.join("  "));
        }
        let all = infos[&s].iter();
        let ok = match s {
            Strategy::Direct => all.clone().all(|j| j.batch.mask_off.is_none() && j.columns.iter().all(|c| c.idx_off.is_none())),
            Strategy::Masked => all.clone().all(|j| j.batch.mask_off.is_some() && j.columns.iter().all(|c| c.idx_off.is_none())),
            Strategy::Indexed => all.clone().all(|j| j.batch.mask_off.is_none() && j.columns.iter().all(|c| c.idx_off.is_some())),
        };
        r.check(&format!("{s:?}: mask/index bindings present exactly where expected"), ok, "");
    }

    // ---- 5. Static ordering ------------------------------------------------------------
    println!("[5] Static ordering from access sets + [After]");
    let ord = order(&infos[&Strategy::Direct]);
    r.check("drag before integrate", ord.as_deref() == Ok(&["drag".to_string(), "integrate".to_string()][..]), format!("{ord:?}"));
    let mut unordered = infos[&Strategy::Direct].clone();
    unordered.iter_mut().for_each(|j| j.after.clear());
    let amb = order(&unordered);
    r.check("missing [After] is reported as ambiguity", amb.is_err(), amb.err().unwrap_or_default());

    // ---- 6. Scenarios: choose strategy, bind, run, compare -----------------------------
    let n = 10_000;
    let scenarios = [
        Scenario {
            name: "all linear, all alive",
            world: logical(n, |_| true, |_| false, |_| true, |_| true),
            vel_fmt: Format::Linear,
            health_fmt: Format::Linear,
            expect: [("drag", Strategy::Direct), ("integrate", Strategy::Direct)],
        },
        Scenario {
            name: "all linear, holes (Alive/Frozen)",
            world: logical(n, |i| i % 5 != 0, |i| i % 7 == 0, |_| true, |_| true),
            vel_fmt: Format::Linear,
            health_fmt: Format::Linear,
            expect: [("drag", Strategy::Masked), ("integrate", Strategy::Masked)],
        },
        Scenario {
            name: "Health sparse (lookup), Velocity linear",
            world: logical(n, |i| i % 11 != 0, |i| i % 13 == 0, |_| true, |i| i % 3 == 0),
            vel_fmt: Format::Linear,
            health_fmt: Format::Lookup,
            expect: [("drag", Strategy::Indexed), ("integrate", Strategy::Masked)],
        },
        Scenario {
            name: "Velocity + Health sparse (lookup)",
            world: logical(n, |i| i % 11 != 0, |i| i % 13 == 0, |i| i % 2 == 0, |i| i % 3 == 0),
            vel_fmt: Format::Lookup,
            health_fmt: Format::Lookup,
            expect: [("drag", Strategy::Indexed), ("integrate", Strategy::Indexed)],
        },
    ];

    let job_order = ord.unwrap_or_default();
    let (k, dt) = (0.3f32, 1.0f32 / 60.0);
    for (si, sc) in scenarios.iter().enumerate() {
        println!("[{}] Scenario: {}", 6 + si, sc.name);
        let mut store = Store::build(&sc.world, sc.vel_fmt, sc.health_fmt);
        let mut want = sc.world.clone();
        for name in &job_order {
            // Plan with the strategy-independent JobInfo, then bind with that strategy's layout.
            let strategy = plan(&find(Strategy::Direct, name), &store).strategy();
            let info = find(strategy, name);
            let p = plan(&info, &store);
            let f = mods[&strategy].entry(&info.entry);
            let uniforms: Vec<(&str, Uniform)> = match name.as_str() {
                "drag" => vec![("k", Uniform::F32(k))],
                _ => vec![("frame.dt", Uniform::F32(dt)), ("frame.frame_index", Uniform::U32(1))],
            };
            let batches = dispatch(&info, f, &mut store, &p, &uniforms);
            let expect = sc.expect.iter().find(|(j, _)| j == name).unwrap().1;
            r.check(&format!("{name}: strategy"), strategy == expect,
                format!("{strategy:?} (expect {expect:?}), {} items in {batches} batches of <= {}", p.len(store.n), batch_size(&info)));
            match name.as_str() {
                "drag" => ref_drag(&mut want, k),
                _ => ref_integrate(&mut want, dt),
            }
        }
        let got = store.to_logical(&sc.world);
        let wrong = (0..n).filter(|&i| got.pos[i] != want.pos[i] || got.vel[i] != want.vel[i]).count();
        r.check("result == Rust reference (bit-exact)", wrong == 0, format!("{wrong} of {n} instances differ"));
    }

    println!("\n{} passed, {} failed", r.pass, r.fail);
    std::process::exit(if r.fail == 0 { 0 } else { 1 });
}
