//! M4d: detector jobs and structural commands from Slang. `burn` writes Health.hp of burning
//! instances (stamping their id pages); `watch` is `[Changed("Health.hp")]`: it visits only
//! pages written (or spawned into) since its last run, and records despawns, value adds and
//! removals through `WorldCommands`, applied at the sync point. Bit-exact against a Rust
//! reference that models the same page granularity.
mod common;
use common::out_dir;
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const SPAWN: u32 = 50;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/detect")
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

fn runtime(m: &JobModule, threads: usize) -> Result<Runtime, Vec<String>> {
    let ex = Executor::load(m.clone()).unwrap();
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let opts = SolveOptions { phases: p.phases, ..Default::default() };
    Runtime::new(fabric(), ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false })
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

/// Live ids with Health, ascending.
fn alive(f: &Fabric) -> Vec<u32> {
    let health = comp(f, "Health");
    (0..f.id_page_end() << se_fabric::PAGE_BITS).filter(|&id| f.has(id, health)).collect()
}

fn world(f: &mut Fabric) {
    let mut ids = spawn(f, "unit", 3_000);
    ids.extend(spawn(f, "tank", 800));
    let (hp, rate, burning) = (f.field("Health.hp").unwrap(), f.field("Burning.rate").unwrap(), comp(f, "Burning"));
    for &id in &ids {
        f.write(id, hp, 30.0 + (id % 120) as f32);
        // fire only below id 2048: the pages above stay unchanged (never visited by the detector)
        if id % 4 == 0 && id < 2_048 {
            f.add_component(f.handle(id), burning).unwrap();
            // some fires jump straight past the shield threshold: deaths
            f.write(id, rate, 2.0 + (id % 5) as f32 * 9.0);
        }
    }
}

/// Host commands before frame `frame`: ignite some instances (applied after `act`).
fn ignite(f: &Fabric, frame: u32) -> Vec<u32> {
    let (burning, shield) = (comp(f, "Burning"), comp(f, "Shield"));
    alive(f).into_iter().filter(|&id| id < 2_048 && (id + frame).is_multiple_of(13) && !f.has(id, burning) && !f.has(id, shield)).collect()
}

/// Reference frame: act (burn), sync (host adds, spawns), detect (watch over changed pages),
/// sync (despawns, removals, value adds). Returns the deaths (handle, frame).
fn ref_frame(f: &mut Fabric, frame: u32, ignite: &[u32]) -> Vec<(u64, u32)> {
    let (hp, rate, n) = (f.field("Health.hp").unwrap(), f.field("Burning.rate").unwrap(), f.field("Checks.n").unwrap());
    let (strength, kind) = (f.field("Shield.strength").unwrap(), f.field("Shield.kind").unwrap());
    let (burning, shield) = (comp(f, "Burning"), comp(f, "Shield"));
    let mut pages = BTreeSet::new();
    for id in alive(f) {
        if let Some(r) = f.read::<f32>(id, rate) {
            let h: f32 = f.read(id, hp).unwrap();
            f.write(id, hp, h - r);
            pages.insert(id >> se_fabric::PAGE_BITS);
        }
    }
    for &id in ignite {
        f.add_component(f.handle(id), burning).unwrap();
    }
    for id in spawn(f, "unit", SPAWN) {
        pages.insert(id >> se_fabric::PAGE_BITS); // spawned instances count as changed
    }
    let (mut despawns, mut adds, mut deaths) = (Vec::new(), Vec::new(), Vec::new());
    for id in alive(f).into_iter().filter(|id| pages.contains(&(id >> se_fabric::PAGE_BITS))) {
        let c: u32 = f.read(id, n).unwrap();
        f.write(id, n, c + 1);
        let h: f32 = f.read(id, hp).unwrap();
        let me = f.handle(id);
        if h <= 0.0 {
            despawns.push(me);
            deaths.push((me.0, frame));
        } else if h < 30.0 && !f.has(id, shield) {
            adds.push((me, h * 2.0, (id % 5) as u16));
        }
    }
    for &d in &despawns {
        f.despawn(d).unwrap();
    }
    for &(me, _, _) in &adds {
        f.remove_component(me, burning).unwrap();
    }
    for &(me, s, k) in &adds {
        f.add_component(me, shield).unwrap();
        f.write(me.id(), strength, s);
        f.write(me.id(), kind, k);
    }
    deaths
}

