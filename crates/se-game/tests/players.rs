//! Spec 10 G6, spec 14 I0–I2: devices -> InputDevices -> the gameplay module's jobs: action
//! mapping into PlayerInput of the right player; join-in, leave and disconnect, AI fill and
//! take-over, single-player attract mode. No host player logic: the test only writes devices.
mod common;
use common::out_dir;
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::{Fabric, Handle};
use se_game::Game;
use se_game::input::{DEVICE_ALL, DEVICE_KBM, DEVICE_PAD0, DevicesWriter, SOURCE_AI, SOURCE_LOCAL};
use se_input::{Devices, Pad, RawEvent, key_code, pad_button};
use se_schema::config::PlayersCfg;
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use std::path::{Path, PathBuf};

fn project() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/players")
}

struct H {
    rt: Runtime,
    game: Game,
    d: Devices,
    w: DevicesWriter,
}

fn setup(test: &str, players: PlayersCfg) -> H {
    let dir = project();
    let p = se_schema::load_project(&dir).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let (c, mut game) = Game::load(&dir).unwrap_or_else(|e| panic!("{e}"));
    game.gameplay.input.as_mut().unwrap().players = Some(players);
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    game.prepare_fabric(&mut f).unwrap();
    // the gameplay module's jobs (players, input) and the project's (ai_pilot, echo)
    let opts = BuildOptions { out_dir: out_dir(test), job_files: p.job_files(&[]), cpu_features: host_cpu_features() };
    let mut m = build_jobs_with(&f.schema(), &opts, game.prelude()).unwrap_or_else(|e| panic!("{e}"));
    game.prepare_jobs(&f, &mut m);
    let solve = SolveOptions { phases: p.pipeline.phases.clone(), ..Default::default() };
    let mut rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 2, reserve: 0, pin: false }).unwrap();
    game.install(&mut rt).unwrap();
    let devices = game.global_of(rt.fabric(), "InputDevices").expect("the input module's singleton");
    let w = DevicesWriter::new(rt.fabric(), devices).unwrap();
    H { rt, game, d: Devices::headless(), w }
}

impl H {
    /// One frame: the events and pad states, the devices into the fabric, the jobs.
    fn frame(&mut self, events: &[RawEvent], pads: &[(usize, Pad)]) {
        self.d.begin_frame();
        for &e in events {
            self.d.feed(e);
        }
        for &(k, p) in pads {
            self.d.set_pad(k, p);
        }
        self.w.write(&mut self.rt, &self.d.state());
        self.rt.run_frame(1.0 / 60.0).unwrap();
    }
    fn player(&self, slot: usize) -> Option<Handle> {
        self.game.player(self.rt.fabric(), slot)
    }
    /// (source, device) of the player in `slot`.
    fn slot(&self, slot: usize) -> Option<(u32, u32)> {
        let f = self.rt.fabric();
        let h = self.player(slot)?;
        Some((f.read(h.id(), f.field("Player.source").unwrap())?, f.read(h.id(), f.field("Player.device").unwrap())?))
    }
    fn echo<T: Copy>(&self, slot: usize, field: &str) -> T {
        let f = self.rt.fabric();
        f.read(self.player(slot).unwrap().id(), f.field(&format!("Echo.{field}")).unwrap()).unwrap()
    }
}

fn key(name: &str, down: bool) -> RawEvent {
    RawEvent::Key(key_code(name).unwrap(), down)
}

fn multi(ai_min: u32) -> PlayersCfg {
    PlayersCfg { max: 4, ai_min, ..Default::default() }
}

