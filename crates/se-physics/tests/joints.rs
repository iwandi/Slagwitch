//! P3a (spec 08): joints as instances, solved by colored jobs between the contact stages.
mod common;
use common::*;
use se_fabric::Fabric;
use se_physics::{BodyDef, JOINT_CONE, JOINT_LIMIT, JOINT_MOTOR, JointDef, JointKind, Shape, ragdoll, spawn_joints};

fn h(f: &Fabric, id: u32) -> se_fabric::Handle {
    f.handle(id)
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn angvel(f: &Fabric, id: u32) -> [f32; 3] {
    let s: [f32; 16] = f.read(id, f.field("Body.state").unwrap()).unwrap();
    [s[4], s[5], s[6]]
}

fn rot(f: &Fabric, id: u32) -> [f32; 4] {
    f.read(id, f.field("Transform.rot").unwrap()).unwrap()
}

/// World position of the point `local` of body `id`.
fn anchor(f: &Fabric, id: u32, local: [f32; 3]) -> [f32; 3] {
    let (p, q) = (pos(f, id), rot(f, id));
    let u = [q[0], q[1], q[2]];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, local).map(|x| 2.0 * x);
    let c = cross(u, t);
    [p[0] + local[0] + q[3] * t[0] + c[0], p[1] + local[1] + q[3] * t[1] + c[1], p[2] + local[2] + q[3] * t[2] + c[2]]
}

#[test]
fn a_pendulum_keeps_its_length_and_swings() {
    let m = module("pendulum");
    let mut f = fabric();
    let post = spawn(&mut f, "static", &[BodyDef::new([0.0, 6.0, 0.0], Shape::Box([0.1, 0.1, 0.1]))])[0];
    let bob = spawn(&mut f, "dynamic", &[BodyDef::new([2.0, 6.0, 0.0], Shape::Sphere(0.25))])[0];
    // ball joint at the post's center, 2 m from the bob
    let js = [(h(&f, post), h(&f, bob), JointDef::new(JointKind::Spherical, [0.0; 3], [-2.0, 0.0, 0.0]))];
    spawn_joints(&mut f, &js);
    let mut rt = runtime(&m, f, 2);
    let (mut min_x, mut worst) = (f32::MAX, 0.0f32);
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
        let p = pos(rt.fabric(), bob);
        worst = worst.max((dist(p, [0.0, 6.0, 0.0]) - 2.0).abs());
        min_x = min_x.min(p[0]);
    }
    assert!(worst < 0.02, "rod length error {worst}");
    assert!(min_x < -1.5, "swung to the other side: {min_x}");
}

#[test]
fn a_hanging_chain_stays_connected() {
    let m = module("chain");
    let mut f = fabric();
    let post = spawn(&mut f, "static", &[BodyDef::new([0.0, 12.0, 0.0], Shape::Box([0.1, 0.1, 0.1]))])[0];
    let links: Vec<BodyDef> = (0..10).map(|k| BodyDef::new([0.5 * (k + 1) as f32, 12.0, 0.0], Shape::Sphere(0.2))).collect();
    let ids = spawn(&mut f, "dynamic", &links);
    let mut joints = vec![(h(&f, post), h(&f, ids[0]), JointDef::new(JointKind::Spherical, [0.0; 3], [-0.5, 0.0, 0.0]))];
    for k in 1..ids.len() {
        joints.push((h(&f, ids[k - 1]), h(&f, ids[k]), JointDef::new(JointKind::Spherical, [0.25, 0.0, 0.0], [-0.25, 0.0, 0.0])));
    }
    spawn_joints(&mut f, &joints);
    let mut rt = runtime(&m, f, 4);
    // the joint anchors coincide: link k's (+0.25, 0, 0) and link k+1's (-0.25, 0, 0), in their frames
    let mut worst = 0.0f32;
    for _ in 0..300 {
        rt.run_frame(DT).unwrap();
        let f = rt.fabric();
        let mut prev_anchor = [0.0, 12.0, 0.0];
        for (k, &id) in ids.iter().enumerate() {
            // link 0 hangs from the post at its (-0.5, 0, 0)
            let back = anchor(f, id, [if k == 0 { -0.5 } else { -0.25 }, 0.0, 0.0]);
            worst = worst.max(dist(back, prev_anchor));
            prev_anchor = anchor(f, id, [0.25, 0.0, 0.0]);
        }
    }
    assert!(worst < 0.02, "joint anchors drift apart by {worst} m");
    let tip = pos(rt.fabric(), ids[9]);
    assert!(tip[1] < 12.0 - 3.0, "the chain hangs down: {tip:?}");
}

