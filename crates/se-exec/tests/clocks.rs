//! Spec 09 §3 (T0): clocks. Phases run on their clock's time step and are skipped while it is
//! paused; jobs read every clock, so an actor can keep its own speed in bullet time.
use se_exec::plan::{SolveOptions, solve};
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{CLOCK_GAME, CLOCK_UI, CLOCK_WORLD, Executor};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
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
    // the core module's library (clock_set_scale, clock_commit) with the generated schema module
    let p = se_schema::load_project(&data()).unwrap();
    let prelude: String = p.prelude_files().iter().map(|f| std::fs::read_to_string(f).unwrap()).collect();
    let m = build_jobs_with(&f.schema(), &opts, &prelude).unwrap_or_else(|e| panic!("{e}"));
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

/// TQ1: jobs change clocks through `WorldCommands` (bullet time from game code); the change applies
/// at the next frame start, in record order. The real clock and unknown clocks are not changed.
#[test]
fn jobs_set_clock_scales_and_pauses() {
    let (mut f, ex) = setup("clocks_jobs");
    let (t, d) = (f.schema().find_pattern("ticker").unwrap(), f.schema().find_pattern("director").unwrap());
    let (mut ticker, mut director, mut engine) = (Vec::new(), Vec::new(), Vec::new());
    f.spawn(t, 1, |r| ticker.extend(r)).unwrap();
    f.spawn(d, 1, |r| director.extend(r)).unwrap();
    // the core module's engine singleton holds ClockControl (spec 14 P1)
    f.spawn(f.schema().find_pattern("engine").unwrap(), 1, |r| engine.extend(r)).unwrap();
    let engine = f.handle(engine[0]);
    let mut rt = Runtime::new(f, ex, &options(), RuntimeConfig { threads: 2, reserve: 0, pin: false }).unwrap();
    assert!(rt.bind_clock_control(engine));
    let (t, d) = (ticker[0], director[0]);
    let field = |rt: &Runtime, n: &str| rt.fabric().field(n).unwrap();
    let arm = |rt: &mut Runtime, scale: f32, pause: u32| {
        for (n, v) in [("Director.armed", 1u32), ("Director.pause_game", pause)] {
            let fl = field(rt, n);
            rt.fabric_mut().write(d, fl, v);
        }
        let fl = field(rt, "Director.scale");
        rt.fabric_mut().write(d, fl, scale);
    };
    let world = |rt: &Runtime| -> f32 { rt.fabric().read(t, field(rt, "Ticks.world")).unwrap() };
    arm(&mut rt, 0.25, 0);
    rt.run_frame(0.1).unwrap();
    assert!((world(&rt) - 0.1).abs() < 1e-6, "this frame still at full speed");
    rt.run_frame(0.1).unwrap();
    assert!((world(&rt) - 0.125).abs() < 1e-6, "bullet time from the next frame on");
    assert_eq!((rt.clocks().scale(CLOCK_WORLD), rt.clocks().scale(se_exec::CLOCK_REAL)), (0.25, 1.0));
    // pause the game from a job: the UI phase (where the director runs) goes on
    arm(&mut rt, 1.0, 1);
    rt.run_frame(0.1).unwrap();
    let st = rt.run_frame(0.1).unwrap();
    assert!(rt.clocks().paused(CLOCK_GAME) && st.phases_skipped == 2);
    arm(&mut rt, 1.0, 0);
    rt.run_frame(0.1).unwrap();
    let st = rt.run_frame(0.1).unwrap();
    assert!(!rt.clocks().paused(CLOCK_GAME) && st.phases_skipped == 0, "resumed by the job");
}
