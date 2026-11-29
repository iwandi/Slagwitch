//! M4b: `Lookup<C>` random reads by handle from Slang, bit-exact against a Rust reference.
//! Hunters hold `Target.h` handles to prey (Transform LF1, Health Lookup1), beacons (all
//! Lookup1, mixed scalar widths), other hunters, null, unmapped and wrong-generation handles.
//! Prey are despawned and respawned every frame, so ids are reused with new generations and
//! old handles must go stale.
mod common;
use common::{F3, out_dir};
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::{Fabric, Handle};
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const GAIN: f32 = 0.125;
const DT: f32 = 1.0 / 30.0;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/lookup")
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

fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

fn ids_of(f: &Fabric, pattern: &str) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    (0..f.id_page_end() << se_fabric::PAGE_BITS).filter(|&id| f.pattern_of(id) == p).collect()
}

/// Same world on any fabric.
fn world(f: &mut Fabric) {
    let hunters = spawn(f, "hunter", 3_000);
    let prey = spawn(f, "prey", 2_000);
    let beacons = spawn(f, "beacon", 600);
    let (pos, vel, hp) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap(), f.field("Health.hp").unwrap());
    let (target, kind, weight, offset) = (
        f.field("Target.h").unwrap(),
        f.field("Beacon.kind").unwrap(),
        f.field("Beacon.weight").unwrap(),
        f.field("Beacon.offset").unwrap(),
    );
    for &id in hunters.iter().chain(&prey).chain(&beacons) {
        f.write(id, pos, [id as f32 * 0.25, (id % 13) as f32, -(id as f32) * 0.5]);
        f.write(id, vel, [1.0 + (id % 5) as f32, 0.5f32, -0.25 * (id % 3) as f32]);
    }
    for &id in &prey {
        f.write(id, hp, 10.0 + (id % 90) as f32);
    }
    for &id in &beacons {
        f.write(id, kind, (id % 9) as u16);
        f.write(id, weight, 0.5 + (id % 4) as f64 * 0.25);
        f.write(id, offset, [(id % 5) as f32, 1.0f32, -((id % 3) as f32)]);
    }
    for (i, &id) in hunters.iter().enumerate() {
        let h = match i % 6 {
            0 => f.handle(prey[i % prey.len()]),
            1 => f.handle(beacons[i % beacons.len()]),
            2 => f.handle(hunters[(i * 7 + 1) % hunters.len()]),
            3 => Handle::NULL,
            4 => Handle::new(0x00FF_FF00 + i as u32 % 256, 0), // unmapped id page
            _ => {
                let p = prey[(i * 3) % prey.len()];
                Handle::new(p, f.generation_of(p) + 1) // a generation that does not exist yet
            }
        };
        f.write(id, target, h.0);
    }
}

/// Prey despawned before `frame` (its first sync point); as many are spawned back.
fn despawns(f: &Fabric, frame: u32) -> Vec<Handle> {
    ids_of(f, "prey").into_iter().filter(|id| (id + frame).is_multiple_of(7)).map(|id| f.handle(id)).collect()
}

fn ref_move(f: &mut Fabric) {
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    for id in ids_of(f, "hunter").into_iter().chain(ids_of(f, "prey")) {
        let (p, v): (F3, F3) = (f.read(id, pos).unwrap(), f.read(id, vel).unwrap());
        f.write(id, pos, [p[0] + v[0] * DT, p[1] + v[1] * DT, p[2] + v[2] * DT]);
    }
}

fn ref_seek(f: &mut Fabric) {
    let (pos, vel, hp, max, target) = (
        f.field("Transform.pos").unwrap(),
        f.field("Velocity.linear").unwrap(),
        f.field("Health.hp").unwrap(),
        f.field("Health.max").unwrap(),
        f.field("Target.h").unwrap(),
    );
    let (kind, weight, offset) = (f.field("Beacon.kind").unwrap(), f.field("Beacon.weight").unwrap(), f.field("Beacon.offset").unwrap());
    for id in ids_of(f, "hunter") {
        let h = Handle(f.read::<u64>(id, target).unwrap());
        let (p, v): (F3, F3) = (f.read(id, pos).unwrap(), f.read(id, vel).unwrap());
        let alive = f.is_alive(h);
        let t = h.id();
        let nv = match f.read::<F3>(t, pos).filter(|_| alive) {
            Some(tp) => {
                let mut d = [tp[0] - p[0], tp[1] - p[1], tp[2] - p[2]];
                if let (Some(a), Some(m)) = (f.read::<f32>(t, hp), f.read::<f32>(t, max)) {
                    let s = a / m;
                    d = [d[0] * s, d[1] * s, d[2] * s];
                }
                if let Some(k) = f.read::<u16>(t, kind) {
                    let w = f.read::<f64>(t, weight).unwrap() as f32;
                    let o: F3 = f.read(t, offset).unwrap();
                    let k = k as f32;
                    d = [d[0] * w + o[0] * k, d[1] * w + o[1] * k, d[2] * w + o[2] * k];
                }
                [v[0] * 0.5 + d[0] * GAIN, v[1] * 0.5 + d[1] * GAIN, v[2] * 0.5 + d[2] * GAIN]
            }
            None => [v[0] * 0.25, v[1] * 0.25, v[2] * 0.25],
        };
        f.write(id, vel, nv);
    }
}

