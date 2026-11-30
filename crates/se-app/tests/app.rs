//! The app shell (spec 14 K2, K3): projects open and run without game Rust; the engine state
//! (Viewport, EngineStats, Camera) lives in the fabric; maps drive startup spawns and tuning.
use se_app::se_schema::gameplay::Value;
use se_app::{App, Options};
use std::path::{Path, PathBuf};

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name)
}

fn opts(test: &str, frames: u64) -> Options {
    Options {
        offscreen: true,
        frames: Some(frames),
        out_dir: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-app").join(test)),
        ..Default::default()
    }
}

#[test]
fn options_parse() {
    let args = ["--frames", "10", "--offscreen", "--opt", "ui.cpu_layout", "--set", "hud.bars=0", "--var", "map=maze", "--report"];
    let o = Options::parse(args.iter().map(|s| s.to_string())).unwrap();
    assert_eq!(o.frames, Some(10));
    assert!(o.offscreen && o.report);
    assert_eq!(o.opts, ["ui.cpu_layout"]);
    assert_eq!(o.sets, [("hud.bars".to_string(), "0".to_string())]);
    assert_eq!(o.vars.get("map").map(String::as_str), Some("maze"));
    assert!(Options::parse(["--bogus".to_string()]).is_err());
}

#[test]
fn geowars_runs_from_data_with_engine_state_in_the_fabric() {
    let mut o = opts("geowars", 320);
    let png = Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-app-geowars.png");
    let _ = std::fs::remove_file(&png);
    o.capture = Some(png.clone());
    o.sets.push(("hud.bars".into(), "0".into()));
    let mut app = App::open(&example("geowars"), o).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(app.game.tuning("hud.bars"), Some(Value::Int(0)), "--set overrides tuning");
    app.run().unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(app.frame, 320);
    assert!(png.is_file(), "capture written");

    let f = app.rt.fabric();
    let engine = app.game.global_of(f, "EngineStats").expect("the core module's engine singleton");
    // the stats were written at frame 300; the frame counter every frame
    assert_eq!(f.read::<u32>(engine.id(), f.field("EngineStats.frame").unwrap()), Some(319));
    assert!(f.read::<f32>(engine.id(), f.field("EngineStats.sim_ms").unwrap()).unwrap() > 0.0);
    let view = app.game.global_of(f, "Viewport").unwrap();
    assert_eq!(f.read::<[f32; 2]>(view.id(), f.field("Viewport.size").unwrap()), Some([1600.0, 900.0]));
    // camera_follow (a job) keeps the camera 40 units over the arena
    let cam = app.camera();
    assert_eq!(cam.eye[1], 40.0);
    assert_eq!(cam.target[1], 0.0);
    // the AI keeps a player (attract mode: input players.ai_min = 1, the player_slots job)
    assert!(!app.game.players(app.rt.fabric()).is_empty());
}

#[test]
fn towers_map_drives_tiles_towers_and_tuning() {
    let mut app = App::open(&example("towers"), opts("towers", 120)).unwrap_or_else(|e| panic!("{e}"));
    let map = app.game.active_map().map(|(_, m)| m.clone()).unwrap();
    let count = |c: char| map.cells_of(c).len();
    assert_eq!(app.game.tuning("level.spawns"), Some(Value::Int(count('S') as i64)));
    let exit = map.cells_of('E')[0];
    let want: Vec<f64> = map.center(exit.0, exit.1).iter().map(|&v| v as f64).collect();
    assert_eq!(app.game.tuning("level.exit"), Some(Value::List(want)));
    let f = app.rt.fabric();
    let s = f.schema();
    // one tile per cell, a tower per site
    assert_eq!(f.pattern_live(s.find_pattern("tile").unwrap()) as usize, map.width() * map.height());
    assert_eq!(f.pattern_live(s.find_pattern("tower").unwrap()) as usize, count('G') + count('F'));
    app.run().unwrap_or_else(|e| panic!("{e}"));
    let gs = app.game.global_of(app.rt.fabric(), "GameState").unwrap();
    let f = app.rt.fabric();
    assert!(f.read::<u32>(gs.id(), f.field("GameState.spawned").unwrap()).unwrap() > 0, "waves spawn");
    assert_eq!(app.camera().eye, [0.0, 64.0, 30.0], "camera_fix");
}

#[test]
fn the_maze_is_a_variable() {
    let mut o = opts("towers-maze", 2);
    o.vars.insert("map".into(), "maze".into());
    let app = App::open(&example("towers"), o).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(app.game.active_map().map(|m| m.0), Some("maze"));
    let mut bad = opts("towers-bad", 2);
    bad.vars.insert("map".into(), "nosuch".into());
    assert!(App::open(&example("towers"), bad).is_err());
}
