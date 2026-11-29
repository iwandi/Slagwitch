//! P3c (spec 08): prismatic and wheel joints, and the vehicle sample.
mod common;
use common::*;
use se_fabric::{Fabric, Handle};
use se_physics::{BodyDef, JOINT_LIMIT, JOINT_MOTOR, JOINT_SPRING, JointDef, JointKind, Shape, drive, spawn_joints, vehicle};

fn h(f: &Fabric, id: u32) -> Handle {
    f.handle(id)
}

fn rot(f: &Fabric, id: u32) -> [f32; 4] {
    f.read(id, f.field("Transform.rot").unwrap()).unwrap()
}

fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|x| 2.0 * x);
    let c = cross(u, t);
    [v[0] + q[3] * t[0] + c[0], v[1] + q[3] * t[1] + c[1], v[2] + q[3] * t[2] + c[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Rotation about z by `a`.
fn about_z(a: f32) -> [f32; 4] {
    [0.0, 0.0, (0.5 * a).sin(), (0.5 * a).cos()]
}

/// A slider body on a prismatic joint to a static post at `at`, its axis (frame x) rotated by `q`.
fn slider(f: &mut Fabric, at: [f32; 3], q: [f32; 4], tune: impl Fn(&mut JointDef)) -> u32 {
    let post = spawn(f, "static", &[BodyDef::new(at, Shape::Box([0.1, 0.1, 0.1]))])[0];
    let body = spawn(f, "dynamic", &[BodyDef::new(at, Shape::Box([0.2, 0.2, 0.2]))])[0];
    let mut j = JointDef::new(JointKind::Prismatic, [0.0; 3], [0.0; 3]);
    (j.frame_a.1, j.frame_b.1) = (q, q);
    tune(&mut j);
    spawn_joints(f, &[(h(f, post), h(f, body), j)]);
    body
}

#[test]
fn prismatic_joints_slide_on_their_axis_with_limits_motors_and_springs() {
    let m = module("prismatic");
    let mut f = fabric();
    // tilted 30 degrees down: gravity slides it to the upper limit
    let tilt = about_z(-std::f32::consts::FRAC_PI_6);
    let limited = slider(&mut f, [0.0, 5.0, 0.0], tilt, |j| {
        j.flags = JOINT_LIMIT;
        (j.lower, j.upper) = (-1.0, 2.0);
    });
    // horizontal, the motor pushes it at 1.5 m/s
    let motor = slider(&mut f, [0.0, 5.0, 10.0], [0.0, 0.0, 0.0, 1.0], |j| {
        j.flags = JOINT_MOTOR;
        (j.motor_speed, j.max_motor) = (1.5, 1000.0);
    });
    // vertical (frame x up), a 2 Hz spring: it sags by g / omega^2
    let sprung = slider(&mut f, [10.0, 5.0, 0.0], about_z(std::f32::consts::FRAC_PI_2), |j| {
        j.flags = JOINT_SPRING;
        (j.hertz, j.damping) = (2.0, 1.0);
    });
    let mut rt = runtime(&m, f, 2);
    let (mut off_line, mut turned) = (0.0f32, 0.0f32);
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
        let f = rt.fabric();
        let ax = qrot(tilt, [1.0, 0.0, 0.0]);
        let d = sub(pos(f, limited), [0.0, 5.0, 0.0]);
        let along = dot(d, ax);
        let perp = sub(d, ax.map(|x| x * along));
        off_line = off_line.max(dot(perp, perp).sqrt());
        for id in [limited, motor, sprung] {
            turned = turned.max(1.0 - rot(f, id)[3].abs());
        }
    }
    let f = rt.fabric();
    let t = dot(sub(pos(f, limited), [0.0, 5.0, 0.0]), qrot(tilt, [1.0, 0.0, 0.0]));
    assert!((t - 2.0).abs() < 0.03, "slides down to the upper limit: {t}");
    assert!(off_line < 0.01, "stays on its axis: {off_line}");
    assert!(turned < 1e-4, "rotation stays locked: {turned}");
    let v = vel(f, motor);
    assert!((v[0] - 1.5).abs() < 0.05 && v[1].abs() < 0.05, "the motor drives it at 1.5 m/s: {v:?}");
    let sag = 5.0 - pos(f, sprung)[1];
    let want = 10.0 / (2.0 * std::f32::consts::PI * 2.0f32).powi(2);
    assert!((sag - want).abs() < 0.01, "the spring sags by {want}: {sag}");
}

/// Spawns a vehicle; returns (chassis, wheels, wheel joints).
fn car(f: &mut Fabric, origin: [f32; 3], yaw: f32) -> (u32, Vec<u32>, Vec<u32>) {
    let v = vehicle(origin, yaw);
    let ids = spawn(f, "dynamic", &v.bodies);
    let js: Vec<_> = v.joints.iter().map(|&(a, b, j)| (h(f, ids[a]), h(f, ids[b]), j)).collect();
    let joints = spawn_joints(f, &js);
    (ids[0], ids[1..].to_vec(), joints)
}

/// Heading of a body's x axis about +y.
fn yaw(f: &Fabric, id: u32) -> f32 {
    let x = qrot(rot(f, id), [1.0, 0.0, 0.0]);
    (-x[2]).atan2(x[0])
}

#[test]
fn a_car_rests_level_on_its_suspension_with_the_wheels_on_their_axles() {
    let m = module("car_rest");
    let mut f = fabric();
    ground(&mut f, 30.0);
    let (chassis, wheels, _) = car(&mut f, [0.0, 0.0, 0.0], 0.3);
    let mut rt = runtime(&m, f, 2);
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
    }
    let f = rt.fabric();
    let (p, q) = (pos(f, chassis), rot(f, chassis));
    assert!(p[1] > 0.65 && p[1] < 0.82, "the chassis rides on the springs: {p:?}");
    assert!(p[0].abs() < 0.05 && p[2].abs() < 0.05, "and stays put (the motors brake): {p:?}");
    assert!(qrot(q, [0.0, 1.0, 0.0])[1] > 0.999, "level: {q:?}");
    assert!((yaw(f, chassis) - 0.3).abs() < 0.01, "heading kept: {}", yaw(f, chassis));
    // each wheel center sits under its mount, in the chassis frame
    let mounts = [[0.85, -1.1], [0.85, 1.1], [-0.85, -1.1], [-0.85, 1.1]];
    for (&w, m) in wheels.iter().zip(mounts) {
        let local = qrot([-q[0], -q[1], -q[2], q[3]], sub(pos(f, w), p));
        assert!((local[0] - m[0]).abs() < 0.01 && (local[2] - m[1]).abs() < 0.01, "wheel off its axle: {local:?}");
        let rest = sub(pos(f, w), p)[1];
        assert!((-0.6..-0.3).contains(&rest), "suspension within its limits: {rest}");
    }
}