#[test]
fn a_hinge_respects_its_limits_and_its_motor() {
    let m = module("hinge");
    let mut f = fabric();
    let post = spawn(&mut f, "static", &[BodyDef::new([0.0, 2.0, 0.0], Shape::Box([0.1, 2.0, 0.1]))])[0];
    // a door: hinge about the world y axis (frame z rotated onto y), limited to +-0.5 rad
    // the door overlaps the post: joined bodies do not collide
    let door = spawn(&mut f, "dynamic", &[BodyDef::new([0.6, 2.0, 0.0], Shape::Box([0.5, 1.0, 0.05]))])[0];
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let to_y = [-s, 0.0, 0.0, s]; // rotates z onto y
    let mut j = JointDef::new(JointKind::Revolute, [0.0; 3], [-0.6, 0.0, 0.0]);
    j.frame_a.1 = to_y;
    j.frame_b.1 = to_y;
    j.flags = JOINT_LIMIT;
    j.lower = -0.5;
    j.upper = 0.5;
    // a wheel on a motor: hinge about z, 3 rad/s
    let wheel = spawn(&mut f, "dynamic", &[BodyDef::new([5.0, 2.0, 0.0], Shape::Sphere(0.5))])[0];
    let axle = spawn(&mut f, "static", &[BodyDef::new([5.0, 2.0, -1.0], Shape::Box([0.05, 0.05, 0.05]))])[0];
    let mut wm = JointDef::new(JointKind::Revolute, [0.0, 0.0, 1.0], [0.0; 3]);
    wm.flags = JOINT_MOTOR;
    wm.motor_speed = 3.0;
    wm.max_motor = 1000.0;
    let js = [(h(&f, post), h(&f, door), j), (h(&f, axle), h(&f, wheel), wm)];
    spawn_joints(&mut f, &js);
    // push the door hard
    let st = f.field("Body.state").unwrap();
    let mut state: [f32; 16] = f.read(door, st).unwrap();
    state[4..7].copy_from_slice(&[0.0, 6.0, 0.0]);
    f.write(door, st, state);
    let mut rt = runtime(&m, f, 2);
    let mut max_angle = 0.0f32;
    for _ in 0..120 {
        rt.run_frame(DT).unwrap();
        let q = rot(rt.fabric(), door);
        let angle = 2.0 * q[1].atan2(q[3]); // rotation about y
        max_angle = max_angle.max(angle.abs());
    }
    assert!(max_angle < 0.5 + 0.05 && max_angle > 0.4, "door angle stays within the limit: {max_angle}");
    let w = angvel(rt.fabric(), wheel);
    assert!((w[2] - 3.0).abs() < 0.05 && w[0].abs() < 0.05 && w[1].abs() < 0.05, "wheel spins at the motor speed: {w:?}");
}

#[test]
fn welded_bodies_move_as_one() {
    let m = module("weld");
    let mut f = fabric();
    ground(&mut f, 20.0);
    let ids = spawn(
        &mut f,
        "dynamic",
        &[BodyDef::new([0.0, 3.0, 0.0], Shape::Box([0.5, 0.25, 0.25])), BodyDef::new([0.75, 3.5, 0.0], Shape::Box([0.25, 0.25, 0.25]))],
    );
    let js = [(h(&f, ids[0]), h(&f, ids[1]), JointDef::new(JointKind::Weld, [0.375, 0.25, 0.0], [-0.375, -0.25, 0.0]))];
    spawn_joints(&mut f, &js);
    // the pair tumbles and lands
    let st = f.field("Body.state").unwrap();
    let mut s0: [f32; 16] = f.read(ids[0], st).unwrap();
    s0[4..7].copy_from_slice(&[1.0, 0.5, 2.0]);
    f.write(ids[0], st, s0);
    let mut rt = runtime(&m, f, 2);
    let mut worst = 0.0f32;
    let rest = (0.75f32 * 0.75 + 0.5 * 0.5).sqrt();
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
        let (a, b) = (pos(rt.fabric(), ids[0]), pos(rt.fabric(), ids[1]));
        worst = worst.max((dist(a, b) - rest).abs());
    }
    assert!(worst < 0.03, "weld separation error {worst}");
    assert!(pos(rt.fabric(), ids[0])[1] < 1.0, "the pair landed");
}

