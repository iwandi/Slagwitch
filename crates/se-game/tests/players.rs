//! Spec 10 G6: devices -> action mapping -> PlayerInput of the right player; join-in, leave and
//! disconnect, AI fill and take-over, single-player attract mode.
mod common;
use common::out_dir;
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_game::Game;
use se_game::players::{Mode, PlayerEvent, PlayerManager, SOURCE_AI, SOURCE_LOCAL, Slot};
use se_input::{Devices, Pad, RawEvent, Source, key_code, pad_button};
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use std::path::{Path, PathBuf};

fn project() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/players")
}

fn setup(test: &str) -> (Runtime, Game) {
    let dir = project();
    let (c, mut game) = Game::load(&dir).unwrap_or_else(|e| panic!("{e}"));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    game.prepare_fabric(&mut f).unwrap();
    let mut files = vec![dir.join("jobs/players.slang")];
    files.extend(se_game::module_jobs());
    let opts = BuildOptions { out_dir: out_dir(test), job_files: files, cpu_features: host_cpu_features() };
    let mut m = build_jobs_with(&f.schema(), &opts, game.prelude()).unwrap_or_else(|e| panic!("{e}"));
    game.prepare_jobs(&f, &mut m);
    let solve = SolveOptions { phases: se_schema::load_project(&dir).unwrap().pipeline.phases, ..Default::default() };
    let mut rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 2, reserve: 0, pin: false }).unwrap();
    game.install(&mut rt).unwrap();
    (rt, game)
}

/// One frame: the events and pad states, the manager, the jobs.
fn frame(rt: &mut Runtime, game: &mut Game, pm: &mut PlayerManager, d: &mut Devices, events: &[RawEvent]) -> Vec<PlayerEvent> {
    frame_pads(rt, game, pm, d, events, &[])
}

fn frame_pads(
    rt: &mut Runtime,
    game: &mut Game,
    pm: &mut PlayerManager,
    d: &mut Devices,
    events: &[RawEvent],
    pads: &[(usize, Pad)],
) -> Vec<PlayerEvent> {
    d.begin_frame();
    for &e in events {
        d.feed(e);
    }
    for &(k, p) in pads {
        d.set_pad(k, p);
    }
    let ev = pm.update(game, rt, d).unwrap();
    rt.run_frame(1.0 / 60.0).unwrap();
    ev
}

fn echo<T: Copy>(rt: &Runtime, game: &Game, slot: usize, field: &str) -> T {
    let f = rt.fabric();
    f.read(game.player(slot).unwrap().id(), f.field(&format!("Echo.{field}")).unwrap()).unwrap()
}

fn key(name: &str, down: bool) -> RawEvent {
    RawEvent::Key(key_code(name).unwrap(), down)
}

#[test]
fn local_players_join_play_and_leave() {
    let (mut rt, mut game) = setup("g6_local");
    let mut pm = PlayerManager::new(&game, &rt, Mode::LocalMulti { max: 4 }, "keyboard_mouse", "gamepad").unwrap();
    let mut d = Devices::headless();
    // the keyboard joins slot 0 and moves right
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[key("Enter", true)]);
    assert_eq!(ev, [PlayerEvent::Joined { slot: 0, ai: false }]);
    assert_eq!(pm.slot(0), Slot::Local(Source::KeyboardMouse));
    frame(&mut rt, &mut game, &mut pm, &mut d, &[key("Enter", false), key("D", true)]);
    assert_eq!(echo::<[f32; 2]>(&rt, &game, 0, "move"), [1.0, 0.0]);
    assert_eq!(echo::<u32>(&rt, &game, 0, "source"), SOURCE_LOCAL);

    // two pads join with Start and A: slots 1 and 2
    let start = Pad { connected: true, buttons: pad_button("Start").unwrap(), ..Default::default() };
    let a = Pad { connected: true, buttons: pad_button("A").unwrap(), ..Default::default() };
    let ev = frame_pads(&mut rt, &mut game, &mut pm, &mut d, &[], &[(0, start), (2, a)]);
    assert_eq!(ev, [PlayerEvent::Joined { slot: 1, ai: false }, PlayerEvent::Joined { slot: 2, ai: false }]);
    assert_eq!((pm.slot(1), pm.slot(2)), (Slot::Local(Source::Pad(0)), Slot::Local(Source::Pad(2))));
    assert_eq!(game.players().count(), 3);

    // each player gets its own device: pad 0 pushes up, pad 2 pulls the trigger for three frames
    let up = Pad { connected: true, left: [0.0, 1.0], ..Default::default() };
    let trigger = Pad { connected: true, rt: 0.9, ..Default::default() };
    for _ in 0..3 {
        frame_pads(&mut rt, &mut game, &mut pm, &mut d, &[], &[(0, up), (2, trigger)]);
    }
    assert_eq!(echo::<[f32; 2]>(&rt, &game, 1, "move"), [0.0, 1.0]);
    assert_eq!(echo::<[f32; 2]>(&rt, &game, 0, "move"), [1.0, 0.0], "the keyboard player is unaffected");
    assert_eq!(echo::<u32>(&rt, &game, 2, "presses"), 1, "held three frames: pressed once");
    assert_eq!(echo::<u32>(&rt, &game, 0, "presses"), 0);

    // pad 0 disconnects: its slot is freed and its player despawned
    let p1 = game.player(1).unwrap();
    let ev = frame_pads(&mut rt, &mut game, &mut pm, &mut d, &[], &[(0, Pad::default())]);
    assert_eq!(ev, [PlayerEvent::Left { slot: 1 }]);
    assert_eq!(pm.slot(1), Slot::Empty);
    assert!(!rt.fabric().is_alive(p1));
    // the keyboard leaves with Backspace; it can join again (into the lowest free slot)
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[key("Backspace", true)]);
    assert_eq!(ev, [PlayerEvent::Left { slot: 0 }]);
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[key("Backspace", false), key("Enter", true)]);
    assert_eq!(ev, [PlayerEvent::Joined { slot: 0, ai: false }]);
}

