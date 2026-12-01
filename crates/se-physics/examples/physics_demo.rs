//! P1 demo (spec 08) on the app shell (spec 14 K4): a 20-row box pyramid, N spheres (default
//! 10k) poured into a walled box, capsules, convex rocks, ragdolls, cars and walking characters.
//! The project (`examples/physics_demo`: the physics test scene as a module, a camera job) runs on
//! `se_app`; this file is the scene's native module host, which generates the bodies.
//!
//!   cargo run -p se-physics --release --example physics_demo
//!   options: the app's (`--frames N --offscreen --capture out.png --threads N --report`, see
//!            `--help`) and `--var` spheres=N, capsules=N, ragdolls=N, cars=N, walkers=N, rocks=N,
//!            bullet_time=S (the world clock's scale)
use se_app::se_exec::runtime::Runtime;
use se_app::se_fabric::Fabric;
use se_app::se_game::Game;
use se_app::{App, LoadCtx, ModuleHost, Options};
use se_physics::{BodyDef, Fields, Hull, Shape, spawn_joints, vehicle};
use se_render::Mesh;
use se_slang::kernel::KernelLib;
use std::path::Path;
use std::sync::Arc;

fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFFFF) as f32 / 16_777_216.0
}

/// Rock hulls (P3e, the kernel `hull_build`): each has its own mesh, from 5 on.
fn rocks(k: &mut KernelLib) -> Result<Vec<Arc<Hull>>, String> {
    (0..6u32)
        .map(|r| {
            // 14 points on a squashed, jittered sphere
            let pts: Vec<[f32; 3]> = (0..14u32)
                .map(|i| {
                    let (u, v) = (hash(r * 97 + i * 2), hash(r * 97 + i * 2 + 1));
                    let (z, a) = (2.0 * u - 1.0, v * std::f32::consts::TAU);
                    let rr = (1.0 - z * z).sqrt();
                    let s = 0.35 + 0.15 * hash(r * 31 + i + 500);
                    [s * rr * a.cos() * 1.3, s * z * 0.8, s * rr * a.sin()]
                })
                .collect();
            Ok(Arc::new(Hull::new(k, &pts).map_err(|e| format!("rock hull: {e}"))?))
        })
        .collect()
}

fn spawn(f: &mut Fabric, pattern: &str, defs: &[BodyDef], rocks: &[Arc<Hull>], color: impl Fn(usize) -> [f32; 4]) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, defs.len() as u32, |r| ids.extend(r)).unwrap();
    let fields = Fields::new(f);
    let (mesh, col, scale) =
        (f.field("Renderable.mesh").unwrap(), f.field("Renderable.color").unwrap(), f.field("Transform.scale").unwrap());
    for (k, (&id, d)) in ids.iter().zip(defs).enumerate() {
        fields.write(f, id, d);
        let (m, s) = match d.shape {
            Shape::Sphere(r) => (1u32, [r; 3]),
            Shape::Box(h) => (0u32, h.map(|x| 2.0 * x)),
            // capsule meshes of the bodies' sizes: 2 for the rain, 3 for vehicle wheels
            Shape::Capsule { radius, .. } => (if radius == 0.25 { 2u32 } else { 3 }, [1.0; 3]),
            Shape::Hull(ref h) => (5 + rocks.iter().position(|r| Arc::ptr_eq(r, h)).expect("a demo rock") as u32, [1.0; 3]),
        };
        f.write(id, mesh, m);
        f.write(id, scale, s);
        f.write(id, col, color(k));
    }
    ids
}

/// The scene generator.
struct Scene {
    bullet_time: f32,
    ragdolls: u32,
}

