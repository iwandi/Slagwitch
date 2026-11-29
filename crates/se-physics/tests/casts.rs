//! P3d (spec 08): shape casts and continuous collision against statics.
mod common;
use common::*;
use se_fabric::Fabric;
use se_physics::{BodyDef, Shape};

const S2: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// A cast: origin, direction, radius, half height, expected t (None: a miss), expected collider.
struct Cast {
    from: [f32; 3],
    dir: [f32; 3],
    radius: f32,
    half_height: f32,
    want: Option<(f32, u32)>,
}

fn run_casts(f: &mut Fabric, casts: &[Cast]) -> Vec<u32> {
    let pat = f.schema().find_pattern("probe").unwrap();
    let mut ids = Vec::new();
    f.spawn(pat, casts.len() as u32, |r| ids.extend(r)).unwrap();
    let w = |n: &str| f.field(n).unwrap();
    let (fp, fd, fr, fh) = (w("Transform.pos"), w("Probe.dir"), w("Probe.radius"), w("Probe.half_height"));
    for (&id, c) in ids.iter().zip(casts) {
        f.write(id, fp, c.from);
        f.write(id, fd, c.dir);
        f.write(id, fr, c.radius);
        f.write(id, fh, c.half_height);
    }
    ids
}

#[test]
fn spheres_and_capsules_sweep_to_the_first_contact() {
    let m = module("shape_casts");
    let mut f = fabric();
    let floor = ground(&mut f, 20.0);
    let ball = spawn(&mut f, "dynamic", &[BodyDef::new([3.0, 0.5, 0.0], Shape::Sphere(0.5))])[0];
    let along_x = [0.0, 0.0, -S2, S2];
    let cap = BodyDef { rot: along_x, ..BodyDef::new([6.0, 0.25, 0.0], Shape::Capsule { radius: 0.25, half_height: 0.5 }) };
    let cap = spawn(&mut f, "dynamic", &[cap])[0];
    let cube = spawn(&mut f, "dynamic", &[BodyDef::new([-3.0, 0.5, 0.0], Shape::Box([0.5, 0.5, 0.5]))])[0];
    let down = [0.0, -1.0, 0.0];
    let c = |from: [f32; 3], dir: [f32; 3], radius: f32, half_height: f32, want: Option<(f32, u32)>| Cast {
        from,
        dir,
        radius,
        half_height,
        want,
    };
    let casts = [
        c([0.0, 5.0, 0.0], down, 0.5, 0.0, Some((4.5, floor))), // onto the ground (static grid)
        c([3.0, 5.0, 0.0], down, 0.5, 0.0, Some((3.5, ball))),  // onto the ball
        c([6.0, 5.0, 0.0], down, 0.5, 0.0, Some((4.0, cap))),   // onto the lying capsule
        // onto the cube's edge (x = -2.5, y = 1), 0.3 beside it: the center stops 0.4 above it
        c([-2.2, 5.0, 0.0], down, 0.5, 0.0, Some((3.6, cube))),
        // an upright capsule sideways into the cube's face
        c([-10.0, 1.0, 0.0], [1.0, 0.0, 0.0], 0.25, 0.5, Some((6.25, cube))),
        // passing 1 cm beside the ball: a miss
        c([3.71, 0.5, -10.0], [0.0, 0.0, 1.0], 0.2, 0.0, None),
        c([0.0, 5.0, 3.0], [1.0, 0.0, 0.0], 0.3, 0.0, None), // nothing there
    ];
    let ids = run_casts(&mut f, &casts);
    let mut rt = runtime(&m, f, 2);
    rt.run_frame(DT).unwrap();
    rt.run_frame(DT).unwrap();
    let f = rt.fabric();
    let (ft, fi, fnm) = (f.field("Probe.hit_t").unwrap(), f.field("Probe.hit_id").unwrap(), f.field("Probe.normal").unwrap());
    for (k, (&id, c)) in ids.iter().zip(&casts).enumerate() {
        let t: f32 = f.read(id, ft).unwrap();
        let hit: u32 = f.read(id, fi).unwrap();
        let n: [f32; 3] = f.read(id, fnm).unwrap();
        match c.want {
            Some((want_t, want_id)) => {
                assert_eq!(hit, want_id, "cast {k} hit the wrong collider");
                assert!((t - want_t).abs() < 0.01, "cast {k}: t = {t}, expected {want_t}");
                let back = -(c.dir[0] * n[0] + c.dir[1] * n[1] + c.dir[2] * n[2]);
                assert!(back > 0.5, "cast {k}: the normal faces the sweep: {n:?}");
            }
            None => assert!(t < 0.0, "cast {k} hit {hit} at {t}"),
        }
    }
    // the edge contact: the normal points from the edge to the sphere center
    let n: [f32; 3] = f.read(ids[3], fnm).unwrap();
    assert!((n[0] - 0.6).abs() < 0.02 && (n[1] - 0.8).abs() < 0.02, "edge normal {n:?}");
}

#[test]
fn fast_bodies_do_not_tunnel_through_thin_statics() {
    let m = module("ccd");
    let mut f = fabric();
    ground(&mut f, 60.0);
    // a 10 cm wall and a 10 cm plate
    spawn(&mut f, "static", &[BodyDef::new([10.0, 2.0, 0.0], Shape::Box([0.05, 2.0, 6.0]))]);
    spawn(&mut f, "static", &[BodyDef::new([-14.0, 5.0, 0.0], Shape::Box([8.0, 0.05, 8.0]))]);
    // 5 m per frame at the wall: a bullet, a thrown capsule, a box
    let fly = |p: [f32; 3], shape: Shape| BodyDef { velocity: [300.0, 0.0, 0.0], ..BodyDef::new(p, shape) };
    let bullet = spawn(&mut f, "dynamic", &[fly([0.0, 1.0, -3.0], Shape::Sphere(0.1))])[0];
    let thrown = spawn(&mut f, "dynamic", &[fly([0.0, 1.0, 0.0], Shape::Capsule { radius: 0.1, half_height: 0.3 })])[0];
    let brick = spawn(&mut f, "dynamic", &[fly([0.0, 1.0, 3.0], Shape::Box([0.2, 0.1, 0.1]))])[0];
    // a box falling at 150 m/s onto the plate
    // (the impact leaves it spinning: four contact points solved one after the other do not converge
    // at 150 m/s, so the plate is wide)
    let falling = BodyDef { velocity: [0.0, -150.0, 0.0], ..BodyDef::new([-14.0, 60.0, 0.0], Shape::Box([0.3, 0.3, 0.3])) };
    let falling = spawn(&mut f, "dynamic", &[falling])[0];
    let mut rt = runtime(&m, f, 4);
    let (mut max_x, mut min_y) = (f32::MIN, f32::MAX);
    for _ in 0..120 {
        rt.run_frame(DT).unwrap();
        min_y = min_y.min(pos(rt.fabric(), falling)[1]);
        for id in [bullet, thrown, brick] {
            max_x = max_x.max(pos(rt.fabric(), id)[0]);
        }
    }
    assert!(max_x < 9.95, "nothing passed the wall: {max_x}");
    assert!(min_y > 5.05 + 0.25, "the box never went into the plate: {min_y}");
    let p = pos(rt.fabric(), falling);
    assert!(p[1] > 5.0 && p[1] < 5.6, "it rests on the plate: {p:?}");
}