#[test]
fn the_ai_fills_empty_slots_and_humans_take_over() {
    let (mut rt, mut game) = setup("g6_ai");
    let mut pm = PlayerManager::new(&game, &rt, Mode::LocalMulti { max: 4 }, "keyboard_mouse", "gamepad").unwrap();
    pm.ai_min = 1;
    let mut d = Devices::headless();
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[]);
    assert_eq!(ev, [PlayerEvent::Joined { slot: 0, ai: true }]);
    frame(&mut rt, &mut game, &mut pm, &mut d, &[]);
    // the AI job filled PlayerInput; the same echo job read it
    assert_eq!((echo::<[f32; 2]>(&rt, &game, 0, "move"), echo::<u32>(&rt, &game, 0, "source")), ([0.0, -1.0], SOURCE_AI));
    // a human joins: the AI slot is taken over (same player instance), no AI is needed any more
    let p0 = game.player(0).unwrap();
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[key("Enter", true), key("A", true)]);
    assert_eq!(ev, [PlayerEvent::Source { slot: 0, ai: false }]);
    frame(&mut rt, &mut game, &mut pm, &mut d, &[]);
    assert_eq!(game.player(0), Some(p0));
    assert_eq!((echo::<[f32; 2]>(&rt, &game, 0, "move"), echo::<u32>(&rt, &game, 0, "source")), ([-1.0, 0.0], SOURCE_LOCAL));
    // the human leaves: the AI comes back
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[key("A", false), key("Backspace", true)]);
    assert_eq!(ev, [PlayerEvent::Left { slot: 0 }, PlayerEvent::Joined { slot: 0, ai: true }]);
}

#[test]
fn single_player_attract_mode() {
    let (mut rt, mut game) = setup("g6_single");
    let mut pm = PlayerManager::new(&game, &rt, Mode::Single, "keyboard_mouse", "gamepad").unwrap();
    pm.ai_min = 1;
    pm.attract_after = 5;
    let mut d = Devices::headless();
    // every device drives slot 0
    let up = Pad { connected: true, left: [0.0, 1.0], ..Default::default() };
    frame_pads(&mut rt, &mut game, &mut pm, &mut d, &[], &[(3, up)]);
    frame_pads(&mut rt, &mut game, &mut pm, &mut d, &[], &[(3, up)]);
    assert_eq!(pm.slot(0), Slot::Local(Source::All));
    assert_eq!(echo::<[f32; 2]>(&rt, &game, 0, "move"), [0.0, 1.0]);
    // idle: after five frames the AI plays
    let rest = Pad { connected: true, ..Default::default() };
    let mut events = Vec::new();
    for _ in 0..7 {
        events.extend(frame_pads(&mut rt, &mut game, &mut pm, &mut d, &[], &[(3, rest)]));
    }
    assert_eq!(events, [PlayerEvent::Source { slot: 0, ai: true }]);
    assert_eq!(echo::<u32>(&rt, &game, 0, "source"), SOURCE_AI);
    // any input hands it back
    let ev = frame(&mut rt, &mut game, &mut pm, &mut d, &[key("W", true)]);
    assert_eq!(ev, [PlayerEvent::Source { slot: 0, ai: false }]);
    frame(&mut rt, &mut game, &mut pm, &mut d, &[]);
    assert_eq!(echo::<[f32; 2]>(&rt, &game, 0, "move"), [0.0, 1.0]);
}
