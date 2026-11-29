//! P3b (spec 08): capsules and ray casts through both broadphase grids.
mod common;
use common::*;
use se_fabric::Fabric;
use se_physics::{BodyDef, Shape};

const S2: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Rotates the capsule axis (local y) onto world x / z.
const ALONG_X: [f32; 4] = [0.0, 0.0, -S2, S2];
const ALONG_Z: [f32; 4] = [S2, 0.0, 0.0, S2];

/// A probe: origin, direction, expected t, expected hit.
type Ray = ([f32; 3], [f32; 3], f32, Option<u32>);

fn capsule(pos: [f32; 3], rot: [f32; 4]) -> BodyDef {
    BodyDef { rot, ..BodyDef::new(pos, Shape::Capsule { radius: 0.25, half_height: 0.5 }) }
}

fn rot(f: &Fabric, id: u32) -> [f32; 4] {
    f.read(id, f.field("Transform.rot").unwrap()).unwrap()
}

#[test]
fn capsules_rest_on_the_ground_on_boxes_and_on_each_other() {
    let m = module("capsules");
    let mut f = fabric();
    ground(&mut f, 20.0);
    let lying = spawn(&mut f, "dynamic", &[capsule([0.0, 1.0, 0.0], ALONG_X)])[0];
    // a crossed capsule on top of it
    let crossed = spawn(&mut f, "dynamic", &[capsule([0.0, 2.0, 0.0], ALONG_Z)])[0];
    // a capsule lying on a box
    let block = spawn(&mut f, "dynamic", &[BodyDef::new([4.0, 0.5, 0.0], Shape::Box([0.8, 0.5, 0.5]))])[0];
    let on_box = spawn(&mut f, "dynamic", &[capsule([4.0, 1.6, 0.0], ALONG_X)])[0];
    // a sphere dropped onto a lying capsule rolls off and rests beside it
    let base = spawn(&mut f, "dynamic", &[capsule([-4.0, 0.25, 0.0], ALONG_Z)])[0];
    let ball = spawn(&mut f, "dynamic", &[BodyDef::new([-3.9, 2.0, 0.0], Shape::Sphere(0.3))])[0];
    let mut rt = runtime(&m, f, 4);
    let mut min_ball = f32::MAX;
    for _ in 0..240 {
        rt.run_frame(DT).unwrap();
        min_ball = min_ball.min(pos(rt.fabric(), ball)[1]);
    }
    let f = rt.fabric();
    let (p, q) = (pos(f, lying), rot(f, lying));
    assert!((p[1] - 0.25).abs() < 0.02, "lying capsule on the ground: {p:?}");
    assert!(p[0].abs() < 0.1 && p[2].abs() < 0.3, "it stays in place: {p:?}");
    let axis_y = 1.0 - 2.0 * (q[0] * q[0] + q[2] * q[2]); // world y of the capsule axis
    assert!(axis_y.abs() < 0.1, "it stays horizontal: {q:?}");
    let c = pos(f, crossed);
    assert!((c[1] - 0.75).abs() < 0.03, "crossed capsule rests on the lying one: {c:?}");
    let b = pos(f, on_box);
    assert!((b[1] - pos(f, block)[1] - 0.75).abs() < 0.03, "capsule on the box: {b:?}");
    assert!(min_ball > 0.3 - 0.03, "the ball never sinks into the ground: {min_ball}");
    let (bp, cp) = (pos(f, ball), pos(f, base));
    let d = ((bp[0] - cp[0]).powi(2) + (bp[1] - cp[1]).powi(2)).sqrt();
    assert!(d > 0.55 - 0.03, "the ball does not sink into the capsule: {d}");
}

#[test]
fn rays_hit_the_first_collider_in_both_grids() {
    let m = module("rays");
    let mut f = fabric();
    let floor = ground(&mut f, 20.0);
    let ball = spawn(&mut f, "dynamic", &[BodyDef::new([3.0, 0.5, 0.0], Shape::Sphere(0.5))])[0];
    let cap = spawn(&mut f, "dynamic", &[capsule([6.0, 0.25, 0.0], ALONG_X)])[0];
    let cube = spawn(&mut f, "dynamic", &[BodyDef::new([-3.0, 0.5, 0.0], Shape::Box([0.5, 0.5, 0.5]))])[0];
    // probes: (origin, direction, expected t, expected hit, expected normal y)
    let probes: [Ray; 6] = [
        ([0.0, 5.0, 0.0], [0.0, -1.0, 0.0], 5.0, Some(floor)), // the ground (static grid)
        ([3.0, 5.0, 0.0], [0.0, -1.0, 0.0], 4.0, Some(ball)),  // sphere top
        ([6.3, 5.0, 0.0], [0.0, -1.0, 0.0], 4.5, Some(cap)),   // capsule top
        ([-3.2, 5.0, 0.1], [0.0, -1.0, 0.0], 4.0, Some(cube)), // box top
        ([-10.0, 0.5, 0.0], [1.0, 0.0, 0.0], 6.5, Some(cube)), // sideways into the box's face
        ([0.0, 5.0, 0.0], [0.0, 1.0, 0.0], -1.0, None),        // up: nothing
    ];
    let pat = f.schema().find_pattern("probe").unwrap();
    let mut ids = Vec::new();
    f.spawn(pat, probes.len() as u32, |r| ids.extend(r)).unwrap();
    let (fp, fd) = (f.field("Transform.pos").unwrap(), f.field("Probe.dir").unwrap());
    for (&id, p) in ids.iter().zip(&probes) {
        f.write(id, fp, p.0);
        f.write(id, fd, p.1);
    }
    let mut rt = runtime(&m, f, 2);
    rt.run_frame(DT).unwrap();
    rt.run_frame(DT).unwrap();
    let f = rt.fabric();
    let (ft, fi, fnm) = (f.field("Probe.hit_t").unwrap(), f.field("Probe.hit_id").unwrap(), f.field("Probe.normal").unwrap());
    for (k, (&id, p)) in ids.iter().zip(&probes).enumerate() {
        let t: f32 = f.read(id, ft).unwrap();
        let hit: u32 = f.read(id, fi).unwrap();
        let n: [f32; 3] = f.read(id, fnm).unwrap();
        match p.3 {
            Some(want) => {
                assert_eq!(hit, want, "probe {k} hit the wrong collider");
                assert!((t - p.2).abs() < 0.02, "probe {k}: t = {t}, expected {}", p.2);
                let back = -(p.1[0] * n[0] + p.1[1] * n[1] + p.1[2] * n[2]);
                assert!(back > 0.9, "probe {k}: the normal faces the ray: {n:?}");
            }
            None => assert!(t < 0.0, "probe {k} hit something at {t}"),
        }
    }
}
