//! M3: static solver, worker pool, frame loop with sync points.
mod common;
use common::*;
use se_exec::plan::{Ambiguity, SolveOptions, WriteGranularity, solve};
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{Executor, JobId};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};

fn solve_opts() -> SolveOptions {
    // from tests/data/game/pipeline.ron
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    SolveOptions {
        phases: p.phases,
        ambiguity: match p.ambiguity {
            se_schema::config::Ambiguity::Error => Ambiguity::Error,
            se_schema::config::Ambiguity::Warn => Ambiguity::Warn,
            se_schema::config::Ambiguity::DeclarationOrder => Ambiguity::DeclarationOrder,
        },
        write_granularity: WriteGranularity::Field,
        ..Default::default()
    }
}

fn names(ex: &Executor, l: &[JobId]) -> Vec<String> {
    l.iter().map(|j| ex.job(*j).name().to_string()).collect()
}

#[test]
fn plan_from_attributes_and_pipeline() {
    let (_, ex) = setup("plan");
    let s = solve(&ex, &solve_opts()).unwrap();
    assert_eq!(s.plan.phases.len(), 1);
    let ph = &s.plan.phases[0];
    // drag writes Velocity.linear, integrate reads it [After(drag)]; age is independent
    assert_eq!(names(&ex, &ph.levels[0]), ["drag", "age"]);
    assert_eq!(names(&ex, &ph.levels[1]), ["integrate"]);
    assert!(s.plan.dump(&ex).contains("level 1: integrate"));
}

#[test]
fn solver_reports_ambiguity_cycles_and_granularity() {
    let (f, _) = build("solver_base");
    let opts = BuildOptions {
        out_dir: out_dir("solver"),
        job_files: vec![data().parent().unwrap().join("solver/conflicts.slang")],
        cpu_features: host_cpu_features(),
    };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let ex = Executor::load(m).unwrap();
    let base = SolveOptions { phases: vec!["simulate".into(), "late".into(), "cyc".into()], ..Default::default() };

    let errs = solve(&ex, &base).err().expect("ambiguity + cycle");
    let text = errs.join("\n");
    assert!(text.contains("jobs wa and wb conflict on Velocity.linear (both write) without an order"), "{text}");
    assert!(text.contains("phase cyc: [After] cycle among c1, c2"), "{text}");
    assert!(!text.contains("ra and rb") && !text.contains("fa and fb"), "readers and different fields do not conflict:\n{text}");

    // without the cycle phase, declaration order resolves the ambiguity
    let no_cyc = |a| SolveOptions { phases: vec!["simulate".into(), "late".into()], ambiguity: a, ..Default::default() };
    let errs = solve(&ex, &no_cyc(Ambiguity::DeclarationOrder)).err().unwrap().join("\n");
    assert!(errs.contains("job c1: phase \"cyc\" is not in the pipeline"), "{errs}");

    // separate module without the cycle jobs: reuse by filtering is not possible, so check
    // ordering on a phase subset via Warn/DeclarationOrder on the full set minus cyc errors
    let opts_comp = SolveOptions {
        phases: vec!["simulate".into(), "late".into(), "cyc".into()],
        ambiguity: Ambiguity::DeclarationOrder,
        write_granularity: WriteGranularity::Component,
        ..Default::default()
    };
    let text = solve(&ex, &opts_comp).err().unwrap().join("\n");
    assert!(text.contains("cycle among c1, c2"), "cycles stay errors under any ambiguity policy: {text}");
}

