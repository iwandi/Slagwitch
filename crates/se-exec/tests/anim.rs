//! Spec 09 §4 (A0, A1): asset blobs for jobs, and channel animation: animators and tracks on
//! their own clocks, layered blends of tracks, resolvers chosen by instance kind (a kinematic one
//! for bodies), rotation and step interpolation, events, coverage checks, determinism.
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_exec::{CLOCK_GAME, CLOCK_UI, CLOCK_WORLD, Executor};
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const LOOP: u32 = 0;
const CLAMP: u32 = 1;
const ADD: u32 = 1;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/anim")
}

fn options() -> SolveOptions {
    let p = se_schema::load_project(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e))).pipeline;
    SolveOptions { phases: p.phases, phase_clocks: p.phase_clocks.into_iter().collect(), ..Default::default() }
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

fn build(test: &str, files: &[&str]) -> Result<JobModule, String> {
    let f = fabric();
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-exec").join(test),
        job_files: files.iter().map(|x| data().join(x)).collect(),
        cpu_features: host_cpu_features(),
    };
    build_jobs(&f.schema(), &opts)
}

fn runtime(m: &JobModule, threads: usize) -> Runtime {
    let ex = Executor::load(m.clone()).unwrap();
    Runtime::new(fabric(), ex, &options(), RuntimeConfig { threads, reserve: 0, pin: false }).unwrap_or_else(|e| panic!("{}", e.join("\n")))
}

fn spawn(rt: &mut Runtime, pattern: &str, n: u32) -> Vec<u32> {
    let f = rt.fabric_mut();
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

fn set<T: Copy>(rt: &mut Runtime, id: u32, path: &str, v: T) {
    let f = rt.fabric_mut();
    let field = f.field(path).unwrap_or_else(|| panic!("no field {path}"));
    f.write(id, field, v);
}

fn get<T: Copy>(rt: &Runtime, id: u32, path: &str) -> T {
    let f = rt.fabric();
    f.read(id, f.field(path).unwrap_or_else(|| panic!("no field {path}"))).unwrap()
}

/// Adds component `comp` to instance `id` (optional components).
fn add(rt: &mut Runtime, id: u32, comp: &str) {
    let f = rt.fabric_mut();
    let c = f.schema().find_component(comp).unwrap();
    f.add_component(f.handle(id), c).unwrap();
}

fn near<const N: usize>(a: [f32; N], b: [f32; N], eps: f32) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() <= eps)
}

/// A track instance animating Transform.pos of `target`.
fn track(rt: &mut Runtime, target: u32, clip: u32, weight: f32, layer: u32, mode: u32) -> u32 {
    let t = spawn(rt, "track", 1)[0];
    let h = rt.fabric().handle(target).0;
    set(rt, t, "Track_Transform_pos.target", h);
    set(rt, t, "Track_Transform_pos.clip", clip);
    set(rt, t, "Track_Transform_pos.weight", weight);
    set(rt, t, "Track_Transform_pos.layer", layer);
    set(rt, t, "Track_Transform_pos.mode", mode);
    t
}

