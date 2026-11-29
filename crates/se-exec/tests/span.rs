//! M4e: Span<T> / RWSpan<T> over LinearN components, bit-exact against a Rust reference.
//! Cars (4 wheels), trucks (6) and bikes (Linear1: a one-element span) run the same jobs;
//! crates have a counted inventory (only `used` elements are visible) and Mass in Lookup1
//! blocks, so `weigh` runs Indexed.
mod common;
use common::{F3, out_dir};
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const DT: f32 = 1.0 / 30.0;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/span")
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

fn build(test: &str, file: &str) -> Result<JobModule, String> {
    let f = fabric();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data().join(file)], cpu_features: host_cpu_features() };
    build_jobs(&f.schema(), &opts)
}

fn runtime(m: &JobModule, threads: usize) -> Runtime {
    let ex = Executor::load(m.clone()).unwrap();
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let opts = SolveOptions { phases: p.phases, ..Default::default() };
    Runtime::new(fabric(), ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false }).unwrap()
}

fn comp(f: &Fabric, n: &str) -> u32 {
    f.schema().find_component(n).unwrap()
}

fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

fn with(f: &Fabric, c: &str) -> Vec<u32> {
    let c = comp(f, c);
    (0..f.id_page_end() << se_fabric::PAGE_BITS).filter(|&id| f.has(id, c)).collect()
}

fn world(f: &mut Fabric) {
    let mut vehicles = spawn(f, "car", 1_000);
    vehicles.extend(spawn(f, "truck", 700));
    vehicles.extend(spawn(f, "bike", 900));
    let crates = spawn(f, "crate", 1_500);
    let (pos, angle, speed) = (f.field("Transform.pos").unwrap(), f.field("Wheels.angle").unwrap(), f.field("Wheels.speed").unwrap());
    let wheels = comp(f, "Wheels");
    for &id in &vehicles {
        f.write(id, pos, [id as f32, 0.0f32, 1.0]);
        for k in 0..f.repeat_of(id, wheels).unwrap() {
            f.write_at(id, angle, k, (id % 10) as f32 * 0.1);
            f.write_at(id, speed, k, 1.0 + (id % 3) as f32 + k as f32 * 0.5);
        }
    }
    let (inv, item, qty) = (comp(f, "Inventory"), f.field("Inventory.item").unwrap(), f.field("Inventory.qty").unwrap());
    for &id in crates.iter().filter(|id| *id % 3 != 0) {
        f.add_component(f.handle(id), inv).unwrap();
        for k in 0..8 {
            f.write_at(id, item, k, id * 10 + k);
            f.write_at(id, qty, k, ((id + k) % 50) as u16);
        }
        f.set_count(id, inv, id % 9);
    }
}

/// Host edits between frames (same on both fabrics): inventories fill and empty.
fn edit(f: &mut Fabric, frame: u32) {
    let inv = comp(f, "Inventory");
    for id in with(f, "Inventory") {
        if (id + frame).is_multiple_of(7) {
            let n = f.count(id, inv).unwrap();
            f.set_count(id, inv, (n + 3) % 9);
        }
    }
}

fn ref_frame(f: &mut Fabric) {
    let (pos, angle, speed, kg) = (
        f.field("Transform.pos").unwrap(),
        f.field("Wheels.angle").unwrap(),
        f.field("Wheels.speed").unwrap(),
        f.field("Mass.kg").unwrap(),
    );
    let (item, qty) = (f.field("Inventory.item").unwrap(), f.field("Inventory.qty").unwrap());
    let (wheels, inv) = (comp(f, "Wheels"), comp(f, "Inventory"));
    for id in with(f, "Wheels") {
        let n = f.repeat_of(id, wheels).unwrap();
        let mut s = 0.0f32;
        for k in 0..n {
            let (a, v): (f32, f32) = (f.read_at(id, angle, k).unwrap(), f.read_at(id, speed, k).unwrap());
            f.write_at(id, angle, k, a + v * DT);
            s += v;
        }
        let p: F3 = f.read(id, pos).unwrap();
        f.write(id, pos, [p[0] + s / n as f32 * DT, p[1], p[2]]);
    }
    for id in with(f, "Inventory") {
        let mut total = 1.0f32;
        for k in 0..f.count(id, inv).unwrap() {
            total += f.read_at::<u16>(id, qty, k).unwrap() as f32 * 0.5;
            let it: u32 = f.read_at(id, item, k).unwrap();
            f.write_at(id, item, k, it + 1);
        }
        f.write(id, kg, total);
    }
}

#[test]
fn spans_match_the_reference_bit_exactly() {
    let m = build("span_ref", "jobs/vehicles.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 6;
    let mut reff = fabric();
    world(&mut reff);
    for frame in 0..frames {
        edit(&mut reff, frame);
        ref_frame(&mut reff);
    }
    reff.validate().unwrap();

    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads);
        world(rt.fabric_mut());
        for frame in 0..frames {
            edit(rt.fabric_mut(), frame);
            let s = rt.run_frame(DT).unwrap();
            assert!(s.indexed > 0 && s.direct + s.masked > 0, "{s:?}");
        }
        let f = rt.fabric();
        f.validate().unwrap();
        let inv = comp(f, "Inventory");
        for name in ["Transform.pos", "Wheels.angle", "Wheels.speed", "Mass.kg", "Inventory.item", "Inventory.qty"] {
            let fr = f.field(name).unwrap();
            for id in with(f, "Transform") {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
        for id in with(f, "Inventory") {
            assert_eq!(f.count(id, inv), reff.count(id, inv));
        }
    }
}

#[test]
fn spans_see_the_pattern_repeat_and_used_count() {
    let m = build("span_shape", "jobs/vehicles.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let mut rt = runtime(&m, 1);
    world(rt.fabric_mut());
    rt.run_frame(DT).unwrap();
    let f = rt.fabric();
    let (angle, item, inv) = (f.field("Wheels.angle").unwrap(), f.field("Inventory.item").unwrap(), comp(f, "Inventory"));
    let truck = f.schema().find_pattern("truck").unwrap();
    let id = with(f, "Wheels").into_iter().find(|&id| f.pattern_of(id) == truck && id % 10 == 3).unwrap();
    // every one of the six wheels turned by its own speed
    let a: [f32; 6] = f.read(id, angle).unwrap();
    for (k, &x) in a.iter().enumerate() {
        assert_eq!(x, 0.3 + (1.0 + (id % 3) as f32 + k as f32 * 0.5) * DT, "wheel {k}");
    }
    // a crate with 4 used items: only those were bumped
    let c = with(f, "Inventory").into_iter().find(|&id| f.count(id, inv) == Some(4)).unwrap();
    let items: [u32; 8] = f.read(c, item).unwrap();
    for (k, &x) in items.iter().enumerate() {
        assert_eq!(x, c * 10 + k as u32 + (k < 4) as u32, "item {k}");
    }
}

#[test]
fn single_value_fields_of_linear_n_components_are_rejected() {
    let e = build("span_field", "bad/field.slang").err().expect("must not build");
    assert!(e.contains("\"Wheels.angle\" is LinearN in pattern \"car\"; bind it with [Span(\"Wheels.angle\")] Span<float>"), "{e}");
}
