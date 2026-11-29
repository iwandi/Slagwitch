//! Spec 09 §5: kinematic bodies moved by animation resolvers. A platform carries a box (waking it
//! when it starts), is never pushed, never collides with statics and keeps its animation clock's
//! speed in bullet time; a turntable follows a rotation clip.
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{CLOCK_WORLD, Executor};
use se_fabric::Fabric;
use se_physics::{BodyDef, Fields, Shape};
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const DT: f32 = 1.0 / 64.0;
const CLAMP: u32 = 1;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/kinematic")
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

fn module(test: &str) -> JobModule {
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-physics").join(test),
        job_files: vec![se_physics::job_file(), data().join("jobs/platforms.slang")],
        cpu_features: host_cpu_features(),
    };
    build_jobs(&fabric().schema(), &opts).unwrap_or_else(|e| panic!("build_jobs:\n{e}"))
}

fn runtime(m: &JobModule, f: Fabric) -> Runtime {
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let mut ex = Executor::load(m.clone()).unwrap();
    se_physics::configure(&mut ex, [0.0, -10.0, 0.0], 2.5, 100.0).unwrap();
    let opts = SolveOptions {
        phases: p.phases,
        repeat: p.repeat.into_iter().collect(),
        phase_clocks: p.phase_clocks.into_iter().collect(),
        ..Default::default()
    };
    Runtime::new(f, ex, &opts, RuntimeConfig { threads: 4, reserve: 0, pin: false }).unwrap_or_else(|e| panic!("{}", e.join("\n")))
}

fn spawn(f: &mut Fabric, pattern: &str, d: BodyDef) -> u32 {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 1, |r| ids.extend(r)).unwrap();
    Fields::new(f).write(f, ids[0], &d);
    ids[0]
}

fn get<T: Copy>(rt: &Runtime, id: u32, path: &str) -> T {
    rt.fabric().read(id, rt.fabric().field(path).unwrap()).unwrap()
}

fn set<T: Copy>(rt: &mut Runtime, id: u32, path: &str, v: T) {
    let f = rt.fabric_mut();
    let field = f.field(path).unwrap();
    f.write(id, field, v);
}

/// A ground slab with its top at y = 0, and a kinematic platform box at `pos`.
fn scene(f: &mut Fabric, pos: [f32; 3], half: [f32; 3]) -> u32 {
    spawn(f, "static", BodyDef::new([0.0, -0.5, 0.0], Shape::Box([30.0, 0.5, 30.0])));
    spawn(f, "platform", BodyDef { kinematic: true, ..BodyDef::new(pos, Shape::Box(half)) })
}

/// Plays a position clip on the platform's animator (on the game clock, clamped).
fn play(rt: &mut Runtime, id: u32, keys: &[(f32, [f32; 3])], speed: f32) {
    let clip = rt.executor_mut().add_clip("Transform.pos", keys).unwrap();
    set(rt, id, "Animator_Transform_pos.clip", clip);
    set(rt, id, "Animator_Transform_pos.wrap", CLAMP);
    set(rt, id, "Animator_Transform_pos.speed", speed);
    // the rotation channel holds the current orientation
    let rot: [f32; 4] = get(rt, id, "Transform.rot");
    let still = rt.executor_mut().add_clip("Transform.rot", &[(0.0f32, rot)]).unwrap();
    set(rt, id, "Animator_Transform_rot.clip", still);
}