#[test]
fn solver_orders_by_declaration_and_component_granularity() {
    // same jobs without the cycle: write a reduced file
    let (f, _) = build("solver2_base");
    let src = std::fs::read_to_string(data().parent().unwrap().join("solver/conflicts.slang")).unwrap();
    let cut = src.find("// [After] cycle").unwrap();
    let dir = out_dir("solver2");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("nocycle.slang");
    std::fs::write(&file, &src[..cut]).unwrap();
    let opts = BuildOptions { out_dir: dir.join("out"), job_files: vec![file], cpu_features: host_cpu_features() };
    let ex = Executor::load(build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"))).unwrap();
    let phases = vec!["simulate".to_string(), "late".to_string()];

    let s = solve(&ex, &SolveOptions { phases: phases.clone(), ambiguity: Ambiguity::Warn, ..Default::default() }).unwrap();
    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    assert!(s.warnings[0].contains("wa and wb") && s.warnings[0].contains("ordered by declaration"));
    let sim = &s.plan.phases[0];
    assert_eq!(names(&ex, &sim.levels[0]), ["wa", "ra"], "wa first (declaration order), ra independent");
    assert_eq!(names(&ex, &sim.levels[1]), ["wb"]);
    let late = &s.plan.phases[1];
    assert_eq!(late.levels.len(), 1, "fa/fb touch different fields: one level");

    let s = solve(
        &ex,
        &SolveOptions {
            phases,
            ambiguity: Ambiguity::DeclarationOrder,
            write_granularity: WriteGranularity::Component,
            ..Default::default()
        },
    )
    .unwrap();
    let late = &s.plan.phases[1];
    assert_eq!(late.levels.len(), 2, "Component granularity: fa and fb now conflict on Health");
    assert!(s.warnings.is_empty());
}

// ---- parallel frames ------------------------------------------------------------------------------
fn reference(f: &mut Fabric, ids: &[u32], frames: u32, dt: f32, k: f32) {
    let (pos, vel, hp, max, ticks) = (
        f.field("Transform.pos").unwrap(),
        f.field("Velocity.linear").unwrap(),
        f.field("Health.hp").unwrap(),
        f.field("Health.max").unwrap(),
        f.field("Age.ticks").unwrap(),
    );
    let frozen = f.schema().find_component("Frozen").unwrap();
    let alive = f.schema().find_component("Alive").unwrap();
    for frame in 0..frames {
        for &id in ids {
            if !f.has(id, alive) {
                continue;
            }
            // drag, then integrate (After drag), age independent
            let (h, m): (f32, f32) = (f.read(id, hp).unwrap(), f.read(id, max).unwrap());
            let s = 1.0 - k * (1.0 - h / m);
            let v: F3 = f.read(id, vel).unwrap();
            let v = [v[0] * s, v[1] * s, v[2] * s];
            f.write(id, vel, v);
            if !f.has(id, frozen) {
                let p: F3 = f.read(id, pos).unwrap();
                f.write(id, pos, [p[0] + v[0] * dt, p[1] + v[1] * dt, p[2] + v[2] * dt]);
            }
            f.write(id, ticks, id * 3 + frame);
        }
    }
}

fn world(f: &mut Fabric) -> Vec<u32> {
    let mut ids = spawn(f, "crowd", 70_000);
    ids.extend(spawn(f, "statue", 5_000));
    ids.extend(spawn(f, "bullet", 3_000));
    init_motion(f, &ids);
    let hp = f.field("Health.hp").unwrap();
    for &id in &ids {
        f.write(id, hp, 10.0 + (id % 90) as f32);
    }
    // holes in the first 20k ids only: Masked batches there, Direct batches elsewhere
    let hole = |i: &u32| i.is_multiple_of(7) && *i < 20_000;
    for &id in ids.iter().filter(|i| hole(i)) {
        f.despawn(f.handle(id)).unwrap();
    }
    ids.retain(|i| !hole(i));
    ids
}

fn runtime(m: &JobModule, threads: usize) -> Runtime {
    let c = se_schema::load_and_compile(&data()).unwrap();
    let fabric = Fabric::create(c.arena, &c.schema).unwrap();
    let mut ex = Executor::load(m.clone()).unwrap();
    let drag = ex.job_id("drag").unwrap();
    ex.set_uniform(drag, "k", 0.3f32).unwrap();
    Runtime::new(fabric, ex, &solve_opts(), RuntimeConfig { threads, reserve: 0, pin: false }).unwrap()
}

#[test]
fn parallel_frames_match_the_reference_bit_exactly() {
    let (_, m) = build("parallel");
    let max = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(4);
    let (dt, frames) = (1.0f32 / 60.0, 3);
    for threads in [1, 4, max] {
        let mut rt = runtime(&m, threads);
        let ids = world(rt.fabric_mut());
        let mut stats = Vec::new();
        for _ in 0..frames {
            stats.push(rt.run_frame(dt).unwrap());
        }
        assert!(stats[0].masked > 0 && stats[0].direct > 0, "{:?}", stats[0]);
        assert_eq!(stats[0].levels, 2);

        let c = se_schema::load_and_compile(&data()).unwrap();
        let mut reff = Fabric::create(c.arena, &c.schema).unwrap();
        let rids = world(&mut reff);
        assert_eq!(ids, rids);
        reference(&mut reff, &rids, frames, dt, 0.3);

        let f = rt.fabric();
        for name in ["Transform.pos", "Velocity.linear", "Age.ticks"] {
            let fr = f.field(name).unwrap();
            for &id in &ids {
                assert_eq!(f.get(id, fr), reff.get(id, fr), "{name} id {id} threads {threads}");
            }
        }
        f.validate().unwrap();
    }
}

#[test]
fn commands_apply_at_sync_points() {
    let (_, m) = build("commands");
    let mut rt = runtime(&m, 4);
    let ids = spawn(rt.fabric_mut(), "crowd", 10_000);
    init_motion(rt.fabric_mut(), &ids);
    let crowd = rt.fabric().schema().find_pattern("crowd").unwrap();
    rt.run_frame(0.1).unwrap();
    for &id in ids.iter().take(500) {
        let h = rt.fabric().handle(id);
        rt.commands().despawn(h);
    }
    rt.commands().spawn(crowd, 1_234);
    let live_before = rt.fabric().validate().unwrap().live_instances;
    assert_eq!(live_before, 10_000, "commands are deferred until the sync point");
    let st = rt.run_frame(0.1).unwrap();
    assert_eq!((st.despawned, st.spawned, st.sync_points), (500, 1_234, 1));
    assert_eq!(rt.fabric().validate().unwrap().live_instances, 10_734);
    // next frame sees the new structure (segments rebuilt for the new epoch)
    let st = rt.run_frame(0.1).unwrap();
    assert!(st.batches > 0);
    rt.fabric().validate().unwrap();
}
