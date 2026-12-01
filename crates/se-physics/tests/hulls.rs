//! P3e (spec 08): convex hulls (GJK, EPA and support-face clipping) against every shape, rays,
//! sweeps and continuous collision; the hull build itself (kernel `hull_build`, spec 15 C2).
mod common;
use common::*;
use se_fabric::Fabric;
use se_physics::{BodyDef, Hull, Shape};
use std::sync::Arc;

fn box_hull(h: [f32; 3]) -> Arc<Hull> {
    let pts: Vec<[f32; 3]> = (0..8)
        .map(|i| [if i & 1 != 0 { h[0] } else { -h[0] }, if i & 2 != 0 { h[1] } else { -h[1] }, if i & 4 != 0 { h[2] } else { -h[2] }])
        .collect();
    Arc::new(hull(&pts).unwrap())
}

/// A hull placed with its input points' frame at `at` (unrotated).
fn hull_body(h: &Arc<Hull>, at: [f32; 3]) -> BodyDef {
    let (pos, rot) = h.place(at, [0.0, 0.0, 0.0, 1.0]);
    BodyDef { rot, ..BodyDef::new(pos, Shape::Hull(h.clone())) }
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

/// World y of a hull body's vertices.
fn vertex_heights(f: &Fabric, id: u32, h: &Hull) -> Vec<f32> {
    let (p, q) = (pos(f, id), rot(f, id));
    h.points.iter().map(|v| p[1] + qrot(q, *v)[1]).collect()
}

#[test]
fn hulls_rest_on_boxes_spheres_capsules_and_each_other() {
    let m = module("hull_rest");
    let mut f = fabric();
    ground(&mut f, 30.0);
    let cube = box_hull([0.5, 0.5, 0.5]);
    // a hull box on the ground, a real box on it, a hull box on that
    let a = spawn(&mut f, "dynamic", &[hull_body(&cube, [0.0, 0.5, 0.0])])[0];
    let b = spawn(&mut f, "dynamic", &[BodyDef::new([0.0, 1.5, 0.0], Shape::Box([0.5, 0.5, 0.5]))])[0];
    let c = spawn(&mut f, "dynamic", &[hull_body(&cube, [0.0, 2.5, 0.0])])[0];
    // a sphere and a lying capsule on a wide flat hull
    let slab = box_hull([1.5, 0.25, 1.5]);
    let base = spawn(&mut f, "dynamic", &[hull_body(&slab, [6.0, 0.25, 0.0])])[0];
    let ball = spawn(&mut f, "dynamic", &[BodyDef::new([5.5, 1.2, 0.0], Shape::Sphere(0.3))])[0];
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let cap = BodyDef { rot: [0.0, 0.0, -s2, s2], ..BodyDef::new([6.5, 1.2, 0.8], Shape::Capsule { radius: 0.2, half_height: 0.4 }) };
    let cap = spawn(&mut f, "dynamic", &[cap])[0];
    // a tetrahedron dropped point first, tilted, tips over onto a face
    let tet = Arc::new(hull(&[[0.0, -0.6, 0.0], [0.6, 0.3, 0.0], [-0.3, 0.3, 0.5], [-0.3, 0.3, -0.5]]).unwrap());
    let (tp, tq) = tet.place([-6.0, 2.0, 0.0], [0.0, 0.0, 0.2f32.sin(), 0.2f32.cos()]);
    let t = spawn(&mut f, "dynamic", &[BodyDef { rot: tq, ..BodyDef::new(tp, Shape::Hull(tet.clone())) }])[0];
    let mut rt = runtime(&m, f, 4);
    for _ in 0..300 {
        rt.run_frame(DT).unwrap();
    }
    let f = rt.fabric();
    for (id, want) in [(a, 0.5), (b, 1.5), (c, 2.5)] {
        let p = pos(f, id);
        assert!((p[1] - want).abs() < 0.03 && p[0].abs() < 0.05 && p[2].abs() < 0.05, "stack {id}: {p:?}");
    }
    let low = vertex_heights(f, a, &cube).into_iter().fold(f32::MAX, f32::min);
    assert!(low.abs() < 0.02, "the hull box stands on its face: lowest vertex at {low}");
    let top = pos(f, base)[1] + 0.25;
    assert!((pos(f, ball)[1] - top - 0.3).abs() < 0.03, "ball on the slab: {:?}", pos(f, ball));
    assert!((pos(f, cap)[1] - top - 0.2).abs() < 0.03, "capsule on the slab: {:?}", pos(f, cap));
    let mut ys = vertex_heights(f, t, &tet);
    ys.sort_by(f32::total_cmp);
    assert!(ys[0] > -0.03 && ys[2] < 0.03, "the tetrahedron rests on a face: {ys:?}");
    for id in [a, b, c, base, ball, cap, t] {
        let v = vel(f, id);
        assert!(v.iter().map(|x| x * x).sum::<f32>() < 0.01, "{id} still moves: {v:?}");
    }
}

#[test]
fn a_heap_of_rocks_settles_without_sinking() {
    let m = module("hull_heap");
    let mut f = fabric();
    ground(&mut f, 30.0);
    let rocks: Vec<Arc<Hull>> = (0..4u32)
        .map(|k| {
            let pts: Vec<[f32; 3]> = (0..12u32)
                .map(|i| {
                    let a = i as f32 * 2.39996 + k as f32;
                    let z = 1.0 - 2.0 * (i as f32 + 0.5) / 12.0;
                    let r = (1.0 - z * z).sqrt();
                    let s = 0.3 + 0.1 * ((i * 7 + k * 3) % 5) as f32 / 5.0;
                    [s * r * a.cos() * 1.2, s * z * 0.8, s * r * a.sin()]
                })
                .collect();
            Arc::new(hull(&pts).unwrap())
        })
        .collect();
    let defs: Vec<BodyDef> = (0..40)
        .map(|k| hull_body(&rocks[k % 4], [((k % 4) as f32 - 1.5) * 0.5, 0.6 + 0.5 * k as f32, ((k / 4 % 3) as f32 - 1.0) * 0.4]))
        .collect();
    let ids = spawn(&mut f, "dynamic", &defs);
    let mut rt = runtime(&m, f, 8);
    let mut lowest = f32::MAX;
    for _ in 0..600 {
        rt.run_frame(DT).unwrap();
        let f = rt.fabric();
        for (k, &id) in ids.iter().enumerate() {
            lowest = lowest.min(vertex_heights(f, id, &rocks[k % 4]).into_iter().fold(f32::MAX, f32::min));
        }
    }
    let f = rt.fabric();
    // tumbling rocks landing at ~5 m/s dip a few cm for a frame or two: a corner outside the 2 cm
    // speculative margin swings down within the step (spec 08 §14); at rest they sit on the ground
    assert!(lowest > -0.08, "a rock sank deep into the ground on impact: {lowest}");
    let resting = ids.iter().enumerate().map(|(k, &id)| vertex_heights(f, id, &rocks[k % 4]).into_iter().fold(f32::MAX, f32::min));
    let resting = resting.fold(f32::MAX, f32::min);
    assert!(resting > -0.005, "a resting rock sank into the ground: {resting}");
    let moving = ids.iter().filter(|&&id| vel(f, id).iter().map(|x| x * x).sum::<f32>() > 0.01).count();
    assert!(moving == 0, "{moving} rocks still move after 10 s");
    let sleeping = f.schema().find_component("Sleeping").unwrap();
    assert!(ids.iter().all(|&id| f.has(id, sleeping)), "the heap sleeps");
}

#[test]
fn rays_sweeps_and_fast_hulls_hit_hulls() {
    let m = module("hull_queries");
    let mut f = fabric();
    ground(&mut f, 60.0);
    let slab = box_hull([1.0, 0.5, 1.0]);
    // a static hull (pattern static) and a dynamic one resting on the ground
    let fixed = spawn(&mut f, "static", &[hull_body(&slab, [0.0, 0.5, 5.0])])[0];
    let loose = spawn(&mut f, "dynamic", &[hull_body(&slab, [0.0, 0.5, -5.0])])[0];
    // a thin static hull wall and a fast rock
    let wall = box_hull([0.05, 2.0, 2.0]);
    spawn(&mut f, "static", &[hull_body(&wall, [20.0, 2.0, 0.0])]);
    let rock = Arc::new(hull(&[[0.0, 0.2, 0.0], [0.2, -0.1, 0.1], [-0.2, -0.1, 0.1], [0.0, -0.1, -0.2], [0.0, 0.0, 0.25]]).unwrap());
    let (pos0, rot0) = rock.place([10.0, 1.5, 0.0], [0.0, 0.0, 0.0, 1.0]);
    // 1 m per frame, ten times the wall's thickness (at 300 m/s its tip is stopped but the impact
    // swings the rest through the wall: spec 08 §14)
    let bullet = BodyDef { rot: rot0, velocity: [60.0, 0.0, 0.0], ..BodyDef::new(pos0, Shape::Hull(rock.clone())) };
    let bullet = spawn(&mut f, "dynamic", &[bullet])[0];
    // probes: a ray and a sphere sweep onto each slab's top (y = 1)
    let pat = f.schema().find_pattern("probe").unwrap();
    let mut probes = Vec::new();
    f.spawn(pat, 4, |r| probes.extend(r)).unwrap();
    let w = |n: &str| f.field(n).unwrap();
    let (fp, fd, fr) = (w("Transform.pos"), w("Probe.dir"), w("Probe.radius"));
    for (k, &id) in probes.iter().enumerate() {
        let z = if k < 2 { 5.3 } else { -5.3 };
        f.write(id, fp, [0.4f32, 6.0, z]);
        f.write(id, fd, [0.0f32, -1.0, 0.0]);
        f.write(id, fr, if k % 2 == 0 { 0.0f32 } else { 0.5 });
    }
    let mut rt = runtime(&m, f, 4);
    let mut max_x = f32::MIN;
    for _ in 0..90 {
        rt.run_frame(DT).unwrap();
        max_x = max_x.max(pos(rt.fabric(), bullet)[0]);
    }
    let f = rt.fabric();
    let (ft, fi, fnm) = (f.field("Probe.hit_t").unwrap(), f.field("Probe.hit_id").unwrap(), f.field("Probe.normal").unwrap());
    let top_loose = pos(f, loose)[1] + 0.5;
    for (k, &id) in probes.iter().enumerate() {
        let (t, hit, n): (f32, u32, [f32; 3]) = (f.read(id, ft).unwrap(), f.read(id, fi).unwrap(), f.read(id, fnm).unwrap());
        let (want_id, top) = if k < 2 { (fixed, 1.0) } else { (loose, top_loose) };
        let want_t = 6.0 - top - if k % 2 == 0 { 0.0 } else { 0.5 };
        assert_eq!(hit, want_id, "probe {k} hit the wrong collider");
        assert!((t - want_t).abs() < 0.01, "probe {k}: t = {t}, expected {want_t}");
        assert!(n[1] > 0.99, "probe {k}: normal {n:?}");
    }
    assert!(max_x < 19.95, "the fast rock passed the hull wall: {max_x}");
}

/// A0: hull points are a shared asset blob, so hulls are no longer limited to 32 points: three
/// 64-vertex balls (one blob) rest on the ground; one falling on another does not sink into it.
#[test]
fn hulls_beyond_32_points_share_one_blob() {
    let m = module("hull_64");
    let mut f = fabric();
    ground(&mut f, 30.0);
    // 64 points on a sphere of radius 0.5: every one is a hull vertex
    let pts: Vec<[f32; 3]> = (0..64)
        .map(|i| {
            let z = 1.0 - 2.0 * (i as f32 + 0.5) / 64.0;
            let (r, a) = ((1.0 - z * z).sqrt(), i as f32 * 2.39996);
            [0.5 * r * a.cos(), 0.5 * z, 0.5 * r * a.sin()]
        })
        .collect();
    let ball = Arc::new(hull(&pts).unwrap());
    assert_eq!(ball.points.len(), 64);
    let ids = spawn(
        &mut f,
        "dynamic",
        &[hull_body(&ball, [0.0, 0.6, 0.0]), hull_body(&ball, [3.0, 0.8, 0.0]), hull_body(&ball, [3.0, 2.0, 0.0])],
    );
    let field = f.field("Hull.points").unwrap();
    let blob: u32 = f.read(ids[0], field).unwrap();
    assert!(ids.iter().all(|&id| f.read::<u32>(id, field).unwrap() == blob), "bodies of one shape share its blob");
    let mut rt = runtime(&m, f, 4);
    let ty = rt.asset_type("HullPoint").unwrap();
    assert_eq!(rt.fabric().asset(ty, blob).unwrap().len(), 64 * 12, "the blob holds all 64 points (stored in the fabric)");
    let mut closest = f32::MAX;
    for _ in 0..240 {
        rt.run_frame(DT).unwrap();
        let (a, b) = (pos(rt.fabric(), ids[1]), pos(rt.fabric(), ids[2]));
        closest = closest.min(((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt());
    }
    let f = rt.fabric();
    for &id in &ids {
        let low = vertex_heights(f, id, &ball).into_iter().fold(f32::MAX, f32::min);
        assert!(vel(f, id).iter().map(|x| x * x).sum::<f32>() < 1e-3, "at rest");
        assert!(low > -0.005, "rests on its lowest vertices, not sunk: {low}");
    }
    // the third ball lands on the second and rolls off it: never inside it (two radii apart, less
    // the facets' depth below the sphere)
    assert!(closest > 0.95, "the balls overlapped: {closest}");
}

#[test]
fn a_box_hull_has_the_box_mass_properties() {
    // a 2 x 1 x 0.5 box off the origin, with interior and face points that must be dropped
    let mut pts = Vec::new();
    for i in 0..8 {
        pts.push([
            3.0 + if i & 1 != 0 { 1.0 } else { -1.0 },
            1.0 + if i & 2 != 0 { 0.5 } else { -0.5 },
            if i & 4 != 0 { 0.25 } else { -0.25 },
        ]);
    }
    pts.extend([[3.0, 1.0, 0.0], [3.5, 1.0, 0.25], [2.5, 1.2, -0.1]]);
    let h = hull(&pts).unwrap();
    assert_eq!(h.points.len(), 8);
    assert_eq!(h.triangles.len(), 12);
    assert!((h.volume - 1.0).abs() < 1e-5, "volume {}", h.volume);
    assert!((h.center[0] - 3.0).abs() < 1e-5 && (h.center[1] - 1.0).abs() < 1e-5 && h.center[2].abs() < 1e-5);
    // box inertia per unit density: V/12 (b^2 + c^2) with full lengths 2, 1, 0.5
    let mut want = [1.0 / 12.0 * (1.0 + 0.25), 1.0 / 12.0 * (4.0 + 0.25), 1.0 / 12.0 * (4.0 + 1.0)];
    let mut got = h.inertia;
    want.sort_by(f32::total_cmp);
    got.sort_by(f32::total_cmp);
    for k in 0..3 {
        assert!((got[k] - want[k]).abs() < 1e-5, "inertia {got:?} vs {want:?}");
    }
    assert!((h.inner - 0.25).abs() < 1e-5, "inner {}", h.inner);
    // extent and radius in the body frame (the principal axes are the box axes, in some order)
    let mut e = h.extent;
    e.sort_by(f32::total_cmp);
    assert!((e[0] - 0.25).abs() < 1e-5 && (e[1] - 0.5).abs() < 1e-5 && (e[2] - 1.0).abs() < 1e-5, "extent {:?}", h.extent);
    assert!((h.radius - (1.0f32 + 0.25 + 0.0625).sqrt()).abs() < 1e-5, "radius {}", h.radius);
    // the body frame maps back onto the input points
    for p in &h.points {
        let w = qrot(h.rotation, *p);
        let x = [w[0] + h.center[0], w[1] + h.center[1], w[2] + h.center[2]];
        assert!(pts.iter().any(|q| (0..3).all(|k| (q[k] - x[k]).abs() < 1e-4)), "{x:?} is not an input corner");
    }
    // every triangle faces outward
    for t in &h.triangles {
        let [a, b, c] = t.map(|i| h.points[i as usize]);
        let n = [
            (b[1] - a[1]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[1] - a[1]),
            (b[2] - a[2]) * (c[0] - a[0]) - (b[0] - a[0]) * (c[2] - a[2]),
            (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]),
        ];
        assert!(n[0] * a[0] + n[1] * a[1] + n[2] * a[2] > 0.0, "triangle {t:?} faces inward");
    }
}

#[test]
fn hulls_reject_too_few_flat_and_oversized_point_sets() {
    assert!(hull(&[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]).unwrap_err().contains("at least 4"));
    assert!(hull(&[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]]).unwrap_err().contains("flat"));
    let ring: Vec<[f32; 3]> = (0..80)
        .map(|k| {
            let a = k as f32 * 0.0785;
            [a.cos(), (k % 2) as f32, a.sin()]
        })
        .collect();
    assert!(hull(&ring).unwrap_err().contains("more than 64"));
}