#[test]
fn a_kinematic_platform_carries_a_box() {
    let m = module("kinematic_lift");
    let mut f = fabric();
    let lift = scene(&mut f, [0.0, 0.5, 0.0], [2.0, 0.25, 2.0]);
    let crate_ = spawn(&mut f, "dynamic", BodyDef::new([0.0, 1.26, 0.0], Shape::Box([0.5, 0.5, 0.5])));
    let mut rt = runtime(&m, f);
    play(&mut rt, lift, &[(0.0, [0.0, 0.5, 0.0]), (1.0, [0.0, 1.5, 0.0])], 0.0);
    // the platform holds still; the box comes to rest on it and falls asleep, the platform does not
    for _ in 0..192 {
        rt.run_frame(DT).unwrap();
    }
    let sleeping = rt.fabric().schema().find_component("Sleeping").unwrap();
    assert!(rt.fabric().has(crate_, sleeping), "the box sleeps on the still platform");
    assert!(!rt.fabric().has(lift, sleeping), "kinematic bodies never sleep");
    assert_eq!(get::<[f32; 3]>(&rt, lift, "Transform.pos"), [0.0, 0.5, 0.0], "the box does not push the platform");
    // the lift goes up 1 m in 1 s, exactly along its clip, and wakes and carries the box
    set(&mut rt, lift, "Animator_Transform_pos.speed", 1.0f32);
    for k in 1..=80 {
        rt.run_frame(DT).unwrap();
        let p: [f32; 3] = get(&rt, lift, "Transform.pos");
        let want = 0.5 + (k as f32 * DT).min(1.0);
        assert!((p[1] - want).abs() < 1e-4 && p[0] == 0.0 && p[2] == 0.0, "frame {k}: {p:?}, want y {want}");
    }
    assert!(!rt.fabric().has(crate_, sleeping), "the moving platform woke the box");
    let b: [f32; 3] = get(&rt, crate_, "Transform.pos");
    assert!((b[1] - 2.25).abs() < 0.03 && b[0].abs() < 0.02 && b[2].abs() < 0.02, "the box rode up: {b:?}");
    let v: [f32; 16] = get(&rt, lift, "Body.state");
    assert!(v[..3].iter().all(|x| x.abs() < 1e-3), "stopped at the clip's end: {:?}", &v[..3]);
}

#[test]
fn kinematic_bodies_keep_their_clock_and_ignore_statics() {
    let m = module("kinematic_slide");
    let mut f = fabric();
    // resting on the ground: kinematic bodies and statics never form contacts
    let slider = scene(&mut f, [0.0, 0.25, 0.0], [1.0, 0.25, 1.0]);
    let mut rt = runtime(&m, f);
    play(&mut rt, slider, &[(0.0, [0.0, 0.25, 0.0]), (2.0, [4.0, 0.25, 0.0])], 1.0);
    // bullet time: the world steps a quarter as far; the slider, animated on game time, keeps going
    rt.clocks_mut().set_scale(CLOCK_WORLD, 0.25);
    for k in 1..=64 {
        rt.run_frame(DT).unwrap();
        let p: [f32; 3] = get(&rt, slider, "Transform.pos");
        let want = 2.0 * k as f32 * DT;
        assert!((p[0] - want).abs() < 1e-4 && (p[1] - 0.25).abs() < 1e-5, "frame {k}: {p:?}");
    }
    let contact = rt.fabric().schema().find_pattern("contact").unwrap();
    let pairs = (0..rt.fabric().id_page_end() << 8).filter(|&id| rt.fabric().pattern_of(id) == contact).count();
    assert_eq!(pairs, 0, "no contact between a kinematic body and the ground");
}

#[test]
fn a_kinematic_turntable_follows_its_rotation() {
    let m = module("kinematic_turn");
    let mut f = fabric();
    let table = scene(&mut f, [0.0, 0.5, 0.0], [1.5, 0.1, 1.5]);
    let mut rt = runtime(&m, f);
    play(&mut rt, table, &[(0.0, [0.0, 0.5, 0.0])], 1.0);
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let turn = rt.executor_mut().add_clip("Transform.rot", &[(0.0f32, [0.0f32, 0.0, 0.0, 1.0]), (1.0, [0.0, h, 0.0, h])]).unwrap();
    set(&mut rt, table, "Animator_Transform_rot.clip", turn);
    set(&mut rt, table, "Animator_Transform_rot.wrap", CLAMP);
    for k in 1..=64 {
        rt.run_frame(DT).unwrap();
        if k == 32 {
            // halfway: 45 degrees about y
            let a = std::f32::consts::FRAC_PI_8;
            let q: [f32; 4] = get(&rt, table, "Transform.rot");
            let err = q.iter().zip([0.0, a.sin(), 0.0, a.cos()]).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
            assert!(err < 2e-3, "{q:?}");
        }
    }
    let q: [f32; 4] = get(&rt, table, "Transform.rot");
    assert!((q[1] - h).abs() < 2e-3 && (q[3] - h).abs() < 2e-3, "{q:?}");
    assert!(get::<[f32; 3]>(&rt, table, "Transform.pos").iter().zip([0.0, 0.5, 0.0]).all(|(x, y)| (x - y).abs() < 1e-5));
}