impl ModuleHost for Scene {
    fn prepare_fabric(&mut self, cx: &mut LoadCtx) -> Result<(), String> {
        let var = |n: &str, d: u32| cx.vars.get(n).and_then(|v| v.parse().ok()).unwrap_or(d);
        let (spheres, capsules, ragdolls, cars, walkers, rock_count) =
            (var("spheres", 10_000), var("capsules", 1000), var("ragdolls", 40), var("cars", 6), var("walkers", 16), var("rocks", 300));
        self.bullet_time = cx.vars.get("bullet_time").and_then(|v| v.parse().ok()).unwrap_or(1.0);
        let rocks = rocks(cx.kernels)?;
        let kernels: &mut KernelLib = cx.kernels;
        let f: &mut Fabric = cx.fabric;
        // ---- scene ------------------------------------------------------------------------------------
        let grey = |_| [0.35f32, 0.37, 0.4, 1.0];
        spawn(f, "static", &[BodyDef::new([0.0, -0.5, 0.0], Shape::Box([60.0, 0.5, 60.0]))], &rocks, grey);
        let (cx, half) = (14.0f32, 8.0f32); // the sphere container, beside the pyramid
        let walls = [
            BodyDef::new([cx + half + 0.25, 3.0, 0.0], Shape::Box([0.25, 3.0, half + 0.5])),
            BodyDef::new([cx - half - 0.25, 3.0, 0.0], Shape::Box([0.25, 3.0, half + 0.5])),
            BodyDef::new([cx, 3.0, half + 0.25], Shape::Box([half + 0.5, 3.0, 0.25])),
            BodyDef::new([cx, 3.0, -half - 0.25], Shape::Box([half + 0.5, 3.0, 0.25])),
        ];
        spawn(f, "static", &walls, &rocks, |_| [0.3, 0.32, 0.36, 1.0]);
        let mut boxes = Vec::new();
        let rows = 20u32;
        for r in 0..rows {
            for i in 0..rows - r {
                let x = i as f32 * 1.02 - (rows - r - 1) as f32 * 0.51 - 14.0;
                boxes.push(BodyDef::new([x, 0.5 + r as f32, 0.0], Shape::Box([0.5, 0.5, 0.5])));
            }
        }
        spawn(f, "dynamic", &boxes, &rocks, |k| [0.85, 0.55 + 0.3 * hash(k as u32), 0.25, 1.0]);
        let side = ((spheres as f32).cbrt().ceil() as u32).max(1);
        let r = 0.25f32;
        let spacing = (2.0 * half - 1.0) / side as f32;
        let balls: Vec<BodyDef> = (0..spheres)
            .map(|k| {
                let (i, j, l) = (k % side, (k / side) % side, k / (side * side));
                let jitter = (hash(k) - 0.5) * 0.05;
                BodyDef::new(
                    [cx - half + 0.5 + i as f32 * spacing + jitter, 4.0 + l as f32 * 0.6, -half + 0.5 + j as f32 * spacing],
                    Shape::Sphere(r),
                )
            })
            .collect();
        spawn(f, "dynamic", &balls, &rocks, |k| [0.2 + 0.6 * hash(k as u32 * 3), 0.4 + 0.5 * hash(k as u32 * 3 + 1), 0.9, 1.0]);
        // the ragdolls are prefabs (templates/ragdoll.ron), spawned at install
        self.ragdolls = ragdolls;
        let mut joints = Vec::new();
        // cars drive circles in front of the pyramid and the container (P3c)
        for k in 0..cars {
            let v = vehicle([-40.0 + 16.0 * k as f32, 0.0, -30.0], hash(k * 17) * std::f32::consts::TAU);
            let tint = [0.9 * hash(k * 11), 0.5 + 0.4 * hash(k * 11 + 1), 0.9, 1.0];
            let ids = spawn(f, "dynamic", &v.bodies, &rocks, |b| if b == 0 { tint } else { [0.12, 0.12, 0.14, 1.0] });
            for &(a, b, mut j) in &v.joints {
                j.motor_speed = 6.0 / v.wheel_radius;
                j.steer_angle = 0.3;
                joints.push((f.handle(ids[a]), f.handle(ids[b]), j));
            }
        }
        spawn_joints(f, &joints);
        // kinematic characters walk in from a ring toward the middle (P3d, the test project's walk job)
        let walker = f.schema().find_pattern("character").unwrap();
        let (wp, wv, wm, wc) = (
            f.field("Transform.pos").unwrap(),
            f.field("Character.velocity").unwrap(),
            f.field("Renderable.mesh").unwrap(),
            f.field("Renderable.color").unwrap(),
        );
        let mut ids = Vec::new();
        f.spawn(walker, walkers, |r| ids.extend(r)).unwrap();
        for (k, &id) in ids.iter().enumerate() {
            let a = k as f32 / walkers as f32 * std::f32::consts::TAU;
            f.write(id, wp, [28.0 * a.cos(), 0.91, 28.0 * a.sin()]);
            f.write(id, wv, [-1.5 * a.cos(), 0.0, -1.5 * a.sin()]);
            f.write(id, wm, 4u32);
            f.write(id, wc, [0.95f32, 0.85, 0.2, 1.0]);
        }
        // rocks (convex hulls, P3e) tumble onto a heap beside the pyramid
        let heap: Vec<BodyDef> = (0..rock_count)
            .map(|k| {
                let shape = rocks[k as usize % rocks.len()].clone();
                let a = hash(k * 7 + 3) * std::f32::consts::TAU;
                let q = [0.0, (0.5 * a).sin(), 0.0, (0.5 * a).cos()];
                let at = [-22.0 + (hash(k * 7) - 0.5) * 6.0, 4.0 + 0.6 * k as f32 / 4.0, 16.0 + (hash(k * 7 + 1) - 0.5) * 6.0];
                let (pos, rot) = shape.place(at, q);
                BodyDef { rot, ..BodyDef::new(pos, Shape::Hull(shape)) }
            })
            .collect();
        spawn(f, "dynamic", &heap, &rocks, |k| {
            let g = 0.45 + 0.25 * hash(k as u32 * 5);
            [g, g * 0.92, g * 0.85, 1.0]
        });
        // capsules rain into the container, tilted at random headings
        let caps: Vec<BodyDef> = (0..capsules)
            .map(|k| {
                let a = hash(k * 13) * std::f32::consts::TAU;
                let (sy, cy, sx, cx_) = ((a * 0.5).sin(), (a * 0.5).cos(), 0.35f32.sin(), 0.35f32.cos());
                let q = [cy * sx, sy * cx_, -sy * sx, cy * cx_]; // heading about y, then a tilt about x
                let p = [
                    cx + (hash(k * 13 + 1) - 0.5) * (2.0 * half - 2.0),
                    30.0 + 0.04 * k as f32,
                    (hash(k * 13 + 2) - 0.5) * (2.0 * half - 2.0),
                ];
                BodyDef { rot: q, ..BodyDef::new(p, Shape::Capsule { radius: 0.25, half_height: 0.5 }) }
            })
            .collect();
        spawn(f, "dynamic", &caps, &rocks, |k| [0.95, 0.4 + 0.4 * hash(k as u32 * 7), 0.3, 1.0]);
        println!("{} boxes, {spheres} spheres, {ragdolls} ragdolls, {cars} cars ({} joints)", boxes.len(), joints.len());

        // the mesh table (Mesh assets 0.., spec 07 §7): cube, sphere, the capsules, the rocks
        let k = kernels;
        let mut meshes = vec![
            Mesh::cube(k)?,
            Mesh::sphere_lods(k, 24, 16, 3)?,
            Mesh::capsule(k, 0.25, 0.5, 16, 12)?,
            Mesh::capsule(k, 0.35, 0.12, 24, 12)?,
            Mesh::capsule(k, 0.3, 0.6, 16, 12)?,
        ];
        for h in &rocks {
            meshes.push(Mesh::convex(k, &h.points, &h.triangles)?);
        }
        se_render::store_meshes(f, k, &meshes, &[])?;
        Ok(())
    }

