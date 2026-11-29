//! Spec 09 §3 (T0): physics on the world clock. Bullet time slows the simulation while a
//! character on game time walks at full speed; pausing the world freezes the bodies.
mod common;
use common::*;
use se_exec::CLOCK_WORLD;
use se_physics::{BodyDef, Shape};

#[test]
fn bullet_time_slows_physics_but_not_a_character_on_game_time() {
    let m = module("time");
    let mut f = fabric();
    ground(&mut f, 40.0);
    let ball = spawn(&mut f, "dynamic", &[BodyDef::new([0.0, 30.0, 0.0], Shape::Sphere(0.3))])[0];
    let pat = f.schema().find_pattern("character").unwrap();
    let mut ids = Vec::new();
    f.spawn(pat, 1, |r| ids.extend(r)).unwrap();
    let walker = ids[0];
    f.write(walker, f.field("Transform.pos").unwrap(), [5.0f32, 0.91, 0.0]);
    f.write(walker, f.field("Character.velocity").unwrap(), [2.0f32, 0.0, 0.0]);
    let mut rt = runtime(&m, f, 2);
    for _ in 0..30 {
        rt.run_frame(DT).unwrap(); // 0.5 s at full speed
    }
    let x0 = pos(rt.fabric(), walker)[0];
    // 1 s of bullet time at a quarter: the ball falls for 0.25 s more, the walker walks 1 s
    rt.clocks_mut().set_scale(CLOCK_WORLD, 0.25);
    for _ in 0..60 {
        rt.run_frame(DT).unwrap();
    }
    let v = vel(rt.fabric(), ball);
    assert!((v[1] + 7.5).abs() < 0.05, "the ball fell for 0.75 s of world time: {v:?}");
    let walked = pos(rt.fabric(), walker)[0] - x0;
    assert!((walked - 2.0).abs() < 0.02, "the walker kept full speed: {walked}");
    // pause the world: the ball hangs, the walker goes on
    rt.clocks_mut().set_paused(CLOCK_WORLD, true);
    let (p, x1) = (pos(rt.fabric(), ball), pos(rt.fabric(), walker)[0]);
    for _ in 0..30 {
        let st = rt.run_frame(DT).unwrap();
        assert_eq!(st.phases_skipped, 7, "the physics phases are skipped");
    }
    assert_eq!(pos(rt.fabric(), ball), p, "the paused ball does not move");
    assert!((pos(rt.fabric(), walker)[0] - x1 - 1.0).abs() < 0.02, "the walker walks on");
    // resume at full speed: the ball continues from where it was
    rt.clocks_mut().set_paused(CLOCK_WORLD, false);
    rt.clocks_mut().set_scale(CLOCK_WORLD, 1.0);
    rt.run_frame(DT).unwrap();
    assert!((vel(rt.fabric(), ball)[1] + 7.5 + 10.0 * DT).abs() < 0.05, "it falls on from 7.5 m/s");
}
