//! A tower-defense navigation stress test (spec 13 §5). Every enemy plans its own path over a
//! navmesh built from `examples/towers/maps/level.ron` (A* and string pulling in the nav module's
//! Slang jobs), replans on a timer, when its partial path runs out and when it is stuck; jammed
//! polygons cost more. Towers shoot and freeze; frozen enemies weigh so much that others pile up
//! behind them and reroute through the open fields. Pure simulation: waves grow until the agent
//! cap. Everything is drawn as procedural shapes, with health bars over the enemies.
//!
//!   cargo run -p se-render --release --example towers
//!   options: --frames N  --offscreen  --capture out.png  --validation  --novsync
//!            --agents N (live enemy cap, default 1500)  --interval S (replan seconds, default 2)
//!            --rate N (enemies spawned per second, default: growing waves)  --map level|maze
//!            --nobars  --threads N
use se_exec::Executor;
use se_exec::pacing::FixedStep;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_game::Game;
use se_nav::NavMesh;
use se_render::{Camera, RenderConfig, Renderer, Target, win32};
use se_schema::gameplay::Value;
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use se_ui::Ui;
use std::path::{Path, PathBuf};
use std::time::Instant;

const SHAPE_BOX: u32 = 0;
const SHAPE_FRUSTUM: u32 = 3;
const SHAPE_PRISM: u32 = 4;

