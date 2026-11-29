//! P1 (spec 08 §6): rigid bodies as Slang jobs on the fabric.
mod common;
use common::*;
use se_physics::{BodyDef, Shape};

#[test]
fn a_sphere_comes_to_rest_on_the_ground() {
    let m = module("rest");
    let mut f = fabric();
    ground(&mut f, 20.0);
    let ball = spawn(&mut f, "dynamic", &[BodyDef::new([0.0, 2.0, 0.0], Shape::Sphere(0.5))])[0];
    let mut rt = runtime(&m, f, 2);
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
    }
    let (p, v) = (pos(rt.fabric(), ball), vel(rt.fabric(), ball));
    assert!((p[1] - 0.5).abs() < 0.02, "rests on the ground: {p:?}");
    assert!(v.iter().all(|x| x.abs() < 0.05), "at rest: {v:?}");
}

fn boxes(rows: u32) -> Vec<BodyDef> {
    // a pyramid of unit boxes, rows from the bottom
    let mut v = Vec::new();
    for r in 0..rows {
        for i in 0..rows - r {
            let x = i as f32 * 1.02 - (rows - r - 1) as f32 * 0.51;
            v.push(BodyDef::new([x, 0.5 + r as f32 * 1.0, 0.0], Shape::Box([0.5, 0.5, 0.5])));
        }
    }
    v
}

#[test]
fn a_box_tower_stands() {
    let m = module("tower");
    let mut f = fabric();
    ground(&mut f, 20.0);
    let defs: Vec<BodyDef> = (0..8).map(|k| BodyDef::new([0.0, 0.5 + k as f32, 0.0], Shape::Box([0.5, 0.5, 0.5]))).collect();
    let ids = spawn(&mut f, "dynamic", &defs);
    let mut rt = runtime(&m, f, 4);
    for _ in 0..240 {
        rt.run_frame(DT).unwrap();
    }
    for (k, &id) in ids.iter().enumerate() {
        let p = pos(rt.fabric(), id);
        assert!(p[0].abs() < 0.02 && p[2].abs() < 0.02, "box {k} drifted: {p:?}");
        assert!((p[1] - (0.5 + k as f32)).abs() < 0.05, "box {k} height: {p:?}");
    }
}

#[test]
fn a_pyramid_stands() {
    let m = module("pyramid");
    let mut f = fabric();
    ground(&mut f, 40.0);
    let defs = boxes(20); // spec 08 P1 exit test: 20 rows, 210 boxes
    let ids = spawn(&mut f, "dynamic", &defs);
    let mut rt = runtime(&m, f, 8);
    let relax = rt.executor().job_id("relax").unwrap();
    let mut colors = Vec::new();
    for frame in 0..240 {
        rt.run_frame(DT).unwrap();
        if frame == 10 {
            colors = rt.executor().color_sizes(relax).unwrap(); // before it falls asleep
        }
    }
    let mut worst = 0.0f32;
    for (d, &id) in defs.iter().zip(&ids) {
        let p = pos(rt.fabric(), id);
        let e = ((p[0] - d.pos[0]).powi(2) + (p[1] - d.pos[1]).powi(2) + (p[2] - d.pos[2]).powi(2)).sqrt();
        worst = worst.max(e);
    }
    assert!(worst < 0.1, "a box moved {worst} m");
    let all_asleep = {
        let f = rt.fabric();
        let z = f.schema().find_component("Sleeping").unwrap();
        ids.iter().all(|&id| f.has(id, z))
    };
    assert!(all_asleep, "the pyramid sleeps");
    assert!(colors.iter().filter(|&&n| n > 0).count() > 2, "contacts spread over colors: {colors:?}");
}

#[test]
fn the_simulation_is_identical_on_any_thread_count() {
    let m = module("determinism");
    let mut runs: Vec<Vec<[u32; 3]>> = Vec::new();
    for threads in [1, 3, 8, 16] {
        let mut f = fabric();
        ground(&mut f, 40.0);
        let mut defs = boxes(6);
        for k in 0..60u32 {
            let (x, z) = ((k % 8) as f32 * 0.9 - 3.0, (k / 8) as f32 * 0.9 - 3.0);
            defs.push(BodyDef::new([x, 8.0 + (k % 3) as f32, z], Shape::Sphere(0.4)));
        }
        let ids = spawn(&mut f, "dynamic", &defs);
        let mut rt = runtime(&m, f, threads);
        for _ in 0..90 {
            rt.run_frame(DT).unwrap();
        }
        // the spheres fell onto the pyramid and the ground
        let low = ids[21..].iter().filter(|&&id| pos(rt.fabric(), id)[1] < 6.0).count();
        assert!(low > 50, "{low} spheres came down");
        runs.push(ids.iter().map(|&id| pos(rt.fabric(), id).map(f32::to_bits)).collect());
    }
    assert!(runs.windows(2).all(|w| w[0] == w[1]), "positions differ between thread counts");
}

