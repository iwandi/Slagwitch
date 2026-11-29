//! M5a reload matrix: kernel hot swap and config reload with data migration, transactional
//! failures and the file watcher. Each test copies `tests/data/reload` and edits the copy.
use se_fabric::{Fabric, Handle};
use se_host::{Engine, EngineConfig, ReloadKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

type F3 = [f32; 3];
const DT: f32 = 0.5;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/reload")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// A fresh copy of the fixture project for `test`.
fn project(test: &str) -> (PathBuf, EngineConfig) {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-host").join(test);
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("project");
    copy_dir(&fixture(), &dir);
    let cfg = EngineConfig {
        project: dir.clone(),
        jobs: vec![dir.join("jobs/sim.slang")],
        out_dir: root.join("build"),
        threads: 2,
        debounce: Duration::ZERO,
        in_place: true,
    };
    (dir, cfg)
}

fn edit(dir: &Path, file: &str, from: &str, to: &str) {
    let p = dir.join(file);
    // A checkout with core.autocrlf has CRLF fixtures; the edits are written with "\n".
    let s = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
    assert!(s.contains(from), "{file} does not contain {from:?}");
    std::fs::write(&p, s.replace(from, to)).unwrap();
}

fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

fn set_k(e: &mut Engine, k: f32) {
    let ex = e.runtime_mut().executor_mut();
    let j = ex.job_id("integrate").unwrap();
    ex.set_uniform(j, "k", k).unwrap();
}

/// Units with positions, velocities, health and wheels; a few with buff lists; rocks.
fn world(f: &mut Fabric) -> (Vec<u32>, Vec<u32>) {
    let units = spawn(f, "unit", 600);
    let rocks = spawn(f, "rock", 300);
    let (pos, vel, hp, angle, t) = (
        f.field("Transform.pos").unwrap(),
        f.field("Velocity.linear").unwrap(),
        f.field("Health.hp").unwrap(),
        f.field("Wheels.angle").unwrap(),
        f.field("Buffs.t").unwrap(),
    );
    let buffs = f.schema().find_component("Buffs").unwrap();
    for &id in units.iter().chain(&rocks) {
        f.write(id, pos, [id as f32, 0.0f32, 1.0]);
    }
    for &id in &units {
        f.write(id, vel, [1.0f32, (id % 3) as f32, 0.5]);
        f.write(id, hp, 10.0 + (id % 50) as f32 * 0.25);
        f.write(id, angle, [0.0f32, 1.0, 2.0, 3.0]);
        if id % 4 == 0 {
            f.add_component(f.handle(id), buffs).unwrap();
            for k in 0..id % 3 + 1 {
                f.list_push(id, buffs).unwrap();
                f.write_at(id, t, k, k as f32 + 0.5);
            }
        }
    }
    (units, rocks)
}

#[test]
fn kernel_reload_swaps_jobs_and_keeps_state_and_uniforms() {
    let (dir, cfg) = project("kernels");
    let mut e = Engine::open(cfg).unwrap();
    let (units, _) = world(e.runtime_mut().fabric_mut());
    set_k(&mut e, 2.0);
    e.runtime_mut().run_frame(DT).unwrap();
    let pos = e.runtime().fabric().field("Transform.pos").unwrap();
    let before: Vec<F3> = units.iter().map(|&id| e.runtime().fabric().read(id, pos).unwrap()).collect();

    edit(&dir, "jobs/sim.slang", "pos += vel * frame.dt * k;", "pos += vel * frame.dt * k * 0.25;");
    let r = e.reload().unwrap();
    assert_eq!((r.kind, r.generation), (ReloadKind::Kernels, 1));
    assert!(r.changes.is_empty());
    e.runtime_mut().run_frame(DT).unwrap();
    let f = e.runtime().fabric();
    let vel = f.field("Velocity.linear").unwrap();
    for (i, &id) in units.iter().enumerate() {
        let (p, v): (F3, F3) = (f.read(id, pos).unwrap(), f.read(id, vel).unwrap());
        let want = [0, 1, 2].map(|c| before[i][c] + v[c] * DT * 2.0 * 0.25);
        assert_eq!(p, want, "new kernel with the old uniform k = 2, id {id}");
    }

    // a broken job keeps the running generation
    edit(&dir, "jobs/sim.slang", "pos += vel * frame.dt * k * 0.25;", "pos += vel * frame.dt * k * 0.25 +;");
    let err = e.reload().unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(e.generation(), 1);
    let snap: Vec<F3> = units.iter().map(|&id| e.runtime().fabric().read(id, pos).unwrap()).collect();
    e.runtime_mut().run_frame(DT).unwrap();
    let f = e.runtime().fabric();
    let v: F3 = f.read(units[1], vel).unwrap();
    assert_eq!(f.read::<F3>(units[1], pos).unwrap(), [0, 1, 2].map(|c| snap[1][c] + v[c] * DT * 2.0 * 0.25));
}

#[test]
fn config_reload_migrates_data_and_keeps_handles() {
    let (dir, cfg) = project("config");
    let mut e = Engine::open(cfg).unwrap();
    let (units, rocks) = world(e.runtime_mut().fabric_mut());
    let stale: Vec<Handle> = units.iter().filter(|id| *id % 7 == 0).map(|&id| e.runtime().fabric().handle(id)).collect();
    for &h in &stale {
        e.runtime_mut().fabric_mut().despawn(h).unwrap();
    }
    set_k(&mut e, 1.0);
    e.runtime_mut().run_frame(DT).unwrap();
    let old = e.runtime().fabric().snapshot_vec();
    let old = Fabric::restore(&old).unwrap();

    // schema: Health.hp f32 -> f64 (cast) + new field, Velocity renamed Motion (alias), Armor added
    edit(
        &dir,
        "schema/core.ron",
        r#"(name: "hp", ty: F32, default: 100.0)"#,
        r#"(name: "hp", ty: F64, default: 100.0, migrate: Cast), (name: "max", ty: F32, default: 50.0)"#,
    );
    edit(
        &dir,
        "schema/core.ron",
        r#""Velocity": (fields:"#,
        r#""Armor": (fields: [ (name: "value", ty: U32, default: 3) ]),
        "Motion": (aliases: ["Velocity"], fields:"#,
    );
    // patterns: 6 wheels, rocks gain Health, units may carry Armor
    edit(&dir, "patterns/world.ron", r#"["Transform", "Velocity", "Health", "Wheels"]"#, r#"["Transform", "Motion", "Health", "Wheels"]"#);
    edit(&dir, "patterns/world.ron", r#"optional: ["Buffs"]"#, r#"optional: ["Buffs", "Armor"]"#);
    edit(&dir, "patterns/world.ron", "LinearN(repeat: 4)", "LinearN(repeat: 6)");
    edit(&dir, "patterns/world.ron", r#"components: ["Transform"],"#, r#"components: ["Transform", "Health"],"#);
    edit(&dir, "jobs/sim.slang", "Velocity.linear", "Motion.linear");

    let r = e.reload().unwrap();
    assert_eq!((r.kind, r.generation), (ReloadKind::Config, 1), "{:?}", r.changes);
    for c in [
        "component Velocity renamed to Motion",
        "component Armor added",
        "field Health.hp: F32 -> F64 (cast)",
        "field Health.max added (default)",
        "pattern unit: Wheels LinearN(4) -> LinearN(6)",
        "pattern rock: Health added (Linear1)",
    ] {
        assert!(r.changes.iter().any(|x| x == c), "missing change {c:?} in {:#?}", r.changes);
    }
    // unchanged streams (Transform, Buffs, the renamed Motion) are copied block by block; only the
    // units, whose Health and Wheels changed, are converted one by one
    let m = r.migration.expect("config reloads migrate");
    let live_units = units.iter().filter(|id| *id % 7 != 0).count() as u32;
    assert!(m.blocks_copied >= 3 && m.bytes_copied > 0, "{m:?}");
    assert_eq!(m.instances_converted, live_units, "{m:?}");
    let f = e.runtime().fabric();
    f.validate().unwrap();
    let (pos, vel, hp, max, angle, t) = (
        f.field("Transform.pos").unwrap(),
        f.field("Motion.linear").unwrap(),
        f.field("Health.hp").unwrap(),
        f.field("Health.max").unwrap(),
        f.field("Wheels.angle").unwrap(),
        f.field("Buffs.t").unwrap(),
    );
    let (opos, ovel, ohp, oangle) = (
        old.field("Transform.pos").unwrap(),
        old.field("Velocity.linear").unwrap(),
        old.field("Health.hp").unwrap(),
        old.field("Wheels.angle").unwrap(),
    );
    let buffs = f.schema().find_component("Buffs").unwrap();
    for &id in units.iter().filter(|id| *id % 7 != 0) {
        assert!(f.is_alive(old.handle(id)), "handle of {id} still valid");
        assert_eq!(f.get(id, pos), old.get(id, opos));
        assert_eq!(f.get(id, vel), old.get(id, ovel), "renamed component keeps its data");
        assert_eq!(f.read::<f64>(id, hp), Some(old.read::<f32>(id, ohp).unwrap() as f64));
        assert_eq!(f.read::<f32>(id, max), Some(50.0));
        let a: [f32; 4] = old.read(id, oangle).unwrap();
        assert_eq!(f.read::<[f32; 6]>(id, angle), Some([a[0], a[1], a[2], a[3], 0.0, 0.0]));
        assert_eq!(f.count(id, buffs), old.count(id, old.schema().find_component("Buffs").unwrap()));
        if let Some(n) = f.count(id, buffs) {
            for k in 0..n {
                assert_eq!(f.read_at::<f32>(id, t, k), Some(k as f32 + 0.5));
            }
        }
    }
    for &h in &stale {
        assert!(!f.is_alive(h), "stale handles stay stale");
    }
    for &id in &rocks {
        assert_eq!(f.read::<f64>(id, hp), Some(100.0), "rocks gained Health with defaults");
    }
    // the swapped runtime keeps running with the renamed component and the old uniform k = 1
    e.runtime_mut().run_frame(DT).unwrap();
    let f = e.runtime().fabric();
    let id = units[1];
    let (p0, v): (F3, F3) = (old.read(id, opos).unwrap(), old.read(id, ovel).unwrap());
    assert_eq!(f.read::<F3>(id, pos), Some([0, 1, 2].map(|c| p0[c] + v[c] * DT * 1.0)));
    assert_eq!(f.read::<[f32; 6]>(id, angle).unwrap()[5], DT, "all six wheels spin");
}

#[test]
fn bad_config_reloads_keep_the_running_state() {
    let (dir, cfg) = project("bad_config");
    let mut e = Engine::open(cfg).unwrap();
    world(e.runtime_mut().fabric_mut());
    set_k(&mut e, 1.0);
    e.runtime_mut().run_frame(DT).unwrap();
    let before = e.runtime().fabric().snapshot_vec();

    // a type change without a migrate rule
    edit(&dir, "schema/core.ron", r#"(name: "hp", ty: F32, default: 100.0)"#, r#"(name: "hp", ty: U32, default: 100)"#);
    let err = e.reload().unwrap_err();
    assert!(err.contains("field Health.hp changed type F32 -> U32; add `migrate: Cast` or `migrate: Default`"), "{err}");
    assert_eq!(e.runtime().fabric().snapshot_vec(), before, "nothing changed");
    assert_eq!(e.generation(), 0);
    edit(&dir, "schema/core.ron", r#"(name: "hp", ty: U32, default: 100)"#, r#"(name: "hp", ty: F32, default: 100.0)"#);

    // removing a pattern that still has instances
    edit(
        &dir,
        "patterns/world.ron",
        r#""rock": (
        id_pool: (extent_pages: 2),
        components: ["Transform"],
    ),"#,
        "",
    );
    let err = e.reload().unwrap_err();
    assert!(err.contains("pattern rock removed but 300 instances are alive"), "{err}");
    assert_eq!(e.runtime().fabric().snapshot_vec(), before);
    e.runtime_mut().run_frame(DT).unwrap();
}

#[test]
fn the_watcher_triggers_reloads() {
    let (dir, cfg) = project("watch");
    let mut e = Engine::open(cfg).unwrap();
    assert!(e.poll_reload().is_none(), "nothing changed yet");
    std::thread::sleep(Duration::from_millis(20));
    edit(&dir, "jobs/sim.slang", "pos += vel * frame.dt * k;", "pos += vel * (frame.dt * k);");
    let (r, _) = wait_reload(&mut e);
    assert_eq!(r.kind, ReloadKind::Kernels);
    for _ in 0..20 {
        assert!(e.poll_reload().is_none() && !e.is_building(), "one reload per change");
    }
}

/// Polls (running frames in between) until the background reload finishes.
fn wait_reload(e: &mut Engine) -> (se_host::ReloadReport, u32) {
    let t = std::time::Instant::now();
    let mut frames = 0;
    loop {
        e.runtime_mut().run_frame(DT).unwrap();
        frames += 1;
        if let Some(r) = e.poll_reload() {
            return (r.unwrap(), frames);
        }
        assert!(t.elapsed() < Duration::from_secs(120), "reload did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn background_reloads_keep_frames_running() {
    let (dir, cfg) = project("background");
    let mut e = Engine::open(cfg).unwrap();
    let (units, _) = world(e.runtime_mut().fabric_mut());
    set_k(&mut e, 2.0);
    std::thread::sleep(Duration::from_millis(20));
    edit(&dir, "jobs/sim.slang", "pos += vel * frame.dt * k;", "pos += vel * frame.dt * k * 0.125;");
    let (r, frames) = wait_reload(&mut e);
    assert_eq!((r.kind, r.generation), (ReloadKind::Kernels, 1));
    assert!(frames > 5, "frames ran during the build: {frames}");
    assert!(r.build_ms > r.swap_ms, "{r:?}");
    // the swapped kernels run from the next frame on, with the old uniform
    let f = e.runtime().fabric();
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    let (p0, v): (F3, F3) = (f.read(units[2], pos).unwrap(), f.read(units[2], vel).unwrap());
    e.runtime_mut().run_frame(DT).unwrap();
    assert_eq!(e.runtime().fabric().read::<F3>(units[2], pos), Some([0, 1, 2].map(|c| p0[c] + v[c] * DT * 2.0 * 0.125)));
}

#[test]
fn an_edit_during_a_build_supersedes_it() {
    let (dir, cfg) = project("restart");
    let mut e = Engine::open(cfg).unwrap();
    let (units, _) = world(e.runtime_mut().fabric_mut());
    set_k(&mut e, 1.0);
    std::thread::sleep(Duration::from_millis(20));
    edit(&dir, "jobs/sim.slang", "pos += vel * frame.dt * k;", "pos += vel * frame.dt * k * 3.0;");
    assert!(e.poll_reload().is_none());
    assert!(e.is_building());
    std::thread::sleep(Duration::from_millis(20));
    edit(&dir, "jobs/sim.slang", "pos += vel * frame.dt * k * 3.0;", "pos += vel * frame.dt * k * 0.5 * 0.5;");
    let (r, _) = wait_reload(&mut e);
    assert_eq!(r.generation, 2, "the first build was discarded");
    let f = e.runtime().fabric();
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    let (p0, v): (F3, F3) = (f.read(units[3], pos).unwrap(), f.read(units[3], vel).unwrap());
    e.runtime_mut().run_frame(DT).unwrap();
    assert_eq!(e.runtime().fabric().read::<F3>(units[3], pos), Some([0, 1, 2].map(|c| p0[c] + v[c] * DT * 1.0 * 0.5 * 0.5)));
    assert!(!e.is_building());
}

#[test]
fn in_place_and_copying_reloads_agree() {
    let run = |test: &str, in_place: bool| {
        let (dir, mut cfg) = project(test);
        cfg.in_place = in_place;
        let mut e = Engine::open(cfg).unwrap();
        world(e.runtime_mut().fabric_mut());
        set_k(&mut e, 1.0);
        e.runtime_mut().run_frame(DT).unwrap();
        edit(
            &dir,
            "schema/core.ron",
            r#"(name: "hp", ty: F32, default: 100.0)"#,
            r#"(name: "hp", ty: F64, default: 100.0, migrate: Cast)"#,
        );
        edit(&dir, "patterns/world.ron", "LinearN(repeat: 4)", "LinearN(repeat: 6)");
        edit(&dir, "patterns/world.ron", r#"components: ["Transform"],"#, r#"components: ["Transform", "Health"],"#);
        let r = e.reload().unwrap();
        assert_eq!(r.kind, ReloadKind::Config);
        e.runtime_mut().run_frame(DT).unwrap();
        (e, r.migration.unwrap())
    };
    let (a, sa) = run("agree_in_place", true);
    let (b, sb) = run("agree_copy", false);
    assert_eq!(sa.instances_converted, sb.instances_converted, "{sa:?} {sb:?}");
    let (fa, fb) = (a.runtime().fabric(), b.runtime().fabric());
    fa.validate().unwrap();
    let s = fa.schema();
    for id in 0..fa.id_page_end() << 8 {
        assert_eq!((fa.pattern_of(id), fa.generation_of(id)), (fb.pattern_of(id), fb.generation_of(id)));
        for c in 2..s.component_count() {
            assert_eq!(fa.count(id, c), fb.count(id, c));
            for i in 0..s.component(c).field_count as u32 {
                let name = format!("{}.{}", s.component_name(c), s.field_name(&s.component_field(c, i)));
                assert_eq!(fa.get(id, fa.field(&name).unwrap()), fb.get(id, fb.field(&name).unwrap()), "{name} id {id}");
            }
        }
    }
}