#[test]
fn detectors_and_world_commands_match_the_reference_bit_exactly() {
    let m = build("detect_ref", "jobs/detect.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 12;

    let mut reff = fabric();
    world(&mut reff);
    let mut ref_deaths = Vec::new();
    for frame in 0..frames {
        let ig = ignite(&reff, frame);
        let mut d = ref_frame(&mut reff, frame, &ig);
        d.sort();
        ref_deaths.push(d);
    }
    reff.validate().unwrap();
    let total: usize = ref_deaths.iter().map(Vec::len).sum();
    let shields = alive(&reff).iter().filter(|&&id| reff.has(id, comp(&reff, "Shield"))).count();
    let n = reff.field("Checks.n").unwrap();
    let never = alive(&reff).iter().filter(|&&id| reff.read::<u32>(id, n) == Some(0)).count();
    assert!(total > 30 && shields > 100 && never > 100, "deaths {total}, shields {shields}, never visited {never}");

    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads).unwrap();
        world(rt.fabric_mut());
        let (unit, burning, death) =
            (rt.fabric().schema().find_pattern("unit").unwrap(), comp(rt.fabric(), "Burning"), comp(rt.fabric(), "Death"));
        for frame in 0..frames {
            for id in ignite(rt.fabric(), frame) {
                let h = rt.fabric().handle(id);
                rt.commands().add_component(h, burning);
            }
            rt.commands().spawn(unit, SPAWN);
            let s = rt.run_frame(1.0 / 30.0).unwrap();
            let ds = rt.stream(death).unwrap();
            let mut got: Vec<(u64, u32)> = (0..ds.len()).map(|i| (ds.read::<u64>(i, "who"), ds.read::<u32>(i, "at"))).collect();
            got.sort();
            assert_eq!(got, ref_deaths[frame as usize], "deaths frame {frame} threads {threads}");
            assert_eq!(s.despawned as usize, got.len());
            assert_eq!((s.world_overflow, s.spawned), (0, SPAWN));
        }
        let f = rt.fabric();
        f.validate().unwrap();
        assert_eq!(alive(f), alive(&reff), "threads {threads}");
        for name in ["Health.hp", "Checks.n", "Burning.rate", "Shield.strength", "Shield.kind"] {
            let fr = f.field(name).unwrap();
            for id in alive(f) {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
    }
}

#[test]
fn detector_skips_unchanged_pages() {
    let m = build("detect_skip", "jobs/detect.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let mut rt = runtime(&m, 1).unwrap();
    // nothing burns and nothing is spawned: after the first frame the detector has no work
    let ids = spawn(rt.fabric_mut(), "unit", 1_000);
    let s = rt.run_frame(1.0 / 30.0).unwrap();
    assert_eq!(s.batches, 0, "world built through fabric_mut is not marked: {s:?}");
    // marking ids by hand (host writes) wakes the detector for their pages only
    let health = comp(rt.fabric(), "Health");
    rt.mark_changed(health, ids[0]..ids[0] + 1);
    rt.run_frame(1.0 / 30.0).unwrap();
    let n = rt.fabric().field("Checks.n").unwrap();
    let visited: Vec<u32> = ids.iter().copied().filter(|&id| rt.fabric().read::<u32>(id, n) == Some(1)).collect();
    assert_eq!(visited.len(), 256, "one id page");
    let s = rt.run_frame(1.0 / 30.0).unwrap();
    assert_eq!(s.batches, 0, "seen once, not again");
}

#[test]
fn detectors_are_ordered_after_writers() {
    let m = build("detect_unordered", "bad/unordered.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let errs = runtime(&m, 1).err().expect("solve must fail").join("\n");
    assert!(errs.contains("Health.hp via [Changed]"), "{errs}");
}

#[test]
fn unknown_changed_fields_are_rejected() {
    let e = build("detect_unknown", "bad/unknown.slang").err().expect("must not build");
    assert!(e.contains("[Changed(\"Health.armor\")] names an unknown field"), "{e}");
}

#[test]
fn world_command_overflow_is_counted() {
    let m = build("detect_overflow", "bad/overflow.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let mut rt = runtime(&m, 4).unwrap();
    spawn(rt.fabric_mut(), "unit", 1_000);
    let s = rt.run_frame(1.0 / 30.0).unwrap();
    assert!(s.world_overflow > 0, "{s:?}");
}
