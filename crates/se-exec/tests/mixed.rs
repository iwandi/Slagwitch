//! M4a: mixed storage formats on the threaded runtime, bit-exact against a Rust reference.
//! Health and OnFire are Lookup1, Stunned is an optional LF1 component, rocks keep Transform in
//! Lookup1 and Velocity in LF1. Holes, component add/remove commands at sync points.
mod common;
use common::{F3, out_dir};
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{FrameStats, Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const K: f32 = 0.25;
const DT: f32 = 1.0 / 30.0;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/mixed")
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

fn module(test: &str) -> JobModule {
    let f = fabric();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data().join("jobs/mixed.slang")], cpu_features: host_cpu_features() };
    build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("build_jobs:\n{e}"))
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

/// Same world on any fabric: units with holes and optional components, rocks.
fn world(f: &mut Fabric) -> Vec<u32> {
    let mut ids = spawn(f, "unit", 12_000);
    ids.extend(spawn(f, "rock", 2_500));
    let (pos, vel, hp) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap(), f.field("Health.hp").unwrap());
    let (fire, stun, ticks) = (comp(f, "OnFire"), comp(f, "Stunned"), f.field("OnFire.ticks").unwrap());
    for &id in &ids {
        f.write(id, pos, [id as f32 * 0.5, 1.0f32, -(id as f32)]);
        f.write(id, vel, [1.0 + (id % 7) as f32, -2.0f32, 0.25 * (id % 4) as f32]);
        f.write(id, hp, 20.0 + (id % 80) as f32);
    }
    let unit = f.schema().find_pattern("unit").unwrap();
    for &id in &ids {
        if f.pattern_of(id) != unit {
            continue;
        }
        if id % 5 == 0 {
            f.add_component(f.handle(id), fire).unwrap();
            f.write(id, ticks, id);
        }
        if id % 3 == 0 && (6_000..8_000).contains(&id) {
            f.add_component(f.handle(id), stun).unwrap();
        }
    }
    let hole = |i: &u32| i % 11 == 4 && *i < 6_000;
    for &id in ids.iter().filter(|i| hole(i)) {
        f.despawn(f.handle(id)).unwrap();
    }
    ids.retain(|i| !hole(i));
    ids
}

/// Commands queued before frame `frame` (applied at that frame's first sync point).
fn commands(frame: u32, ids: &[u32]) -> Vec<(u32, bool)> {
    // (id, add?) OnFire toggles on a frame-dependent subset of units
    ids.iter()
        .copied()
        .filter(|id| *id < 12_000 && (id + frame).is_multiple_of(13))
        .map(|id| (id, (id / 13 + frame).is_multiple_of(2)))
        .collect()
}

fn ref_simulate(f: &mut Fabric, ids: &[u32]) {
    let (pos, vel, hp, max) = (
        f.field("Transform.pos").unwrap(),
        f.field("Velocity.linear").unwrap(),
        f.field("Health.hp").unwrap(),
        f.field("Health.max").unwrap(),
    );
    let (alive, stun) = (comp(f, "Alive"), comp(f, "Stunned"));
    for &id in ids {
        if f.has(id, alive) {
            let (h, m): (f32, f32) = (f.read(id, hp).unwrap(), f.read(id, max).unwrap());
            let s = 1.0 - K * (1.0 - h / m);
            let v: F3 = f.read(id, vel).unwrap();
            f.write(id, vel, [v[0] * s, v[1] * s, v[2] * s]);
        }
        if !f.has(id, stun) {
            let (p, v): (F3, F3) = (f.read(id, pos).unwrap(), f.read(id, vel).unwrap());
            f.write(id, pos, [p[0] + v[0] * DT, p[1] + v[1] * DT, p[2] + v[2] * DT]);
        }
    }
}