#[test]
fn a_car_drives_steers_sleeps_and_wakes_when_driven() {
    let m = module("car_drive");
    let mut f = fabric();
    ground(&mut f, 60.0);
    let (chassis, _, joints) = car(&mut f, [0.0, 0.0, 0.0], 0.0);
    let radius = vehicle([0.0; 3], 0.0).wheel_radius;
    let mut rt = runtime(&m, f, 4);
    for _ in 0..30 {
        rt.run_frame(DT).unwrap();
    }
    // straight ahead at 5 m/s
    drive(rt.fabric_mut(), &joints, 5.0 / radius, 0.0);
    for _ in 0..150 {
        rt.run_frame(DT).unwrap();
    }
    let f = rt.fabric();
    let (p, v) = (pos(f, chassis), vel(f, chassis));
    assert!(p[0] > 7.0 && p[2].abs() < 0.3, "drove forward: {p:?}");
    assert!((v[0] - 5.0).abs() < 0.5, "at the wheel speed: {v:?}");
    assert!(yaw(f, chassis).abs() < 0.05, "straight: {}", yaw(f, chassis));
    // positive steering turns left
    drive(rt.fabric_mut(), &joints, 5.0 / radius, 0.4);
    for _ in 0..120 {
        rt.run_frame(DT).unwrap();
    }
    let turned = yaw(rt.fabric(), chassis);
    assert!(turned > 0.6, "turned left: {turned}");
    assert!(qrot(rot(rt.fabric(), chassis), [0.0, 1.0, 0.0])[1] > 0.97, "stays upright in the turn");
    // brake, park, fall asleep
    drive(rt.fabric_mut(), &joints, 0.0, 0.0);
    for _ in 0..300 {
        rt.run_frame(DT).unwrap();
    }
    let sleeping = rt.fabric().schema().find_component("Sleeping").unwrap();
    assert!(rt.fabric().has(chassis, sleeping), "the parked car sleeps");
    // a running motor wakes it
    let parked = pos(rt.fabric(), chassis);
    drive(rt.fabric_mut(), &joints, 3.0 / radius, 0.0);
    for _ in 0..60 {
        rt.run_frame(DT).unwrap();
    }
    assert!(!rt.fabric().has(chassis, sleeping), "driving wakes it");
    let moved = sub(pos(rt.fabric(), chassis), parked);
    assert!(dot(moved, moved).sqrt() > 1.0, "and it drives off: {moved:?}");
}