/// Kinematic velocities last one world step: a body moved by a track stops where the track ends
/// (it is despawned), instead of drifting on with its last velocity.
#[test]
fn a_kinematic_body_stops_when_its_track_ends() {
    let m = module("kinematic_track");
    let mut f = fabric();
    let body = scene(&mut f, [0.0, 2.0, 0.0], [0.5, 0.5, 0.5]);
    let mut rt = runtime(&m, f);
    play(&mut rt, body, &[(0.0, [0.0, 2.0, 0.0])], 0.0);
    set(&mut rt, body, "Animator_Transform_pos.clip", u32::MAX); // no animator clip: tracks only
    let clip = rt.executor_mut().add_clip("Transform.pos", &[(0.0f32, [0.0f32, 2.0, 0.0]), (1.0, [3.0, 2.0, 0.0])]).unwrap();
    let t = {
        let f = rt.fabric_mut();
        let p = f.schema().find_pattern("track").unwrap();
        let mut ids = Vec::new();
        f.spawn(p, 1, |r| ids.extend(r)).unwrap();
        ids[0]
    };
    let h = rt.fabric().handle(body).0;
    set(&mut rt, t, "Track_Transform_pos.target", h);
    set(&mut rt, t, "Track_Transform_pos.clip", clip);
    set(&mut rt, t, "Track_Transform_pos.wrap", CLAMP);
    for _ in 0..32 {
        rt.run_frame(DT).unwrap();
    }
    let p: [f32; 3] = get(&rt, body, "Transform.pos");
    assert!((p[0] - 1.5).abs() < 1e-4, "halfway along the track: {p:?}");
    let th = rt.fabric().handle(t);
    rt.commands().despawn(th);
    for _ in 0..16 {
        rt.run_frame(DT).unwrap();
    }
    let q: [f32; 3] = get(&rt, body, "Transform.pos");
    assert!((q[0] - p[0]).abs() < 0.05, "stopped soon after the track went away: {p:?} -> {q:?}");
}

/// Joints to kinematic bodies: a ball on a 1 m rod hangs from a platform that moves sideways; the
/// ball follows and the rod keeps its length, while the platform keeps its path.
#[test]
fn joints_hang_from_kinematic_bodies() {
    let m = module("kinematic_joint");
    let mut f = fabric();
    let deck = scene(&mut f, [0.0, 4.0, 0.0], [1.0, 0.1, 1.0]);
    let ball = spawn(&mut f, "dynamic", BodyDef::new([0.0, 2.9, 0.0], Shape::Sphere(0.2)));
    let mut rod = se_physics::JointDef::new(se_physics::JointKind::Distance, [0.0, -0.1, 0.0], [0.0; 3]);
    rod.min_length = 1.0;
    rod.max_length = 1.0;
    rod.rest_length = 1.0;
    let (hd, hb) = (f.handle(deck), f.handle(ball));
    se_physics::spawn_joints(&mut f, &[(hd, hb, rod)]);
    let mut rt = runtime(&m, f);
    play(&mut rt, deck, &[(0.0, [0.0, 4.0, 0.0]), (1.0, [2.0, 4.0, 0.0])], 1.0);
    let mut worst = 0.0f32;
    for _ in 0..192 {
        rt.run_frame(DT).unwrap();
        let (a, b): ([f32; 3], [f32; 3]) = (get(&rt, deck, "Transform.pos"), get(&rt, ball, "Transform.pos"));
        let len = ((a[0] - b[0]).powi(2) + (a[1] - 0.1 - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        worst = worst.max((len - 1.0).abs());
    }
    let (a, b): ([f32; 3], [f32; 3]) = (get(&rt, deck, "Transform.pos"), get(&rt, ball, "Transform.pos"));
    assert!((a[0] - 2.0).abs() < 1e-4 && (a[1] - 4.0).abs() < 1e-5, "the platform keeps its path: {a:?}");
    assert!(worst < 0.02, "the rod stretched by {worst}");
    assert!(b[0] > 1.0 && b[1] < a[1], "the ball followed and hangs below: {b:?}");
}