fn ref_bite(f: &mut Fabric) {
    let hp = f.field("Health.hp").unwrap();
    for id in ids_of(f, "prey") {
        let h: f32 = f.read(id, hp).unwrap();
        f.write(id, hp, h - (1.0 + (id & 3) as f32));
    }
}

fn runtime(m: &JobModule, threads: usize) -> Result<Runtime, Vec<String>> {
    let mut ex = Executor::load(m.clone()).unwrap();
    if let Ok(seek) = ex.job_id("seek") {
        ex.set_uniform(seek, "gain", GAIN).unwrap();
    }
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let opts = SolveOptions { phases: p.phases, ..Default::default() };
    Runtime::new(fabric(), ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false })
}

#[test]
fn lookups_match_the_reference_bit_exactly() {
    let m = build("lookup_ref", "jobs/hunt.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let prey = |f: &Fabric| f.schema().find_pattern("prey").unwrap();
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 5;

    let mut reff = fabric();
    world(&mut reff);
    for frame in 0..frames {
        let gone = despawns(&reff, frame);
        ref_move(&mut reff);
        for &h in &gone {
            reff.despawn(h).unwrap();
        }
        let p = prey(&reff);
        reff.spawn(p, gone.len() as u32, |_| {}).unwrap();
        ref_seek(&mut reff);
        ref_bite(&mut reff);
    }
    reff.validate().unwrap();

    // the world exercises every path: stale handles whose id was reused by a new instance
    let target = reff.field("Target.h").unwrap();
    let reused = ids_of(&reff, "hunter")
        .into_iter()
        .map(|id| Handle(reff.read::<u64>(id, target).unwrap()))
        .filter(|h| !reff.is_alive(*h) && reff.pattern_of(h.id()) == prey(&reff))
        .count();
    assert!(reused > 100, "stale handles to reused ids: {reused}");

    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads).unwrap();
        world(rt.fabric_mut());
        for frame in 0..frames {
            let gone = despawns(rt.fabric(), frame);
            let p = prey(rt.fabric());
            for &h in &gone {
                rt.commands().despawn(h);
            }
            rt.commands().spawn(p, gone.len() as u32);
            let s = rt.run_frame(DT).unwrap();
            assert_eq!(s.sync_points, 3);
        }
        let f = rt.fabric();
        f.validate().unwrap();
        let all: Vec<u32> = ["hunter", "prey", "beacon"].iter().flat_map(|p| ids_of(f, p)).collect();
        assert_eq!(all.len(), 5_600);
        for name in ["Transform.pos", "Velocity.linear", "Health.hp", "Target.h", "Beacon.weight"] {
            let fr = f.field(name).unwrap();
            for &id in &all {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
    }
}

#[test]
fn instance_refs_default_to_null() {
    let mut f = fabric();
    let ids = spawn(&mut f, "hunter", 10);
    let target = f.field("Target.h").unwrap();
    for id in ids {
        assert_eq!(f.read::<u64>(id, target), Some(Handle::NULL.0));
    }
    assert!(!f.is_alive(Handle::NULL));
}

#[test]
fn lookup_of_a_written_component_is_rejected() {
    let e = build("lookup_self", "bad/self_lookup.slang").err().expect("must not build");
    assert!(e.contains("Lookup<Transform> transforms reads Transform, which the job writes (Transform.pos)"), "{e}");
}

#[test]
fn unordered_writer_of_a_looked_up_component_is_ambiguous() {
    let m = build("lookup_race", "bad/race.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let errs = runtime(&m, 1).err().expect("solve must fail");
    let all = errs.join("\n");
    assert!(all.contains("Health.hp via Lookup<Health>"), "{all}");
}
