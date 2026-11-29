//! M4c: commands. Shooters record keyed `Hit` commands through `CommandBuffer<Hit>`; at the sync point the glue
//! links the record segments, drops commands whose target is dead and delivers the rest, in
//! record order, to the target's `Commands<Hit>` job. That job records unkeyed `Kill` commands,
//! which the host turns into despawns for the next frame. Bit-exact against a Rust reference.
mod common;
use common::out_dir;
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::{Fabric, Handle};
use se_slang::{BuildOptions, CommandLayout, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/commands")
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

fn command(f: &Fabric, name: &str) -> u32 {
    f.schema().find_component(name).unwrap()
}

fn world(f: &mut Fabric) {
    let shooters = spawn(f, "shooter", 4_000);
    let dummies = spawn(f, "dummy", 1_500);
    let tanks = spawn(f, "tank", 500);
    let (hp, dmg, target) = (f.field("Health.hp").unwrap(), f.field("Weapon.damage").unwrap(), f.field("Target.h").unwrap());
    for &id in &dummies {
        f.write(id, hp, 10.0 + (id % 90) as f32);
    }
    for &id in &tanks {
        f.write(id, hp, 200.0f32);
    }
    for (i, &id) in shooters.iter().enumerate() {
        f.write(id, dmg, 5.0 + (id % 7) as f32);
        let h = match i % 5 {
            0..=2 => f.handle(dummies[(i * 7) % dummies.len()]),
            3 => f.handle(tanks[i % tanks.len()]),
            _ if i % 10 == 4 => Handle::NULL,
            _ => f.handle(shooters[(i * 3 + 1) % shooters.len()]), // alive, but has no Health
        };
        f.write(id, target, h.0);
    }
}

/// One `Hit` as the reference sees it: (target handle, amount, source, scale).
type RefHit = (u64, f32, u32, f64);

/// Reference frame: act (fire), sync point (despawns, then delivery), resolve (apply).
/// Returns this frame's kills in record order and the number of stale hits.
fn ref_frame(f: &mut Fabric, frame: u32, despawn: &[u32]) -> (Vec<u32>, u32, u32) {
    let (hp, dmg, target) = (f.field("Health.hp").unwrap(), f.field("Weapon.damage").unwrap(), f.field("Target.h").unwrap());
    let health = f.schema().find_component("Health").unwrap();
    let mut hits: Vec<RefHit> = Vec::new();
    for id in ids_of(f, "shooter") {
        let t: u64 = f.read(id, target).unwrap();
        let d: f32 = f.read(id, dmg).unwrap();
        let scale = 1.0 + (id & 7) as f64 * 0.125;
        hits.push((t, d, id, scale));
        if id % 3 == 0 {
            hits.push((t, d * 0.5, id, scale));
        }
    }
    for &v in despawn {
        f.despawn(f.handle(v)).unwrap();
    }
    let recorded = hits.len() as u32;
    let stale = hits.iter().filter(|h| !f.is_alive(Handle(h.0))).count() as u32;
    let mut delivered: Vec<(u32, usize)> =
        hits.iter().enumerate().filter(|(_, h)| f.is_alive(Handle(h.0))).map(|(i, h)| (Handle(h.0).id(), i)).collect();
    delivered.sort(); // by target, then record order
    let mut kills = Vec::new();
    let mut k = 0;
    while k < delivered.len() {
        let id = delivered[k].0;
        let end = delivered[k..].iter().position(|d| d.0 != id).map_or(delivered.len(), |p| k + p);
        if f.has(id, health) {
            let mut h: f32 = f.read(id, hp).unwrap();
            let was_alive = h > 0.0;
            for &(_, i) in &delivered[k..end] {
                h -= hits[i].1 * hits[i].3 as f32;
            }
            f.write(id, hp, h);
            if was_alive && h <= 0.0 {
                kills.push(id);
            }
        }
        k = end;
    }
    let _ = frame;
    (kills, recorded, stale)
}

#[test]
fn command_buffers_match_the_reference_bit_exactly() {
    let m = build("cmds_ref", "jobs/combat.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let frames = 8;

    let mut reff = fabric();
    world(&mut reff);
    let mut ref_kills: Vec<Vec<u32>> = Vec::new();
    let mut ref_counts = Vec::new();
    let mut pending: Vec<u32> = Vec::new();
    for frame in 0..frames {
        let (kills, recorded, stale) = ref_frame(&mut reff, frame, &pending);
        ref_counts.push((recorded, stale));
        pending = kills.clone();
        ref_kills.push(kills);
    }
    reff.validate().unwrap();
    let total: usize = ref_kills.iter().map(Vec::len).sum();
    assert!(total > 500 && ref_counts.iter().all(|c| c.1 > 0), "kills {total}, counts {ref_counts:?}");

    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads).unwrap();
        world(rt.fabric_mut());
        let (hit, kill) = (command(rt.fabric(), "Hit"), command(rt.fabric(), "Kill"));
        let mut pending: Vec<u32> = Vec::new();
        for frame in 0..frames {
            for &v in &pending {
                let h = rt.fabric().handle(v);
                rt.commands().despawn(h);
            }
            let s = rt.run_frame(1.0 / 30.0).unwrap();
            let hits = rt.stream(hit).unwrap();
            let kills = rt.stream(kill).unwrap();
            let got: Vec<u32> = (0..kills.len()).map(|i| kills.read::<u32>(i, "victim")).collect();
            assert_eq!(got, ref_kills[frame as usize], "kills frame {frame} threads {threads}");
            assert!((0..kills.len()).all(|i| kills.read::<u32>(i, "frame") == frame));
            assert_eq!((hits.len() as u32, hits.stale()), ref_counts[frame as usize], "hits frame {frame}");
            assert_eq!(s.records, hits.len() as u32 + kills.len() as u32);
            assert_eq!((s.records_overflow, s.records_stale), (0, hits.stale()));
            assert_eq!(s.direct + s.masked + s.indexed, s.batches);
            pending = got;
        }
        let f = rt.fabric();
        f.validate().unwrap();
        let hp = f.field("Health.hp").unwrap();
        for id in ids_of(f, "dummy").into_iter().chain(ids_of(f, "tank")) {
            assert_eq!(f.get(id, hp), reff.get(id, hp), "hp id {id} threads {threads}");
        }
        assert_eq!(ids_of(f, "dummy"), ids_of(&reff, "dummy"));
    }
}