    fn install(&mut self, rt: &mut Runtime, game: &mut Game) -> Result<(), String> {
        // ragdolls rain onto the pyramid: the stack module's ragdoll prefab (root: the pelvis, 1 m
        // above the feet), one tint per ragdoll
        for k in 0..self.ragdolls {
            let feet = [-14.0 + (hash(k * 5) - 0.5) * 8.0, 22.0 + 2.2 * k as f32, (hash(k * 5 + 1) - 0.5) * 3.0];
            let tint = [0.3 + 0.6 * hash(k * 9), 0.3 + 0.6 * hash(k * 9 + 1), 0.3 + 0.6 * hash(k * 9 + 2), 1.0];
            game.spawn_prefab(rt, "ragdoll", Some([feet[0], feet[1] + 1.0, feet[2]]), |_, o| {
                o.set("Renderable.color", tint);
            })?;
        }
        // the physics world (gravity, query radii): the module's defaults, spelled out
        se_physics::configure(rt, [0.0, -10.0, 0.0], 1.0, 100.0)?;
        // bullet time (spec 09 §3): physics on the world clock slows down; the walkers (game time) do not
        rt.set_clock(se_app::se_exec::CLOCK_WORLD, self.bullet_time, false);
        Ok(())
    }
}

fn main() {
    let opts = Options::parse(std::env::args().skip(1)).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/physics_demo");
    let res = App::builder(&dir, opts).host(Box::new(Scene { bullet_time: 1.0, ragdolls: 0 })).open().and_then(|mut a| a.run());
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