#[test]
fn a_cone_limit_holds_a_kicked_limb() {
    // a ragdoll-like limb: a 1.5 m bar hanging from its top end (the cone limit acts on rotation,
    // so it suits bodies whose center is near the joint; a point mass on a long rod would need
    // many more iterations, as in box3d)
    let m = module("cone");
    let mut f = fabric();
    let post = spawn(&mut f, "static", &[BodyDef::new([0.0, 6.0, 0.0], Shape::Box([0.1, 0.1, 0.1]))])[0];
    let limb = spawn(&mut f, "dynamic", &[BodyDef::new([0.0, 5.25, 0.0], Shape::Box([0.1, 0.75, 0.1]))])[0];
    // cone axis (frame A z) and twist axis (frame B z) both point down (-y)
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let down = [s2, 0.0, 0.0, s2];
    let mut j = JointDef::new(JointKind::Spherical, [0.0; 3], [0.0, 0.75, 0.0]);
    j.frame_a.1 = down;
    j.frame_b.1 = down;
    j.flags = JOINT_CONE;
    j.cone = 0.3;
    let js = [(h(&f, post), h(&f, limb), j)];
    spawn_joints(&mut f, &js);
    // kick it sideways
    let st = f.field("Body.state").unwrap();
    let mut state: [f32; 16] = f.read(limb, st).unwrap();
    // consistent with the joint: v = w x r, r = (0, -0.75, 0) from the pivot
    state[0..3].copy_from_slice(&[4.0, 0.0, 1.5]);
    state[4..7].copy_from_slice(&[-2.0, 0.0, 16.0 / 3.0]);
    f.write(limb, st, state);
    let mut rt = runtime(&m, f, 2);
    let mut max_swing = 0.0f32;
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
        // the bar's axis (its -y) against straight down
        let down_axis = anchor(rt.fabric(), limb, [0.0, -1.0, 0.0]);
        let p = pos(rt.fabric(), limb);
        let d = [down_axis[0] - p[0], down_axis[1] - p[1], down_axis[2] - p[2]];
        max_swing = max_swing.max((-d[1]).clamp(-1.0, 1.0).acos());
    }
    assert!(max_swing < 0.3 + 0.05 && max_swing > 0.25, "swing stays inside the cone: {max_swing}");
}

#[test]
fn ragdolls_fall_pile_up_and_stay_in_one_piece() {
    let m = module("ragdolls");
    let mut f = fabric();
    ground(&mut f, 20.0);
    let mut parts = Vec::new(); // per ragdoll: body ids
    let mut joints = Vec::new(); // (a, b, joint)
    for k in 0..6 {
        // stacked and tilted so they tumble onto each other
        let r = ragdoll([0.3 * (k % 2) as f32, 0.6 + 1.0 * k as f32, 0.2 * k as f32]);
        let mut defs = r.bodies.clone();
        for d in &mut defs {
            // lay the ragdoll on its back: rotate about x by -90 degrees around its pelvis height
            let (y, z) = (d.pos[1] - 0.6 - k as f32, d.pos[2] - 0.2 * k as f32);
            d.pos = [d.pos[0], 0.6 + k as f32 + z, 0.2 * k as f32 - y];
            d.rot = [-std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2];
        }
        let ids = spawn(&mut f, "dynamic", &defs);
        for &(a, b, j) in &r.joints {
            joints.push((ids[a], ids[b], j));
        }
        parts.push(ids);
    }
    let js: Vec<_> = joints.iter().map(|&(a, b, j)| (h(&f, a), h(&f, b), j)).collect();
    spawn_joints(&mut f, &js);
    let mut rt = runtime(&m, f, 8);
    let mut worst = 0.0f32;
    for _ in 0..300 {
        rt.run_frame(DT).unwrap();
        let f = rt.fabric();
        for &(a, b, j) in &joints {
            worst = worst.max(dist(anchor(f, a, j.frame_a.0), anchor(f, b, j.frame_b.0)));
        }
    }
    // (one frame reaches ~6.3 cm since P3d/P3e: continuous collision stops a limb hitting the ground
    // at 7 m/s while its joint partner moves on; the joint pulls it back the next frame. Without CCD
    // the worst is below 3.5 cm.)
    assert!(worst < 0.065, "joint anchors drift apart by {worst} m");
    let f = rt.fabric();
    for ids in &parts {
        for &id in ids {
            let p = pos(f, id);
            assert!(p.iter().all(|x| x.is_finite()) && p[1] > 0.0 && p[1] < 4.0, "part flew off or sank: {p:?}");
        }
    }
    let moving = parts.iter().flatten().filter(|&&id| vel(f, id).iter().map(|x| x * x).sum::<f32>() > 0.1).count();
    assert!(moving < 3, "{moving} parts still moving after 5 s");
}