#[test]
fn local_players_join_play_and_leave() {
    let mut h = setup("g6_local", multi(0));
    // the keyboard joins slot 0 and moves right: the player spawns at the frame's sync point, the
    // table lists it from the next frame (it is rebuilt from the players)
    h.frame(&[key("Enter", true)], &[]);
    assert_eq!(h.player(0), None);
    h.frame(&[key("Enter", false), key("D", true)], &[]);
    assert_eq!(h.slot(0), Some((SOURCE_LOCAL, DEVICE_KBM)));
    assert_eq!(h.echo::<[f32; 2]>(0, "move"), [1.0, 0.0]);
    assert_eq!(h.echo::<u32>(0, "source"), SOURCE_LOCAL);

    // two pads join with Start and A: slots 1 and 2
    let start = Pad { connected: true, buttons: pad_button("Start").unwrap(), ..Default::default() };
    let a = Pad { connected: true, buttons: pad_button("A").unwrap(), ..Default::default() };
    h.frame(&[], &[(0, start), (2, a)]);
    h.frame(&[], &[]);
    assert_eq!((h.slot(1), h.slot(2)), (Some((SOURCE_LOCAL, DEVICE_PAD0)), Some((SOURCE_LOCAL, DEVICE_PAD0 + 2))));
    assert_eq!(h.game.players(h.rt.fabric()).len(), 3);

    // each player gets its own device: pad 0 pushes up, pad 2 pulls the trigger for three frames
    let up = Pad { connected: true, left: [0.0, 1.0], ..Default::default() };
    let trigger = Pad { connected: true, rt: 0.9, ..Default::default() };
    for _ in 0..3 {
        h.frame(&[], &[(0, up), (2, trigger)]);
    }
    assert_eq!(h.echo::<[f32; 2]>(1, "move"), [0.0, 1.0]);
    assert_eq!(h.echo::<[f32; 2]>(0, "move"), [1.0, 0.0], "the keyboard player is unaffected");
    assert_eq!(h.echo::<u32>(2, "presses"), 1, "held three frames: pressed once");
    assert_eq!(h.echo::<u32>(0, "presses"), 0);

    // pad 0 disconnects: its player is despawned and the slot freed
    let p1 = h.player(1).unwrap();
    h.frame(&[], &[(0, Pad::default())]);
    assert!(!h.rt.fabric().is_alive(p1));
    assert_eq!(h.player(1), None);
    // the keyboard leaves with Backspace; it can join again (into the lowest free slot)
    h.frame(&[key("Backspace", true)], &[]);
    assert_eq!(h.player(0), None);
    h.frame(&[key("Backspace", false), key("Enter", true)], &[]);
    h.frame(&[key("Enter", false)], &[]);
    assert_eq!(h.slot(0), Some((SOURCE_LOCAL, DEVICE_KBM)));
}

#[test]
fn the_ai_fills_empty_slots_and_humans_take_over() {
    let mut h = setup("g6_ai", multi(1));
    h.frame(&[], &[]);
    h.frame(&[], &[]);
    assert_eq!(h.slot(0), Some((SOURCE_AI, DEVICE_ALL)));
    // the AI job filled PlayerInput; the same echo job read it
    assert_eq!((h.echo::<[f32; 2]>(0, "move"), h.echo::<u32>(0, "source")), ([0.0, -1.0], SOURCE_AI));
    // a human joins: the AI slot is taken over (same player instance), no AI is needed any more
    let p0 = h.player(0).unwrap();
    h.frame(&[key("Enter", true), key("A", true)], &[]);
    h.frame(&[], &[]);
    assert_eq!(h.player(0), Some(p0));
    assert_eq!(h.slot(0), Some((SOURCE_LOCAL, DEVICE_KBM)));
    assert_eq!((h.echo::<[f32; 2]>(0, "move"), h.echo::<u32>(0, "source")), ([-1.0, 0.0], SOURCE_LOCAL));
    assert_eq!(h.game.players(h.rt.fabric()).len(), 1);
    // the human leaves: the AI comes back (a new player, next frame)
    h.frame(&[key("A", false), key("Backspace", true)], &[]);
    assert_eq!(h.player(0), None);
    h.frame(&[key("Backspace", false)], &[]);
    h.frame(&[], &[]);
    assert_eq!(h.slot(0), Some((SOURCE_AI, DEVICE_ALL)));
}

#[test]
fn single_player_attract_mode() {
    let mut h = setup("g6_single", PlayersCfg { max: 1, ai_min: 1, attract_after: 5, ..Default::default() });
    // every device drives slot 0
    let up = Pad { connected: true, left: [0.0, 1.0], ..Default::default() };
    h.frame(&[], &[(3, up)]);
    h.frame(&[], &[(3, up)]);
    assert_eq!(h.slot(0), Some((SOURCE_LOCAL, DEVICE_ALL)));
    assert_eq!(h.echo::<[f32; 2]>(0, "move"), [0.0, 1.0]);
    // idle: after five frames the AI plays
    let rest = Pad { connected: true, ..Default::default() };
    let p0 = h.player(0).unwrap();
    for _ in 0..7 {
        h.frame(&[], &[(3, rest)]);
    }
    assert_eq!(h.slot(0), Some((SOURCE_AI, DEVICE_ALL)));
    assert_eq!(h.echo::<u32>(0, "source"), SOURCE_AI);
    // any input hands it back (the same player)
    h.frame(&[key("W", true)], &[]);
    h.frame(&[], &[]);
    assert_eq!(h.player(0), Some(p0));
    assert_eq!(h.slot(0), Some((SOURCE_LOCAL, DEVICE_ALL)));
    assert_eq!(h.echo::<[f32; 2]>(0, "move"), [0.0, 1.0]);
}

#[test]
fn rules_change_while_running() {
    let mut h = setup("g6_rules", multi(0));
    h.frame(&[], &[]);
    assert_eq!(h.player(0), None);
    h.game.set_players(&mut h.rt, Some(multi(2))).unwrap();
    h.frame(&[], &[]);
    h.frame(&[], &[]);
    assert_eq!((h.slot(0), h.slot(1)), (Some((SOURCE_AI, DEVICE_ALL)), Some((SOURCE_AI, DEVICE_ALL))));
}