fn ref_late(f: &mut Fabric, ids: &[u32]) {
    let (rate, ticks, hp, t) =
        (f.field("OnFire.burn").unwrap(), f.field("OnFire.ticks").unwrap(), f.field("Health.hp").unwrap(), f.field("Stunned.t").unwrap());
    for &id in ids {
        if let Some(r) = f.read::<f32>(id, rate) {
            let h: f32 = f.read(id, hp).unwrap();
            f.write(id, hp, h - r);
            let k: u32 = f.read(id, ticks).unwrap();
            f.write(id, ticks, k + 1 + (id & 1));
        }
        if let Some(x) = f.read::<f32>(id, t) {
            f.write(id, t, x - DT);
        }
    }
}

fn apply(f: &mut Fabric, cmds: &[(u32, bool)]) {
    let fire = comp(f, "OnFire");
    for &(id, add) in cmds {
        let h = f.handle(id);
        if add {
            f.add_component(h, fire).unwrap();
        } else {
            f.remove_component(h, fire).unwrap();
        }
    }
}

fn runtime(m: &JobModule, threads: usize) -> Runtime {
    let mut ex = Executor::load(m.clone()).unwrap();
    let drag = ex.job_id("drag").unwrap();
    ex.set_uniform(drag, "k", K).unwrap();
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let opts = SolveOptions { phases: p.phases, ..Default::default() };
    Runtime::new(fabric(), ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false }).unwrap()
}

#[test]
fn mixed_formats_match_the_reference_bit_exactly() {
    let m = module("mixed_ref");
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 4;
    // reference: simulate, sync point (commands), late
    let mut reff = fabric();
    let rids = world(&mut reff);
    for frame in 0..frames {
        ref_simulate(&mut reff, &rids);
        apply(&mut reff, &commands(frame, &rids));
        ref_late(&mut reff, &rids);
    }
    reff.validate().unwrap();

    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads);
        let ids = world(rt.fabric_mut());
        assert_eq!(ids, rids);
        let fire = comp(rt.fabric(), "OnFire");
        let mut stats: Vec<FrameStats> = Vec::new();
        for frame in 0..frames {
            for (id, add) in commands(frame, &ids) {
                let h = rt.fabric().handle(id);
                if add {
                    rt.commands().add_component(h, fire);
                } else {
                    rt.commands().remove_component(h, fire);
                }
            }
            stats.push(rt.run_frame(DT).unwrap());
        }
        let s = stats[0];
        assert!(s.direct > 0 && s.masked > 0 && s.indexed > 0, "all three strategies ran: {s:?}");
        assert!(s.added > 0 && s.removed > 0, "{s:?}");
        assert_eq!(s.sync_points, 2);

        let f = rt.fabric();
        f.validate().unwrap();
        for name in ["Transform.pos", "Velocity.linear", "Health.hp", "OnFire.burn", "OnFire.ticks", "Stunned.t"] {
            let fr = f.field(name).unwrap();
            for &id in &ids {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
        assert_eq!(f.live(fire), reff.live(fire));
    }
}

#[test]
fn indexed_run_stats_and_lookup_only_jobs() {
    let m = module("mixed_stats");
    let mut ex = Executor::load(m).unwrap();
    let mut f = fabric();
    let ids = world(&mut f);
    let (burn, integrate, decay) = (ex.job_id("burn").unwrap(), ex.job_id("integrate").unwrap(), ex.job_id("stun_decay").unwrap());
    let fire = comp(&f, "OnFire");
    // burn touches only Lookup1 components: every batch Indexed, one item per OnFire instance
    let st = ex.run(burn, &mut f);
    assert_eq!(st.direct_batches + st.masked_batches, 0, "{st:?}");
    assert!(st.indexed_batches > 0);
    assert_eq!(st.indexed_items, f.live(fire));
    // stun_decay: optional LF1 only, never Indexed
    let st = ex.run(decay, &mut f);
    assert_eq!(st.indexed_batches, 0);
    assert!(st.masked_batches > 0);
    // integrate: units linear (Direct/Masked), rocks Indexed (Transform is Lookup1)
    let st = ex.run(integrate, &mut f);
    let rocks = ids.iter().filter(|&&id| f.pattern_of(id) == f.schema().find_pattern("rock").unwrap()).count() as u32;
    assert_eq!(st.indexed_items, rocks, "{st:?}");
    assert!(st.direct_batches + st.masked_batches > 0);
}
