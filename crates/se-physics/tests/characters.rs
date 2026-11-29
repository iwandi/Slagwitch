//! P3d (spec 08): kinematic characters moved by the physics_lib mover (tests/data/stack/jobs/characters.slang).
mod common;
use common::*;
use se_fabric::Fabric;
use se_physics::{BodyDef, Shape};

/// Standing height of the capsule center (radius 0.3, half height 0.6) plus the skin.
const STAND: f32 = 0.9 + 0.01;

fn character(f: &mut Fabric, at: [f32; 3], velocity: [f32; 3]) -> u32 {
    let pat = f.schema().find_pattern("character").unwrap();
    let mut ids = Vec::new();
    f.spawn(pat, 1, |r| ids.extend(r)).unwrap();
    f.write(ids[0], f.field("Transform.pos").unwrap(), at);
    f.write(ids[0], f.field("Character.velocity").unwrap(), velocity);
    ids[0]
}

fn wall(f: &mut Fabric, center: [f32; 3], half: [f32; 3]) {
    spawn(f, "static", &[BodyDef::new(center, Shape::Box(half))]);
}

/// A ramp (a thin box tilted about z) whose lower end starts on the ground at `x0`.
fn ramp(f: &mut Fabric, x0: f32, z: f32, degrees: f32) {
    let a = degrees.to_radians();
    let (half_len, half_th) = (3.0f32, 0.1f32);
    let center = [x0 + half_len * a.cos() + half_th * a.sin(), half_len * a.sin() - half_th * a.cos(), z];
    let rot = [0.0, 0.0, (0.5 * a).sin(), (0.5 * a).cos()];
    spawn(f, "static", &[BodyDef { rot, ..BodyDef::new(center, Shape::Box([half_len, half_th, 1.0])) }]);
}

fn grounded(f: &Fabric, id: u32) -> bool {
    f.read::<u32>(id, f.field("Character.grounded").unwrap()).unwrap() != 0
}

#[test]
fn characters_walk_slide_climb_steps_and_slopes_and_stop_at_walls() {
    let m = module("characters");
    let mut f = fabric();
    ground(&mut f, 40.0);
    let fall = character(&mut f, [0.0, 3.0, -4.0], [0.0; 3]);
    let walled = character(&mut f, [0.0, STAND, 0.0], [2.0, 0.0, 0.0]);
    wall(&mut f, [4.25, 1.0, 0.0], [0.25, 1.0, 1.0]);
    let stepper = character(&mut f, [0.0, STAND, 4.0], [2.0, 0.0, 0.0]);
    wall(&mut f, [3.0, 0.1, 4.0], [1.0, 0.1, 1.0]); // a 0.2 m step
    let blocked = character(&mut f, [0.0, STAND, 8.0], [2.0, 0.0, 0.0]);
    wall(&mut f, [3.0, 0.25, 8.0], [1.0, 0.25, 1.0]); // a 0.5 m block: above the 0.3 m step height
    let climber = character(&mut f, [0.0, STAND, 12.0], [2.0, 0.0, 0.0]);
    ramp(&mut f, 2.0, 12.0, 20.0);
    let steep = character(&mut f, [0.0, STAND, 16.0], [2.0, 0.0, 0.0]);
    ramp(&mut f, 2.0, 16.0, 60.0);
    let slider = character(&mut f, [0.0, STAND, 20.0], [2.0, 0.0, 2.0]);
    wall(&mut f, [5.0, 1.0, 21.75], [6.0, 1.0, 0.25]); // face at z = 21.5
    let mut rt = runtime(&m, f, 2);
    let (mut step_top, mut climb_top, mut steep_top) = (0.0f32, 0.0f32, 0.0f32);
    for frame in 0..240 {
        rt.run_frame(DT).unwrap();
        let f = rt.fabric();
        step_top = step_top.max(pos(f, stepper)[1]);
        climb_top = climb_top.max(pos(f, climber)[1]);
        steep_top = steep_top.max(pos(f, steep)[1]);
        if frame == 60 {
            let p = pos(f, slider);
            assert!((p[2] - (21.5 - 0.3 - 0.01)).abs() < 0.02, "the slider reached the wall: {p:?}");
        }
    }
    let f = rt.fabric();
    let p = pos(f, fall);
    assert!((p[1] - STAND).abs() < 0.01 && grounded(f, fall), "fell and landed: {p:?}");
    let p = pos(f, walled);
    assert!((p[0] - (4.0 - 0.3 - 0.01)).abs() < 0.02 && grounded(f, walled), "stopped at the wall: {p:?}");
    assert!((p[1] - STAND).abs() < 0.01, "on the ground: {p:?}");
    let p = pos(f, stepper);
    assert!((step_top - (0.2 + STAND)).abs() < 0.02, "climbed onto the step: {step_top}");
    assert!(p[0] > 5.0 && (p[1] - STAND).abs() < 0.02, "and walked down off it: {p:?}");
    let p = pos(f, blocked);
    assert!((p[0] - (2.0 - 0.3 - 0.01)).abs() < 0.02 && p[1] < STAND + 0.01, "blocked by the high block: {p:?}");
    assert!(climb_top > 2.5, "walked up the 20 degree ramp: {climb_top}");
    assert!(steep_top < STAND + 0.3 && pos(f, steep)[0] < 3.0, "the 60 degree ramp is too steep: {steep_top} {:?}", pos(f, steep));
    let p = pos(f, slider);
    assert!(p[0] > 4.5 && (p[2] - 21.19).abs() < 0.02, "slid along the wall: {p:?}");
}