#[test]
fn hit_commands_use_c_layout_and_reach_the_host_in_record_order() {
    let m = build("cmds_layout", "jobs/combat.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let f = fabric();
    let l = CommandLayout::of(&f.schema(), command(&f, "Hit"));
    assert_eq!(l.stride, 32);
    assert_eq!(l.fields.iter().map(|x| x.1).collect::<Vec<_>>(), [0, 8, 16, 24]);
    assert_eq!(l.key, Some(8));

    let mut rt = runtime(&m, 4).unwrap();
    world(rt.fabric_mut());
    rt.run_frame(1.0 / 30.0).unwrap();
    let hits = rt.stream(command(rt.fabric(), "Hit")).unwrap();
    let shooters = ids_of(rt.fabric(), "shooter");
    assert_eq!(hits.len(), shooters.len() + shooters.iter().filter(|id| *id % 3 == 0).count());
    // gather order = (job, batch, record): ascending shooter id, the second hit right after the first
    let sources: Vec<u32> = (0..hits.len()).map(|i| hits.read::<u32>(i, "source")).collect();
    assert!(sources.windows(2).all(|w| w[0] <= w[1]));
    let i = sources.iter().position(|&s| s % 3 == 0).unwrap();
    assert_eq!(hits.read::<f32>(i + 1, "amount"), hits.read::<f32>(i, "amount") * 0.5);
    assert_eq!(hits.read::<f64>(i, "scale"), 1.0 + (sources[i] & 7) as f64 * 0.125);
    // every delivered target appears once, ascending
    assert!(hits.targets().windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn commands_jobs_run_indexed_over_targets_only() {
    let m = build("cmds_stats", "jobs/combat.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let mut rt = runtime(&m, 1).unwrap();
    world(rt.fabric_mut());
    let s = rt.run_frame(1.0 / 30.0).unwrap();
    let f = rt.fabric();
    let health = f.schema().find_component("Health").unwrap();
    let targets_with_health = rt.stream(command(f, "Hit")).unwrap().targets().iter().filter(|&&id| f.has(id, health)).count();
    assert!(targets_with_health > 0 && targets_with_health < 2_000);
    assert!(s.indexed > 0, "{s:?}");
    // no commands, no queue batches
    let mut rt = runtime(&m, 1).unwrap();
    let s = rt.run_frame(1.0 / 30.0).unwrap();
    assert_eq!((s.batches, s.records), (0, 0));
}

#[test]
fn consumers_must_run_after_their_producers() {
    let m = build("cmds_phase", "bad/same_phase.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let errs = runtime(&m, 1).err().expect("solve must fail").join("\n");
    assert!(errs.contains("job apply: Commands<Hit> in phase \"act\" must run in a later phase than its producer fire"), "{errs}");
}

#[test]
fn unkeyed_commands_and_command_columns_are_rejected() {
    let e = build("cmds_misuse", "bad/misuse.slang").err().expect("must not build");
    assert!(e.contains("Commands<Kill> kills: Kill has no key field"), "{e}");
    assert!(e.contains("job read_hit: Hit is an command type"), "{e}");
}

#[test]
fn record_overflow_is_counted_and_dropped() {
    let m = build("records_overflow", "bad/overflow.slang").unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let mut rt = runtime(&m, 4).unwrap();
    world(rt.fabric_mut());
    let s = rt.run_frame(1.0 / 30.0).unwrap();
    let n = ids_of(rt.fabric(), "shooter").len() as u32;
    // segments hold [PerSlot] commands per slot of the batch (masked-out slots included), so at
    // least one per shooter survives and every recorded command is either kept or counted
    assert!(s.records >= n && s.records_overflow > 0, "{s:?}");
    assert_eq!(s.records + s.records_overflow, 2 * n);
}