#[test]
fn spheres_pile_up_in_a_box() {
    let m = module("pile");
    let mut f = fabric();
    ground(&mut f, 20.0);
    // walls of a 6 x 6 container
    let walls = [
        BodyDef::new([3.25, 2.0, 0.0], Shape::Box([0.25, 2.0, 3.5])),
        BodyDef::new([-3.25, 2.0, 0.0], Shape::Box([0.25, 2.0, 3.5])),
        BodyDef::new([0.0, 2.0, 3.25], Shape::Box([3.5, 2.0, 0.25])),
        BodyDef::new([0.0, 2.0, -3.25], Shape::Box([3.5, 2.0, 0.25])),
    ];
    spawn(&mut f, "static", &walls);
    let mut defs = Vec::new();
    for k in 0..1000u32 {
        let (x, y, z) = ((k % 10) as f32 * 0.55 - 2.5, 2.0 + (k / 100) as f32 * 0.6, ((k / 10) % 10) as f32 * 0.55 - 2.5);
        defs.push(BodyDef::new([x, y, z], Shape::Sphere(0.25)));
    }
    let ids = spawn(&mut f, "dynamic", &defs);
    let mut rt = runtime(&m, f, 16);
    for _ in 0..300 {
        rt.run_frame(DT).unwrap();
    }
    let f = rt.fabric();
    for &id in &ids {
        let p = pos(f, id);
        assert!(p[1] > 0.2 && p[0].abs() < 3.0 && p[2].abs() < 3.0, "sphere escaped or sank: {p:?}");
    }
    // settled: slow
    let fast = ids.iter().filter(|&&id| vel(f, id).iter().map(|x| x * x).sum::<f32>() > 0.25).count();
    assert!(fast < 10, "{fast} spheres still moving");
}

fn asleep(f: &se_fabric::Fabric, ids: &[u32]) -> usize {
    let s = f.schema().find_component("Sleeping").unwrap();
    ids.iter().filter(|&&id| f.has(id, s)).count()
}

#[test]
fn restitution_bounces_and_never_adds_energy() {
    let m = module("bounce");
    let mut peaks = Vec::new();
    for e in [0.0f32, 0.8] {
        let mut f = fabric();
        ground(&mut f, 20.0);
        let mut d = BodyDef::new([0.0, 3.0, 0.0], Shape::Sphere(0.5));
        d.restitution = e;
        let ball = spawn(&mut f, "dynamic", &[d])[0];
        let mut rt = runtime(&m, f, 2);
        let (mut landed, mut peak) = (false, 0.0f32);
        for _ in 0..180 {
            rt.run_frame(DT).unwrap();
            let (p, v) = (pos(rt.fabric(), ball), vel(rt.fabric(), ball));
            landed |= p[1] < 0.6;
            if landed {
                peak = peak.max(p[1]);
            }
            let _ = v;
        }
        peaks.push(peak);
    }
    // e = 0.8 from 2.5 m above contact: about 0.64 * 2.5 = 1.6 m back up; e = 0 stays down
    assert!(peaks[0] < 0.6, "no bounce without restitution: {peaks:?}");
    assert!(peaks[1] > 0.5 + 1.2 && peaks[1] < 0.5 + 2.5 * 0.8 * 0.8 + 0.05, "bounce height: {peaks:?}");
}

#[test]
fn a_resting_stack_sleeps_and_wakes_on_impact() {
    let m = module("sleep");
    let mut f = fabric();
    ground(&mut f, 20.0);
    let defs: Vec<BodyDef> = (0..8).map(|k| BodyDef::new([0.0, 0.5 + k as f32, 0.0], Shape::Box([0.5, 0.5, 0.5]))).collect();
    let tower = spawn(&mut f, "dynamic", &defs);
    let mut rt = runtime(&m, f, 4);
    let mut slept_at = None;
    for frame in 0..180 {
        rt.run_frame(DT).unwrap();
        if slept_at.is_none() && asleep(rt.fabric(), &tower) == tower.len() {
            slept_at = Some(frame);
        }
    }
    let slept_at = slept_at.expect("the tower falls asleep");
    assert!(slept_at < 90, "asleep after {slept_at} frames");
    let rest: Vec<[f32; 3]> = tower.iter().map(|&id| pos(rt.fabric(), id)).collect();
    for _ in 0..30 {
        rt.run_frame(DT).unwrap();
    }
    for (k, &id) in tower.iter().enumerate() {
        assert_eq!(pos(rt.fabric(), id), rest[k], "a sleeping box does not move");
    }

    // a sphere falls on top: the tower wakes, then sleeps again
    let mut d = BodyDef::new([0.0, 10.0, 0.0], Shape::Sphere(0.4));
    d.density = 4000.0;
    let ball = spawn(rt.fabric_mut(), "dynamic", &[d])[0];
    let mut woke = false;
    for _ in 0..240 {
        rt.run_frame(DT).unwrap();
        woke |= asleep(rt.fabric(), &tower) < tower.len();
    }
    assert!(woke, "the impact wakes the tower");
    let mut all: Vec<u32> = tower.clone();
    all.push(ball);
    assert_eq!(asleep(rt.fabric(), &all), all.len(), "everything sleeps again");
    assert!(pos(rt.fabric(), ball)[1] > 8.0, "the ball rests on the tower: {:?}", pos(rt.fabric(), ball));
}