#[test]
fn jobs_sample_shared_assets() {
    let m = build("anim_assets", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let s = spawn(&mut rt, "sampler", 3);
    let ex = rt.executor_mut();
    let c0 = ex.add_asset_of("Curve", &[[0.0f32, 0.0], [1.0, 10.0]]).unwrap();
    let c1 = ex.add_asset_of("Curve", &[[0.0f32, 5.0], [2.0, 1.0], [4.0, 3.0]]).unwrap();
    assert_eq!((c0, c1), (0, 1));
    assert!(ex.add_asset_of("Curve", &[1.0f32]).is_err(), "elements must have the asset's layout");
    for (i, (curve, at)) in [(c0, 0.25f32), (c1, 3.0), (7, 0.5)].into_iter().enumerate() {
        set(&mut rt, s[i], "Sampler.curve", curve);
        set(&mut rt, s[i], "Sampler.at", at);
    }
    rt.run_frame(0.1).unwrap();
    assert_eq!(get::<f32>(&rt, s[0], "Sampler.value"), 2.5);
    assert_eq!(get::<f32>(&rt, s[1], "Sampler.value"), 2.0);
    assert_eq!((get::<f32>(&rt, s[2], "Sampler.value"), get::<u32>(&rt, s[2], "Sampler.keys")), (-1.0, 0), "an unknown id has no elements");
    assert_eq!(get::<u32>(&rt, s[1], "Sampler.keys"), 3);
    // replacing a blob: every job sees the new data next frame
    let ty = rt.executor().asset_type("Curve").unwrap();
    let bytes: Vec<u8> = [0.0f32, 100.0].iter().flat_map(|x| x.to_ne_bytes()).collect();
    rt.executor_mut().set_asset(ty, c0, &bytes).unwrap();
    rt.run_frame(0.1).unwrap();
    assert_eq!(get::<f32>(&rt, s[0], "Sampler.value"), 100.0);
    assert_eq!(get::<f32>(&rt, s[1], "Sampler.value"), 2.0, "other blobs are unchanged");
}

#[test]
fn animations_run_on_their_own_clocks() {
    let m = build("anim_clocks", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 3);
    let (door, light, widget) = (spawn(&mut rt, "door", 1)[0], spawn(&mut rt, "light", 1)[0], spawn(&mut rt, "widget", 1)[0]);
    // clips of 2 s whose values equal the clip time (times 1, 2, 3, 4 per lane)
    let ex = rt.executor_mut();
    let cd = ex.add_clip("Door.open", &[(0.0f32, 0.0f32), (2.0, 2.0)]).unwrap();
    let cl = ex.add_clip("Light.color", &[(0.0f32, [0.0f32; 4]), (2.0, [2.0, 4.0, 6.0, 8.0])]).unwrap();
    let cw = ex.add_clip("Widget.pos", &[(0.0f32, [0.0f32; 2]), (2.0, [2.0, -2.0])]).unwrap();
    assert!(ex.add_clip("Door.open", &[(1.0f32, 0.0f32), (0.5, 1.0)]).is_err(), "keys must be ascending");
    assert!(ex.add_clip("Door.open", &[(0.0f32, [0.0f32; 2])]).is_err(), "values must have the field's type");
    for (id, a, clip, clock) in [
        (door, "Animator_Door_open", cd, CLOCK_WORLD),
        (light, "Animator_Light_color", cl, CLOCK_GAME),
        (widget, "Animator_Widget_pos", cw, CLOCK_UI),
    ] {
        set(&mut rt, id, &format!("{a}.clip"), clip);
        set(&mut rt, id, &format!("{a}.clock"), clock as u32);
        set(&mut rt, id, &format!("{a}.wrap"), CLAMP);
    }
    let state = |rt: &Runtime| {
        (get::<f32>(rt, door, "Door.open"), get::<[f32; 4]>(rt, light, "Light.color")[0], get::<[f32; 2]>(rt, widget, "Widget.pos")[0])
    };
    for _ in 0..5 {
        rt.run_frame(0.1).unwrap();
    }
    let (d, l, w) = state(&rt);
    assert!((d - 0.5).abs() < 1e-5 && (l - 0.5).abs() < 1e-5 && (w - 0.5).abs() < 1e-5, "{d} {l} {w}");
    assert!(near(get::<[f32; 4]>(&rt, light, "Light.color"), [0.5, 1.0, 1.5, 2.0], 1e-5));
    assert!(near(get::<[f32; 2]>(&rt, widget, "Widget.pos"), [0.5, -0.5], 1e-5));
    // bullet time: the world-clocked door slows to a quarter
    rt.clocks_mut().set_scale(CLOCK_WORLD, 0.25);
    for _ in 0..4 {
        rt.run_frame(0.1).unwrap();
    }
    let (d, l, w) = state(&rt);
    assert!((d - 0.6).abs() < 1e-5 && (l - 0.9).abs() < 1e-5 && (w - 0.9).abs() < 1e-5, "{d} {l} {w}");
    // pause: the door (world) and the light (game) stop, the UI widget goes on
    rt.clocks_mut().set_paused(CLOCK_GAME, true);
    for _ in 0..3 {
        rt.run_frame(0.1).unwrap();
    }
    let (d, l, w) = state(&rt);
    assert!((d - 0.6).abs() < 1e-5 && (l - 0.9).abs() < 1e-5 && (w - 1.2).abs() < 1e-5, "{d} {l} {w}");
    // clamped at the clip's end
    rt.clocks_mut().set_paused(CLOCK_GAME, false);
    for _ in 0..20 {
        rt.run_frame(0.1).unwrap();
    }
    let (_, l, w) = state(&rt);
    assert_eq!((l, w), (2.0, 2.0));
    assert!(rt.executor().job_id("door").is_ok() && rt.executor().job_id("door.tracks").is_err(), "no door tracks, no track path");
}

#[test]
fn tracks_blend_in_layers() {
    let m = build("anim_tracks", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 4);
    let c = spawn(&mut rt, "crate", 5);
    let ex = rt.executor_mut();
    let mut clip = |v: [f32; 3]| ex.add_clip("Transform.pos", &[(0.0f32, v)]).unwrap();
    let (x2, y4, ones, x2b, nines, x4, z10, x1) = (
        clip([2.0, 0.0, 0.0]),
        clip([0.0, 4.0, 0.0]),
        clip([1.0; 3]),
        clip([2.0, 0.0, 0.0]),
        clip([9.0; 3]),
        clip([4.0, 0.0, 0.0]),
        clip([0.0, 0.0, 10.0]),
        clip([1.0, 0.0, 0.0]),
    );
    // two tracks of half weight: their average
    track(&mut rt, c[0], x2, 0.5, 0, 0);
    track(&mut rt, c[0], y4, 0.5, 0, 0);
    // a base layer, an additive layer 1 and a half-weight override in layer 2
    track(&mut rt, c[1], ones, 1.0, 0, 0);
    track(&mut rt, c[1], nines, 0.5, 2, 0); // recorded before layer 1: layers are priorities
    track(&mut rt, c[1], x2b, 0.5, 1, ADD);
    // a quarter-weight track blends over the current value each frame
    track(&mut rt, c[2], x4, 0.25, 0, 0);
    // an animator, and an additive track layered over it
    add(&mut rt, c[3], "Animator_Transform_pos");
    set(&mut rt, c[3], "Animator_Transform_pos.clip", z10);
    track(&mut rt, c[3], x1, 1.0, 0, ADD);
    // a track whose target goes away
    let gone = track(&mut rt, c[4], x1, 1.0, 0, 0);
    rt.run_frame(0.1).unwrap();
    let pos = |rt: &Runtime, i: usize| get::<[f32; 3]>(rt, c[i], "Transform.pos");
    assert_eq!(pos(&rt, 0), [1.0, 2.0, 0.0]);
    assert_eq!(pos(&rt, 1), [5.5, 5.0, 5.0], "(1,1,1) + 0.5 (2,0,0), then halfway to (9,9,9)");
    assert_eq!(pos(&rt, 2), [1.0, 0.0, 0.0]);
    assert_eq!(pos(&rt, 3), [1.0, 0.0, 10.0], "tracks layer over the animator");
    assert_eq!(pos(&rt, 4), [1.0, 0.0, 0.0]);
    let st = rt.run_frame(0.1).unwrap();
    assert_eq!(pos(&rt, 2), [1.75, 0.0, 0.0]);
    assert_eq!(st.records_stale, 0);
    // despawned at the first sync point, after the tracks sampled: delivery drops the orphaned
    // track's contribution, this frame and the next
    let h = rt.fabric().handle(c[4]);
    rt.commands().despawn(h);
    assert_eq!(rt.run_frame(0.1).unwrap().records_stale, 1);
    assert_eq!(rt.run_frame(0.1).unwrap().records_stale, 1);
    assert!(rt.fabric().is_alive(rt.fabric().handle(gone)), "the track itself stays until gameplay removes it");
}

#[test]
fn kinematic_resolver_drives_bodies() {
    let m = build("anim_kinematic", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let b = spawn(&mut rt, "body", 2);
    let clip = rt.executor_mut().add_clip("Transform.pos", &[(0.0f32, [0.0f32; 3]), (1.0, [10.0, 0.0, 0.0])]).unwrap();
    // body 0: an animator on the game clock; body 1: a track on the game clock
    add(&mut rt, b[0], "Animator_Transform_pos");
    set(&mut rt, b[0], "Animator_Transform_pos.clip", clip);
    set(&mut rt, b[0], "Animator_Transform_pos.wrap", CLAMP);
    let t = track(&mut rt, b[1], clip, 1.0, 0, 0);
    set(&mut rt, t, "Track_Transform_pos.wrap", CLAMP);
    for _ in 0..4 {
        rt.run_frame(0.125).unwrap();
    }
    for &id in &b {
        assert!(near(get::<[f32; 3]>(&rt, id, "Transform.pos"), [5.0, 0.0, 0.0], 1e-4), "{:?}", get::<[f32; 3]>(&rt, id, "Transform.pos"));
        assert!(near(get::<[f32; 3]>(&rt, id, "Body.vel"), [10.0, 0.0, 0.0], 1e-3));
    }
    // bullet time: the world steps a quarter as far, the bodies (animated on game time) keep
    // their speed with four times the velocity
    rt.clocks_mut().set_scale(CLOCK_WORLD, 0.25);
    rt.run_frame(0.125).unwrap();
    for &id in &b {
        assert!(near(get::<[f32; 3]>(&rt, id, "Transform.pos"), [6.25, 0.0, 0.0], 1e-4));
        assert!(near(get::<[f32; 3]>(&rt, id, "Body.vel"), [40.0, 0.0, 0.0], 1e-2));
    }
    let names: Vec<String> = rt.plan().phases[1].levels.iter().flatten().map(|&j| rt.executor().job(j).name().to_string()).collect();
    assert!(
        names.contains(&"drive".into()) && names.contains(&"drive.tracks".into()) && names.contains(&"place.tracks".into()),
        "{names:?}"
    );
}

#[test]
fn rotations_slerp_and_steps_hold() {
    let m = build("anim_interp", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let (sp, sr) = (spawn(&mut rt, "spinner", 1)[0], spawn(&mut rt, "sprite", 1)[0]);
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let ex = rt.executor_mut();
    let cr = ex.add_clip("Spinner.rot", &[(0.0f32, [0.0f32, 0.0, 0.0, 1.0]), (1.0, [0.0, 0.0, h, h])]).unwrap();
    let cs = ex.add_clip("Sprite.frame", &[(0.0f32, 0u32), (0.25, 1), (0.5, 2), (0.75, 3), (1.0, 3)]).unwrap();
    set(&mut rt, sp, "Animator_Spinner_rot.clip", cr);
    set(&mut rt, sr, "Animator_Sprite_frame.clip", cs);
    let mut frames = Vec::new();
    for f in 1..=8 {
        rt.run_frame(0.125).unwrap();
        frames.push(get::<u32>(&rt, sr, "Sprite.frame"));
        if f == 4 {
            // halfway through the clip: 45 degrees about z
            let a = std::f32::consts::FRAC_PI_8;
            let q = get::<[f32; 4]>(&rt, sp, "Spinner.rot");
            assert!(near(q, [0.0, 0.0, a.sin(), a.cos()], 1e-5), "{q:?}");
        }
    }
    assert_eq!(frames, [0, 1, 1, 2, 2, 3, 3, 0], "steps hold the key at or before the time (looping)");
}

#[test]
fn events_fire_when_keys_are_crossed() {
    let m = build("anim_events", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let d = spawn(&mut rt, "door", 2);
    // a knock at 0.25 s (event 7) and at the clip's end (event 9)
    let clip = rt.executor_mut().add_clip_events("Door.open", &[(0.0f32, 0.0f32, 0), (0.25, 0.5, 7), (0.5, 1.0, 9)]).unwrap();
    for (&id, wrap) in d.iter().zip([LOOP, CLAMP]) {
        set(&mut rt, id, "Animator_Door_open.clip", clip);
        set(&mut rt, id, "Animator_Door_open.wrap", wrap);
    }
    let ev = rt.fabric().schema().find_component("AnimEvent").unwrap();
    let mut seen = Vec::new();
    for _ in 0..8 {
        rt.run_frame(0.125).unwrap();
        let s = rt.stream(ev).unwrap();
        for i in 0..s.len() {
            seen.push((s.read::<u64>(i, "target") as u32, s.read::<u32>(i, "event")));
        }
    }
    assert_eq!(get::<u32>(&rt, d[0], "Door.knocks"), 4, "two knocks per loop, two loops");
    assert_eq!(get::<u32>(&rt, d[1], "Door.knocks"), 2, "clamped: once each");
    assert_eq!(get::<u32>(&rt, d[0], "Door.last"), 9);
    assert_eq!(seen, [(d[0], 7), (d[1], 7), (d[0], 9), (d[1], 9), (d[0], 7), (d[0], 9)]);
}

/// Bit-exact results on 1, 4 and 16 threads: many crates with two tracks each, animated bodies,
/// doors with events.
#[test]
fn animation_is_deterministic_across_threads() {
    let m = build("anim_determinism", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let run = |threads: usize| -> Vec<u32> {
        let mut rt = runtime(&m, threads);
        let crates = spawn(&mut rt, "crate", 3000);
        let bodies = spawn(&mut rt, "body", 2000);
        let doors = spawn(&mut rt, "door", 1000);
        let ex = rt.executor_mut();
        let clips: Vec<u32> = (0..16)
            .map(|k| {
                let k = k as f32;
                ex.add_clip("Transform.pos", &[(0.0f32, [k, 0.0, -k]), (0.3 + 0.08 * k, [1.0, k * 0.5, 2.0]), (1.7, [-k, 1.0, 0.25])])
                    .unwrap()
            })
            .collect();
        let door = ex.add_clip_events("Door.open", &[(0.0f32, 0.0f32, 1), (0.4, 1.0, 2), (0.9, 0.0, 0)]).unwrap();
        for (i, &c) in crates.iter().enumerate() {
            track(&mut rt, c, clips[i % 16], 0.6, 0, 0);
            track(&mut rt, c, clips[(i * 7 + 3) % 16], 0.3 + (i % 5) as f32 * 0.1, (i % 3) as u32, (i % 2) as u32);
        }
        for (i, &b) in bodies.iter().enumerate() {
            add(&mut rt, b, "Animator_Transform_pos");
            set(&mut rt, b, "Animator_Transform_pos.clip", clips[i % 16]);
            set(&mut rt, b, "Animator_Transform_pos.speed", 0.5 + (i % 7) as f32 * 0.25);
            set(&mut rt, b, "Animator_Transform_pos.clock", if i % 2 == 0 { CLOCK_GAME } else { CLOCK_WORLD } as u32);
            set(&mut rt, b, "Animator_Transform_pos.wrap", (i % 3) as u32);
        }
        for (i, &d) in doors.iter().enumerate() {
            set(&mut rt, d, "Animator_Door_open.clip", door);
            set(&mut rt, d, "Animator_Door_open.time", (i % 9) as f32 * 0.1);
            set(&mut rt, d, "Animator_Door_open.wrap", 2u32); // ping-pong
        }
        for f in 0..30 {
            if f == 10 {
                rt.clocks_mut().set_scale(CLOCK_WORLD, 0.3);
            }
            rt.run_frame(1.0 / 60.0).unwrap();
        }
        let mut out = Vec::new();
        for &id in crates.iter().chain(&bodies) {
            out.extend(get::<[f32; 3]>(&rt, id, "Transform.pos").map(f32::to_bits));
        }
        for &id in &doors {
            out.push(get::<f32>(&rt, id, "Door.open").to_bits());
            out.push(get::<u32>(&rt, id, "Door.knocks"));
        }
        out
    };
    let one = run(1);
    assert!(one.chunks(3).take(3000).any(|p| p.iter().any(|&x| x != 0)), "crates moved");
    for t in [4, 16] {
        assert!(run(t) == one, "{t} threads differ from 1");
    }
}

#[test]
fn resolver_coverage_is_checked() {
    let e = build("anim_overlap", &["jobs/anim.slang", "bad/overlap.slang"]).err().expect("overlapping resolvers");
    assert!(e.contains("animation channel Transform.pos: resolvers place, place_all all cover pattern \"crate\""), "{e}");
    assert!(e.contains("resolvers drive, place_all all cover pattern \"body\""), "{e}");
    let e = build("anim_missing", &["bad/missing.slang"]).err().expect("missing resolvers");
    assert!(e.contains("animation channel Transform.pos: no resolver covers pattern \"body\""), "{e}");
    assert!(e.contains("animation channel Door.open: no resolver covers pattern \"door\", which its animators reach"), "{e}");
    let e = build("anim_types", &["bad/types.slang"]).err().expect("bad types");
    assert!(e.contains("Contributions<AnimEvent>: AnimEvent is not the contribution type of an animation channel"), "{e}");
    assert!(e.contains("Asset<Door> doors: Door is not an asset type"), "{e}");
    assert!(e.contains("Curve is an asset type; read it through Asset<Curve>"), "{e}");
}

/// Cubic channels run on a Catmull-Rom curve through the keys: at the keys exactly, between them
/// with tangents from the neighbors (here 0.625 halfway up, where Linear gives 0.5).
#[test]
fn cubic_channels_pass_smoothly_through_their_keys() {
    let m = build("anim_cubic", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let l = spawn(&mut rt, "light", 1)[0];
    let clip = rt.executor_mut().add_clip("Light.intensity", &[(0.0f32, 0.0f32), (1.0, 1.0), (2.0, 0.0)]).unwrap();
    set(&mut rt, l, "Animator_Light_intensity.clip", clip);
    set(&mut rt, l, "Animator_Light_intensity.wrap", CLAMP);
    let mut seen = Vec::new();
    for _ in 0..8 {
        rt.run_frame(0.25).unwrap();
        seen.push(get::<f32>(&rt, l, "Light.intensity"));
    }
    // Hermite on [0, 1]: tangents 1 (one-sided at the first key) and 0 (from the keys around 1)
    let hermite =
        |s: f32, m0: f32, m1: f32| m0 * (s * s * s - 2.0 * s * s + s) + (3.0 * s * s - 2.0 * s * s * s) + m1 * (s * s * s - s * s);
    let want = [hermite(0.25, 1.0, 0.0), 0.625, hermite(0.75, 1.0, 0.0), 1.0];
    for (k, w) in want.iter().enumerate() {
        assert!((seen[k] - w).abs() < 1e-6, "t = {}: {} vs {w}", 0.25 * (k + 1) as f32, seen[k]);
    }
    assert!((seen[5] - 0.625).abs() < 1e-6, "mirrored on the way down: {seen:?}");
    assert_eq!(seen[7], 0.0);
}

/// An animator crossfades into its next clip: gameplay requests it (a job in a later phase),
/// both clips play and mix by the fade's progress, then the next clip takes over. Stepped values
/// switch halfway through the fade.
#[test]
fn animators_crossfade_between_clips() {
    let m = build("anim_crossfade", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let (w, sp) = (spawn(&mut rt, "widget", 1)[0], spawn(&mut rt, "sprite", 1)[0]);
    let ex = rt.executor_mut();
    let (a, b) =
        (ex.add_clip("Widget.pos", &[(0.0f32, [0.0f32, 0.0])]).unwrap(), ex.add_clip("Widget.pos", &[(0.0f32, [10.0f32, -10.0])]).unwrap());
    let (s1, s2) = (ex.add_clip("Sprite.frame", &[(0.0f32, 1u32)]).unwrap(), ex.add_clip("Sprite.frame", &[(0.0f32, 2u32)]).unwrap());
    set(&mut rt, w, "Animator_Widget_pos.clip", a);
    set(&mut rt, sp, "Animator_Sprite_frame.clip", s1);
    rt.run_frame(0.125).unwrap();
    assert_eq!(get::<[f32; 2]>(&rt, w, "Widget.pos"), [0.0, 0.0]);
    assert_eq!(get::<u32>(&rt, w, "Animator_Widget_pos.next"), u32::MAX, "no crossfade by default");
    // gameplay asks for clip b (seen in this frame's react phase, after the widget resolved)
    set(&mut rt, w, "Widget.request", b + 1);
    // the host crossfades the sprite directly over 0.5 s
    set(&mut rt, sp, "Animator_Sprite_frame.next", s2);
    set(&mut rt, sp, "Animator_Sprite_frame.fade", 0.5f32);
    rt.run_frame(0.125).unwrap();
    let mut xs = Vec::new();
    let mut frames = vec![get::<u32>(&rt, sp, "Sprite.frame")];
    for _ in 0..5 {
        rt.run_frame(0.125).unwrap();
        xs.push(get::<[f32; 2]>(&rt, w, "Widget.pos")[0]);
        frames.push(get::<u32>(&rt, sp, "Sprite.frame"));
    }
    assert_eq!(xs, [2.5, 5.0, 7.5, 10.0, 10.0], "a quarter of the fade per frame, then the next clip");
    assert_eq!(get::<u32>(&rt, w, "Animator_Widget_pos.clip"), b);
    assert_eq!(get::<u32>(&rt, w, "Animator_Widget_pos.next"), u32::MAX, "the fade finished");
    assert_eq!(get::<u32>(&rt, w, "Widget.request"), 0);
    assert_eq!(frames, [1, 2, 2, 2, 2, 2], "stepped values switch halfway through the fade");
    assert_eq!(get::<u32>(&rt, sp, "Animator_Sprite_frame.clip"), s2);
}

/// A track instance animates several channels by carrying several `Track_*` components: one
/// tween moves a widget and fades a light, at half weight over their animators.
#[test]
fn one_track_instance_drives_several_channels() {
    let m = build("anim_tween", &["jobs/anim.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, 2);
    let (w, l, t) = (spawn(&mut rt, "widget", 1)[0], spawn(&mut rt, "light", 1)[0], spawn(&mut rt, "tween", 1)[0]);
    let ex = rt.executor_mut();
    let wp = ex.add_clip("Widget.pos", &[(0.0f32, [4.0f32, 8.0])]).unwrap();
    let lc = ex.add_clip("Light.color", &[(0.0f32, [1.0f32, 0.5, 0.0, 1.0])]).unwrap();
    let (hw, hl) = (rt.fabric().handle(w).0, rt.fabric().handle(l).0);
    for (comp, target, clip) in [("Track_Widget_pos", hw, wp), ("Track_Light_color", hl, lc)] {
        set(&mut rt, t, &format!("{comp}.target"), target);
        set(&mut rt, t, &format!("{comp}.clip"), clip);
        set(&mut rt, t, &format!("{comp}.weight"), 0.5f32);
    }
    rt.run_frame(0.1).unwrap();
    assert_eq!(get::<[f32; 2]>(&rt, w, "Widget.pos"), [2.0, 4.0], "halfway from the widget's (empty) animator value");
    assert_eq!(get::<[f32; 4]>(&rt, l, "Light.color"), [0.5, 0.25, 0.0, 0.5]);
    let ex = rt.executor();
    assert!(ex.job_id("widget.tracks").is_ok() && ex.job_id("light.tracks").is_ok() && ex.job_id("door.tracks").is_err());
}