/// Spawns one procedural shape instance of `pattern`; returns its id.
fn shape(f: &mut Fabric, pattern: u16, pos: [f32; 3], color: [f32; 4], kind: u32, segments: u32, params: [f32; 4]) -> u32 {
    let mut ids = Vec::new();
    f.spawn(pattern, 1, |r| ids.extend(r)).unwrap();
    let id = ids[0];
    let fr = |f: &Fabric, p: &str| f.field(p).unwrap();
    let (tp, rm, rc, ps, pn, pp) = (
        fr(f, "Transform.pos"),
        fr(f, "Renderable.mesh"),
        fr(f, "Renderable.color"),
        fr(f, "Procedural.shape"),
        fr(f, "Procedural.segments"),
        fr(f, "Procedural.params"),
    );
    f.write(id, tp, pos);
    f.write(id, rm, u32::MAX);
    f.write(id, rc, color);
    f.write(id, ps, kind);
    f.write(id, pn, segments);
    f.write(id, pp, params);
    id
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut frames, mut capture, mut offscreen, mut validation, mut vsync) = (None::<u64>, None::<PathBuf>, false, false, true);
    let (mut agents, mut interval, mut bars, mut threads) = (1500u32, 2.0f64, true, 0usize);
    let (mut rate, mut map_name) = (None::<f64>, String::from("level"));
    while let Some(a) = args.next() {
        match a.as_str() {
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()),
            "--capture" => capture = args.next().map(PathBuf::from),
            "--offscreen" => offscreen = true,
            "--validation" => validation = true,
            "--novsync" => vsync = false,
            "--agents" => agents = args.next().and_then(|v| v.parse().ok()).unwrap_or(agents),
            "--interval" => interval = args.next().and_then(|v| v.parse().ok()).unwrap_or(interval),
            "--nobars" => bars = false,
            "--rate" => rate = args.next().and_then(|v| v.parse().ok()),
            "--map" => map_name = args.next().unwrap_or(map_name),
            "--threads" => threads = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            o => eprintln!("unknown argument {o}"),
        }
    }
    if offscreen && frames.is_none() {
        frames = Some(3600);
    }

    // ---- project, navmesh, map, jobs, runtime ---------------------------------------------------
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/towers");
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/towers");
    let project = se_schema::load_project(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let (c, mut game) = Game::load(&data).unwrap_or_else(|e| panic!("{e}"));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let mut ui = Ui::new(&project);
    ui.prepare_fabric(&mut f, Some(&out.join("atlas"))).unwrap_or_else(|e| panic!("{e}"));
    let map = project.maps.iter().find(|d| d.name == map_name).unwrap_or_else(|| panic!("no map {map_name}")).def.clone();
    let mesh = NavMesh::build(&map).unwrap_or_else(|e| panic!("{e}"));
    let nav = se_nav::install(&mut f, &mesh).unwrap_or_else(|e| panic!("{e}"));
    println!("navmesh: {} x {} cells, {} polygons, {} links", map.width(), map.height(), mesh.polys.len(), mesh.links.len());
    // the map: floor tiles, walls, spawns and exit, towers on their sites
    let s = f.schema();
    let (tile, tower_p) = (s.find_pattern("tile").unwrap(), s.find_pattern("tower").unwrap());
    let tower_kind = f.field("Tower.kind").unwrap();
    for r in 0..map.height() {
        for x in 0..map.width() {
            let ch = map.at(x, r);
            let p = map.center(x, r);
            let tag = map.legend.get(&ch.to_string()).and_then(|t| t.tag.clone());
            match (map.cost(ch), tag.as_deref()) {
                (Some(cost), _) => {
                    let color = match ch {
                        'S' => [0.5, 0.2, 0.2, 1.0],
                        'E' => [0.2, 0.5, 0.25, 1.0],
                        _ if cost > 1.0 => [0.1, 0.17, 0.1, 1.0],
                        _ => [0.15, 0.16, 0.2, 1.0],
                    };
                    shape(&mut f, tile, [p[0], -0.05, p[2]], color, SHAPE_BOX, 4, [0.49, 0.05, 0.49, 0.0]);
                }
                (None, Some(kind)) => {
                    shape(&mut f, tile, [p[0], -0.05, p[2]], [0.2, 0.2, 0.24, 1.0], SHAPE_BOX, 4, [0.49, 0.05, 0.49, 0.0]);
                    let (id, row) = if kind == "gun" {
                        (shape(&mut f, tower_p, [p[0], 0.45, p[2]], [1.0, 0.6, 0.25, 1.0], SHAPE_FRUSTUM, 12, [0.42, 0.22, 0.9, 0.0]), 1u32)
                    } else {
                        (shape(&mut f, tower_p, [p[0], 0.4, p[2]], [0.55, 0.85, 1.0, 1.0], SHAPE_PRISM, 6, [0.48, 0.24, 0.8, 0.0]), 0u32)
                    };
                    f.write(id, tower_kind, row);
                }
                (None, None) => {
                    shape(&mut f, tile, [p[0], 0.5, p[2]], [0.32, 0.35, 0.44, 1.0], SHAPE_BOX, 4, [0.5, 0.5, 0.5, 0.0]);
                }
            }
        }
    }
    game.prepare_fabric(&mut f).unwrap_or_else(|e| panic!("{e}"));
    let mut job_files = vec![data.join("jobs/td.slang")];
    job_files.extend(se_game::module_jobs());
    job_files.extend(se_ui::module_jobs());
    job_files.extend(se_nav::module_jobs());
    let opts = BuildOptions { out_dir: out.clone(), job_files, cpu_features: host_cpu_features() };
    let prelude = format!("{}{}", game.prelude(), ui.prelude());
    let mut m = build_jobs_with(&f.schema(), &opts, &prelude).unwrap_or_else(|e| panic!("{e}"));
    game.prepare_jobs(&f, &mut m);
    let solve = SolveOptions { phases: project.pipeline.phases.clone(), ..Default::default() };
    let mut rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads, reserve: 1, pin: false })
        .unwrap_or_else(|e| panic!("{e:?}"));
    game.install(&mut rt).unwrap_or_else(|e| panic!("{e}"));
    ui.install(&mut rt, &game).unwrap_or_else(|e| panic!("{e}"));
    // the level from the map
    let spawns = map.cells_of('S');
    let exit = map.cells_of('E')[0];
    let v3 = |p: [f32; 3]| Value::List(p.iter().map(|&x| x as f64).collect());
    for k in 0..4 {
        let (x, r) = spawns[k.min(spawns.len() - 1)];
        game.set_tuning(&mut rt, &format!("level.spawn{k}"), v3(map.center(x, r))).unwrap();
    }
    for (k, v) in [
        ("spawns", Value::Int(spawns.len().min(4) as i64)),
        ("exit", v3(map.center(exit.0, exit.1))),
        ("mesh", Value::Int(nav.mesh as i64)),
        ("max_agents", Value::Int(agents as i64)),
        ("interval", Value::Float(interval)),
    ] {
        game.set_tuning(&mut rt, &format!("level.{k}"), v).unwrap_or_else(|e| panic!("{e}"));
    }
    if let Some(r) = rate {
        // a fixed spawn rate from the start
        game.set_tuning(&mut rt, "waves.rate", Value::Float(r)).unwrap();
        game.set_tuning(&mut rt, "waves.rate_growth", Value::Float(0.0)).unwrap();
        game.set_tuning(&mut rt, "waves.rate_max", Value::Float(r)).unwrap();
    }
    if bars {
        let j = rt.executor().job_id("attach_bars").unwrap();
        rt.executor_mut().set_uniform(j, "enabled", 1u32).unwrap();
    }
    let f = rt.fabric();
    let fr = |p: &str| f.field(p).unwrap();
    let (spawned_f, kills_f, leaks_f, plans_f) =
        (fr("GameState.spawned"), fr("GameState.kills"), fr("GameState.leaks"), fr("GameState.plans"));

    // ---- renderer -------------------------------------------------------------------------------
    let window = (!offscreen).then(|| win32::Window::new("Towers: navigation stress test (Slang-Eng)", 1600, 900));
    let target = match &window {
        Some(w) => Target::Window(w),
        None => Target::Offscreen { width: 1600, height: 900 },
    };
    let mut ren =
        Renderer::new(target, rt.fabric(), &RenderConfig { validation, out_dir: out.clone(), vsync }).unwrap_or_else(|e| panic!("{e}"));
    ren.load_gpu_jobs(&rt, &project.pipeline.phases, &out).unwrap_or_else(|e| panic!("{e}"));
    ui.spawn_screen(&mut rt, &game, "hud").unwrap_or_else(|e| panic!("{e}"));
    let perf = ui.find("hud.perf");
    let cam = Camera::look_at([0.0, 64.0, 30.0], [0.0, 0.0, 2.0]);

    // ---- loop -----------------------------------------------------------------------------------
    let phase = |n: &str| project.pipeline.phases.iter().position(|p| p == n).filter(|&i| i < 8);
    let idx = ["nav_plan", "nav_steer", "nav_crowd", "move", "collide", "towers"].map(phase);
    let mut pace = FixedStep::new(60.0);
    let dt = pace.dt();
    let mut real_t = Instant::now();
    let (mut frame, mut steps_total) = (0u64, 0u64);
    let (mut sim_ms, mut phase_us, mut steps, mut frames_w, mut gpu_sum, mut gpu_n, mut render_ms) =
        (0.0f64, [0u64; 6], 0u32, 0u32, 0.0f64, 0u32, 0.0f64);
    let (mut plans_last, mut window_t, mut overflow) = (0u32, Instant::now(), 0u32);
    let global = game.global().unwrap();
    loop {
        if let Some(w) = &window {
            if !w.pump() {
                break;
            }
            if w.take_resized() {
                ren.resize();
            }
        }
        if frames.is_some_and(|k| frame >= k) {
            break;
        }
        let n = if window.is_some() { pace.advance(real_t.elapsed().as_secs_f64()) } else { 1 };
        real_t = Instant::now();
        for _ in 0..n {
            let t0 = Instant::now();
            let st = rt.run_frame(dt).unwrap_or_else(|e| panic!("{e:?}"));
            sim_ms += t0.elapsed().as_secs_f64() * 1e3;
            for (k, i) in idx.iter().enumerate() {
                phase_us[k] += i.map_or(0, |i| st.phase_us[i] as u64);
            }
            overflow += st.world_overflow + st.records_overflow;
            steps += 1;
            steps_total += 1;
        }
        if capture.is_some() && frames.is_some_and(|k| frame + 1 == k) {
            ren.capture_next();
        }
        let rep = ren.render(&mut rt, &cam).unwrap_or_else(|e| panic!("{e}"));
        if let Some(g) = rep.gpu {
            gpu_sum += g.gpu_ms;
            gpu_n += 1;
        }
        render_ms += rep.cpu_ms;
        frame += 1;
        frames_w += 1;
        let report = if window.is_some() { window_t.elapsed().as_secs_f32() >= 0.5 } else { frame.is_multiple_of(300) };
        if report {
            let f = rt.fabric();
            let read = |fr| f.read::<u32>(global.id(), fr).unwrap_or(0);
            let (spawned, kills, leaks, plans) = (read(spawned_f), read(kills_f), read(leaks_f), read(plans_f));
            let alive = spawned - kills - leaks;
            let secs = steps.max(1) as f64 / 60.0;
            let per = |k: usize| phase_us[k] as f64 / steps.max(1) as f64 / 1e3;
            let pps = (plans - plans_last) as f64 / secs;
            let text = format!(
                "{alive} agents {pps:.0} plans/s plan {:.2} push {:.2} sim {:.2} gpu {:.2} ms",
                per(0),
                per(4),
                sim_ms / steps.max(1) as f64,
                gpu_sum / gpu_n.max(1) as f64
            );
            if window.is_none() {
                println!(
                    "{text}   steer {:.2} crowd {:.2} move {:.2} towers {:.2} render cpu {:.2} ms   killed {kills} leaked {leaks} dropped {overflow} step {steps_total}",
                    per(1),
                    per(2),
                    per(3),
                    per(5),
                    render_ms / frames_w.max(1) as f64
                );
            }
            if let Some(h) = perf {
                ui.set_text(&mut rt, h, &text);
            }
            plans_last = plans;
            (sim_ms, phase_us, steps, frames_w, gpu_sum, gpu_n, render_ms) = (0.0, [0; 6], 0, 0, 0.0, 0, 0.0);
            window_t = Instant::now();
        }
    }
    if let Some(path) = &capture
        && let Some(px) = ren.take_capture()
    {
        let (w, h) = ren.extent();
        se_render::png::write_rgba(path, w, h, &px).expect("write png");
        println!("captured {}", path.display());
    }
    ren.wait_idle();
    let (e, w) = se_render::validation_counts();
    println!("frames: {frame}, validation: {e} errors, {w} warnings");
}
