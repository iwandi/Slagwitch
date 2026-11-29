//! A Geometry Wars-style twin-stick shooter on the gameplay foundations (spec 10). The game is
//! Slang jobs (`examples/geowars/jobs/game.slang`) and config: tuning, templates, startup scenery,
//! input bindings, scope singletons for game, team and player state, pooled bullets and sparks,
//! generated meshes and an SDF HUD drawn by the GPU UI pass (spec 11: `meshes/`, `fonts/`,
//! `icons/`, `ui/`).
//! Up to four local players join with Enter (keyboard and mouse) or Start / A (gamepads); while
//! nobody plays, an AI player keeps the attract mode going with the same jobs.
//!
//!   cargo run -p se-render --release --example geowars
//!   options: --frames N  --offscreen  --capture out.png  --validation  --novsync  --nohud
//!            --nobars (no health bars)  --cpu-layout (the UI layout as a CPU job)  --heavy (dense waves)
//!   keys: WASD / arrows move, mouse aims, left button or Space fires, Backspace leaves;
//!         pads: left stick moves, right stick aims, right trigger fires, Back leaves
use se_exec::Executor;
use se_exec::pacing::FixedStep;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_game::Game;
use se_game::players::{Mode, PlayerEvent, PlayerManager, Slot};
use se_input::{Devices, RawEvent};
use se_render::{Camera, RenderConfig, Renderer, Target, view_projection, win32};
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use se_ui::Ui;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut frames, mut capture, mut offscreen, mut validation, mut vsync, mut hud) =
        (None::<u64>, None::<PathBuf>, false, false, true, true);
    let (mut bars, mut cpu_layout, mut heavy) = (true, false, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()),
            "--capture" => capture = args.next().map(PathBuf::from),
            "--offscreen" => offscreen = true,
            "--validation" => validation = true,
            "--novsync" => vsync = false,
            "--nohud" => hud = false,
            "--nobars" => bars = false,
            "--cpu-layout" => cpu_layout = true,
            "--heavy" => heavy = true,
            o => eprintln!("unknown argument {o}"),
        }
    }
    if offscreen && frames.is_none() {
        frames = Some(1800);
    }

    // ---- project, meshes, jobs, runtime ---------------------------------------------------------
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/geowars");
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/geowars");
    let project = se_schema::load_project(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let (c, mut game) = Game::load(&data).unwrap_or_else(|e| panic!("{e}"));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    // the HUD's font and icon atlases (cached), then the meshes of meshes/game.ron
    let mut ui = Ui::new(&project);
    ui.prepare_fabric(&mut f, Some(&out.join("atlas"))).unwrap_or_else(|e| panic!("{e}"));
    let meshes: Vec<_> = project.meshes.iter().map(|d| (d.name.clone(), d.def.clone())).collect();
    for (name, id) in se_render::geometry::build_meshes(&mut f, &meshes, Some(&ui)).unwrap_or_else(|e| panic!("{e}")) {
        game.name_asset(&name, id);
    }
    game.prepare_fabric(&mut f).unwrap_or_else(|e| panic!("{e}"));
    let mut job_files = vec![data.join("jobs/game.slang")];
    job_files.extend(se_game::module_jobs());
    job_files.extend(if cpu_layout { se_ui::module_jobs_cpu() } else { se_ui::module_jobs() });
    let opts = BuildOptions { out_dir: out.clone(), job_files, cpu_features: host_cpu_features() };
    let prelude = format!("{}{}", game.prelude(), ui.prelude());
    let mut m = build_jobs_with(&f.schema(), &opts, &prelude).unwrap_or_else(|e| panic!("{e}"));
    game.prepare_jobs(&f, &mut m);
    let solve = SolveOptions { phases: project.pipeline.phases.clone(), ..Default::default() };
    let mut rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 0, reserve: 1, pin: false })
        .unwrap_or_else(|e| panic!("{e:?}"));
    game.install(&mut rt).unwrap_or_else(|e| panic!("{e}"));
    ui.install(&mut rt, &game).unwrap_or_else(|e| panic!("{e}"));
    if bars {
        let j = rt.executor().job_id("attach_bars").unwrap();
        rt.executor_mut().set_uniform(j, "enabled", 1u32).unwrap();
    }
    if heavy {
        // dense waves from the start, lives to spare: hundreds of enemies (and health bars)
        use se_schema::gameplay::Value;
        for (k, v) in [("rate_start", 25.0), ("rate_growth", 1.0), ("rate_max", 60.0), ("swarm_after", 5.0), ("swarm_rate", 90.0)] {
            game.set_tuning(&mut rt, &format!("waves.{k}"), Value::Float(v)).unwrap_or_else(|e| panic!("{e}"));
        }
        game.set_tuning(&mut rt, "ship.invulnerable", Value::Int(1)).unwrap_or_else(|e| panic!("{e}"));
    }
    let mut players =
        PlayerManager::new(&game, &rt, Mode::LocalMulti { max: 4 }, "keyboard_mouse", "gamepad").unwrap_or_else(|e| panic!("{e}"));
    players.ai_min = 1; // attract mode: the AI plays while nobody does
    let mut devices = if offscreen { Devices::headless() } else { Devices::new() };

    let f = rt.fabric();
    let pat = |n: &str| f.schema().find_pattern(n).unwrap();
    let (enemy_p, bullet_p, spark_p) = (pat("enemy"), pat("bullet"), pat("spark"));
    let fr = |p: &str| f.field(p).unwrap();
    let (pos_f, score_f, best_f, restart_f) = (fr("Transform.pos"), fr("PlayerState.score"), fr("GameState.best"), fr("GameState.restart"));

    // ---- renderer -------------------------------------------------------------------------------
    let window = (!offscreen).then(|| win32::Window::new("Geometry Wars (Slang-Eng demo)", 1600, 900));
    let target = match &window {
        Some(w) => Target::Window(w),
        None => Target::Offscreen { width: 1600, height: 900 },
    };
    let mut ren =
        Renderer::new(target, rt.fabric(), &RenderConfig { validation, out_dir: out.clone(), vsync }).unwrap_or_else(|e| panic!("{e}"));
    ren.lod_px = 0.0;
    // GPU jobs (spec 12): the UI layout
    ren.load_gpu_jobs(&rt, &project.pipeline.phases, &out).unwrap_or_else(|e| panic!("{e}"));
    let (cw, ch) = ren.extent();
    devices.feed(RawEvent::Resize(cw, ch));
    if hud {
        ui.spawn_screen(&mut rt, &game, "hud").unwrap_or_else(|e| panic!("{e}"));
    }
    let perf = ui.find("hud.perf");

    // ---- game loop ------------------------------------------------------------------------------
    let mut pace = FixedStep::new(60.0);
    let dt = pace.dt();
    let mut real_t = Instant::now();
    let (mut games, mut frame, mut overflow) = (0u32, 0u64, 0u32);
    let (mut sim_ms, mut stat_steps, mut stat_frames, mut title_t) = (0.0f64, 0u32, 0u32, Instant::now());
    // window averages: GPU time per frame, CPU time of the hud and ui phases per step
    let phase = |n: &str| project.pipeline.phases.iter().position(|p| p == n).filter(|&i| i < 8);
    let (hud_i, ui_i) = (phase("hud"), phase("ui"));
    let (mut gpu_sum, mut gpu_n, mut hud_us, mut ui_us, mut render_ms) = (0.0f64, 0u32, 0u64, 0u64, 0.0f64);
    let mut cam = Camera::look_at([0.0, 40.0, 13.0], [0.0, 0.0, 1.0]);
    let mut focus = [0.0f32; 2];
    loop {
        devices.begin_frame();
        if let Some(w) = &window {
            if !w.pump() {
                break;
            }
            if w.take_resized() {
                ren.resize();
            }
            w.drain_input(|e| devices.feed(e));
            devices.poll_pads();
        }
        if frames.is_some_and(|k| frame >= k) {
            break;
        }
        // fixed 60 Hz game steps, however fast the display presents (one step per frame offscreen,
        // so captures are deterministic)
        let steps = if window.is_some() { pace.advance(real_t.elapsed().as_secs_f64()) } else { 1 };
        real_t = Instant::now();
        let (w, h) = ren.extent();
        let (vp, _) = view_projection(&cam, w as f32 / h.max(1) as f32);
        ui.set_view(&mut rt, w, h, &vp);
        for _ in 0..steps {
            // mouse players aim from their ship's screen position
            for slot in 0..se_game::MAX_PLAYERS {
                let anchor = game.pawn(&rt, slot).and_then(|p| rt.fabric().read::<[f32; 3]>(p.id(), pos_f)).map(|p| {
                    let clip = vp.map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2] + r[3]);
                    [clip[0] / clip[3], clip[1] / clip[3]]
                });
                players.set_anchor(slot, anchor);
            }
            for e in players.update(&mut game, &mut rt, &devices).unwrap_or_else(|e| panic!("{e}")) {
                match e {
                    PlayerEvent::Joined { slot, ai: false } | PlayerEvent::Source { slot, ai: false } => {
                        println!("player {} joined", slot + 1)
                    }
                    PlayerEvent::Left { slot } => println!("player {} left", slot + 1),
                    _ => {}
                }
            }
            let ts = Instant::now();
            let st = rt.run_frame(dt).unwrap_or_else(|e| panic!("{e:?}"));
            sim_ms += ts.elapsed().as_secs_f64() * 1e3;
            stat_steps += 1;
            hud_us += hud_i.map_or(0, |i| st.phase_us[i] as u64);
            ui_us += ui_i.map_or(0, |i| st.phase_us[i] as u64);
            overflow += st.world_overflow + st.records_overflow + st.pool_exhausted;
            if game.global().is_some_and(|g| rt.fabric().read::<u32>(g.id(), restart_f) == Some(1)) {
                games += 1;
                let best = game.global().and_then(|g| rt.fabric().read::<u32>(g.id(), best_f)).unwrap_or(0);
                println!("game over at frame {frame}: best {best}");
            }
        }

        // camera: tilted, drifting after the living ships
        let ships: Vec<[f32; 3]> =
            (0..se_game::MAX_PLAYERS).filter_map(|s| game.pawn(&rt, s)).filter_map(|p| rt.fabric().read(p.id(), pos_f)).collect();
        if !ships.is_empty() {
            let n = ships.len() as f32;
            let c = [ships.iter().map(|p| p[0]).sum::<f32>() / n, ships.iter().map(|p| p[2]).sum::<f32>() / n];
            focus = [focus[0] + (c[0] * 0.25 - focus[0]) * 0.05, focus[1] + (c[1] * 0.25 - focus[1]) * 0.05];
        }
        cam = Camera::look_at([focus[0], 40.0, focus[1] + 13.0], [focus[0], 0.0, focus[1] + 1.0]);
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
        stat_frames += 1;

        // diagnostics in the HUD's corner (a host text write, change-tracked like a job's)
        // every half second; offscreen every 300 frames (comparable between runs)
        if if window.is_some() { title_t.elapsed().as_secs_f32() >= 0.5 } else { frame.is_multiple_of(300) } {
            let f = rt.fabric();
            let live = |p: u16| f.pattern_live(p) as usize - rt.pool_free(p);
            let total: u32 = game.players().map(|(_, p)| f.read::<u32>(p.id(), score_f).unwrap_or(0)).sum();
            let text = format!(
                "{} enemies  {} sparks   sim {:.2} ms  gpu {:.2} ms  {:.0} fps",
                live(enemy_p),
                live(spark_p),
                sim_ms / stat_steps.max(1) as f64,
                rep.gpu.map(|g| g.gpu_ms).unwrap_or(0.0),
                stat_frames as f32 / title_t.elapsed().as_secs_f32(),
            );
            if window.is_none() {
                let ai = (0..se_game::MAX_PLAYERS).filter(|&s| players.slot(s) == Slot::Ai).count();
                let ui_quads = rep.gpu.map(|g| g.ui_quads).unwrap_or(0);
                let n = stat_steps.max(1) as f64;
                println!(
                    "window: {} enemies  sim {:.3} ms (hud {:.3}, ui {:.3})  render cpu {:.3} ms  gpu {:.3} ms  ui {} elements",
                    live(enemy_p),
                    sim_ms / n,
                    hud_us as f64 / n / 1e3,
                    ui_us as f64 / n / 1e3,
                    render_ms / stat_frames.max(1) as f64,
                    gpu_sum / gpu_n.max(1) as f64,
                    rep.gpu.map(|g| g.ui_elements).unwrap_or(0),
                );
                println!(
                    "score {total} (AI players {ai})   {} bullets  {text}   ui {} elements {ui_quads} quads   games {games}   dropped {overflow}   upload {} B",
                    live(bullet_p),
                    rep.gpu.map(|g| g.ui_elements).unwrap_or(0),
                    rep.upload.bytes
                );
            }
            if let Some(h) = perf {
                ui.set_text(&mut rt, h, &text);
            }
            (sim_ms, stat_steps, stat_frames, title_t) = (0.0, 0, 0, Instant::now());
            (gpu_sum, gpu_n, hud_us, ui_us, render_ms) = (0.0, 0, 0, 0, 0.0);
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
