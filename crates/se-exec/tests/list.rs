//! M4f: LookupN lists from Slang: spans over each instance's list, list commands (push_value,
//! remove_at, clear) through WorldCommands. Bit-exact against a Rust reference.
mod common;
use common::out_dir;
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const DT: f32 = 1.0 / 10.0;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/list")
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

fn push(f: &mut Fabric, id: u32, kind: u16, t: f32, power: f32) {
    let buffs = comp(f, "Buffs");
    let k = f.list_push(id, buffs).unwrap().unwrap();
    let (fk, ft, fp) = (f.field("Buffs.kind").unwrap(), f.field("Buffs.t").unwrap(), f.field("Buffs.power").unwrap());
    f.write_at(id, fk, k, kind);
    f.write_at(id, ft, k, t);
    f.write_at(id, fp, k, power);
}

fn world(f: &mut Fabric) {
    let units = spawn(f, "unit", 2_000);
    let tanks = spawn(f, "tank", 700);
    let buffs = comp(f, "Buffs");
    for &id in tanks.iter().filter(|id| *id % 2 == 0) {
        f.add_component(f.handle(id), buffs).unwrap();
    }
    for &id in units.iter().chain(tanks.iter().filter(|id| *id % 2 == 0)) {
        for k in 0..id % 5 {
            push(f, id, k as u16, 0.15 * (k + 1) as f32, 1.0 + k as f32);
        }
    }
}

/// Host between frames (same on both fabrics): damage, tanks gain and lose their list.
fn host(f: &mut Fabric, frame: u32) {
    let (hp, buffs) = (f.field("Health.hp").unwrap(), comp(f, "Buffs"));
    let tank = f.schema().find_pattern("tank").unwrap();
    for id in with(f, "Health") {
        let h: f32 = f.read(id, hp).unwrap();
        f.write(id, hp, h - (id % 7) as f32 * 3.0);
        if f.pattern_of(id) == tank {
            if (id + frame).is_multiple_of(9) && !f.has(id, buffs) {
                f.add_component(f.handle(id), buffs).unwrap();
            } else if (id + frame).is_multiple_of(13) && f.has(id, buffs) {
                f.remove_component(f.handle(id), buffs).unwrap();
            }
        }
    }
}

fn ref_frame(f: &mut Fabric) {
    let (hp, ft, fp) = (f.field("Health.hp").unwrap(), f.field("Buffs.t").unwrap(), f.field("Buffs.power").unwrap());
    let buffs = comp(f, "Buffs");
    let ids = with(f, "Buffs");
    // simulate: tick
    for &id in &ids {
        let mut h: f32 = f.read(id, hp).unwrap();
        for k in 0..f.count(id, buffs).unwrap() {
            let (t, p): (f32, f32) = (f.read_at(id, ft, k).unwrap(), f.read_at(id, fp, k).unwrap());
            h += p * DT;
            f.write_at(id, ft, k, t - DT);
        }
        f.write(id, hp, h);
    }
    // late: expire (each instance's commands touch only its own list, applied in order)
    for &id in &ids {
        let n = f.count(id, buffs).unwrap();
        let h: f32 = f.read(id, hp).unwrap();
        if n >= 6 {
            f.list_clear(id, buffs);
            continue;
        }
        let expired: Vec<u32> = (0..n).rev().filter(|&k| f.read_at::<f32>(id, ft, k).unwrap() <= 0.0).collect();
        for k in expired {
            f.list_remove(id, buffs, k);
        }
        if h < 60.0 && n < 3 {
            push(f, id, (id % 4) as u16, 0.5, 30.0);
        }
    }
}

#[test]
fn lists_match_the_reference_bit_exactly() {
    let m = build("list_ref", "jobs/buffs.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 10;
    let mut reff = fabric();
    world(&mut reff);
    for frame in 0..frames {
        host(&mut reff, frame);
        ref_frame(&mut reff);
    }
    reff.validate().unwrap();
    let buffs = comp(&reff, "Buffs");
    let lens: Vec<u32> = with(&reff, "Buffs").iter().map(|&id| reff.count(id, buffs).unwrap()).collect();
    assert!(lens.contains(&0) && lens.iter().any(|&n| n >= 3), "lists of many lengths: {:?}", &lens[..20]);

    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads);
        world(rt.fabric_mut());
        let mut ops = 0;
        for frame in 0..frames {
            host(rt.fabric_mut(), frame);
            let s = rt.run_frame(DT).unwrap();
            assert_eq!(s.world_overflow, 0);
            assert!(s.indexed > 0 && s.direct + s.masked == 0, "lists always run Indexed: {s:?}");
            ops += s.list_ops;
        }
        assert!(ops > 1_000, "list ops {ops}");
        let f = rt.fabric();
        f.validate().unwrap();
        assert_eq!(with(f, "Buffs"), with(&reff, "Buffs"));
        for name in ["Health.hp", "Buffs.kind", "Buffs.t", "Buffs.power"] {
            let fr = f.field(name).unwrap();
            for id in with(f, "Health") {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
    }
}

#[test]
fn single_value_fields_of_lists_are_rejected() {
    let e = build("list_field", "bad/field.slang").err().expect("must not build");
    assert!(e.contains("\"Buffs.t\" is LookupN in pattern \"tank\"; bind it with [Span(\"Buffs.t\")] Span<float>"), "{e}");
}
