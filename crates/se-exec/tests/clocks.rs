//! Spec 09 §3 (T0): clocks. Phases run on their clock's time step and are skipped while it is
//! paused; jobs read every clock, so an actor can keep its own speed in bullet time.
use se_exec::plan::{SolveOptions, solve};
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{CLOCK_GAME, CLOCK_UI, CLOCK_WORLD, Executor};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/clocks")
}

fn options() -> SolveOptions {
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    SolveOptions {
        phases: p.phases,
        clocks: p.clocks.iter().map(|c| (c.name.clone(), c.parent.clone())).collect(),
        phase_clocks: p.phase_clocks.into_iter().collect(),
        ..Default::default()
    }
}

fn setup(test: &str) -> (Fabric, Executor) {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-exec").join(test),
        job_files: vec![data().join("jobs/ticks.slang")],
        cpu_features: host_cpu_features(),
    };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    (f, Executor::load(m).unwrap())
}

#[test]
fn phases_run_on_their_clocks_and_actors_on_their_own() {
    let (mut f, ex) = setup("clocks_run");
    let p = f.schema().find_pattern("ticker").unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 2, |r| ids.extend(r)).unwrap();
    let clock = f.field("Ticks.clock").unwrap();
    let opts = options();
    let mut rt = Runtime::new(f, ex, &opts, RuntimeConfig { threads: 2, reserve: 0, pin: false }).unwrap();
    let player = rt.clocks().id("player").unwrap() as u32;
    rt.fabric_mut().write(ids[0], clock, CLOCK_WORLD as u32);
    rt.fabric_mut().write(ids[1], clock, player);
    let read = |rt: &Runtime, id: u32, name: &str| -> f32 { rt.fabric().read(id, rt.fabric().field(name).unwrap()).unwrap() };
    // 10 frames at full speed
    for _ in 0..10 {
        rt.run_frame(0.1).unwrap();
    }
    for name in ["Ticks.gameplay", "Ticks.world", "Ticks.ui"] {
        assert!((read(&rt, ids[0], name) - 1.0).abs() < 1e-5, "{name}");
    }
    // bullet time: the world at a quarter; the gameplay phase (game clock) and the player's own
    // clock keep full speed, the world-clocked actor slows down
    rt.clocks_mut().set_scale(CLOCK_WORLD, 0.25);
    for _ in 0..10 {
        rt.run_frame(0.1).unwrap();
    }
    assert!((read(&rt, ids[0], "Ticks.world") - 1.25).abs() < 1e-5, "the world phase slowed down");
    assert!((read(&rt, ids[0], "Ticks.gameplay") - 2.0).abs() < 1e-5, "gameplay at full speed");
    assert!((read(&rt, ids[0], "Ticks.local") - 1.25).abs() < 1e-5, "the world-clocked actor slowed down");
    assert!((read(&rt, ids[1], "Ticks.local") - 2.0).abs() < 1e-5, "the player keeps its speed");
    assert!((read(&rt, ids[0], "Ticks.ui_saw_world") - 0.025).abs() < 1e-6, "jobs see every clock");
    // pause: the game and the world stop, their phases are skipped; the UI goes on
    rt.clocks_mut().set_paused(CLOCK_GAME, true);
    let runs: u32 = rt.fabric().read(ids[0], rt.fabric().field("Ticks.world_runs").unwrap()).unwrap();
    let st = rt.run_frame(0.1).unwrap();
    assert_eq!(st.phases_skipped, 2, "gameplay and world are skipped");
    let runs_after: u32 = rt.fabric().read(ids[0], rt.fabric().field("Ticks.world_runs").unwrap()).unwrap();
    assert_eq!(runs_after, runs, "the world phase did not run");
    assert!((read(&rt, ids[0], "Ticks.ui") - 2.1).abs() < 1e-5, "the UI runs while paused");
    assert!((rt.clocks().time(CLOCK_UI) - 2.1).abs() < 1e-5 && (rt.clocks().time(CLOCK_WORLD) - 1.25).abs() < 1e-5);
}

#[test]
fn phase_clocks_are_checked() {
    let (_, ex) = setup("clocks_solve");
    let bad = SolveOptions {
        phases: vec!["gameplay".into(), "world".into(), "ui".into()],
        phase_clocks: vec![("world".into(), "slowmo".into()), ("render".into(), "ui".into())],
        ..Default::default()
    };
    let errs = solve(&ex, &bad).err().unwrap().join("\n");
    assert!(errs.contains("phase \"world\" names an unknown clock \"slowmo\""), "{errs}");
    assert!(errs.contains("phase_clocks: unknown phase \"render\""), "{errs}");
    let dup = SolveOptions { clocks: vec![("ui".into(), "real".into())], ..options() };
    assert!(solve(&ex, &dup).err().unwrap().join("\n").contains("defined twice"));
    let plan = solve(&ex, &options()).unwrap().plan;
    assert_eq!(plan.phases.iter().map(|p| p.clock).collect::<Vec<_>>(), [CLOCK_GAME, CLOCK_WORLD, CLOCK_UI]);
}
