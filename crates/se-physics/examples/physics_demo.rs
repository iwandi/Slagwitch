//! P1 demo (spec 08): a 20-row box pyramid and N spheres (default 10k) poured into a walled box,
//! simulated by the physics jobs and drawn by se-render.
//!
//!   cargo run -p se-physics --release --example physics_demo
//!   options: --spheres N  --capsules N  --ragdolls N  --cars N  --walkers N  --rocks N  --bullet-time S  --frames N  --offscreen  --capture out.png  --threads N  --look x,y,z,tx,ty,tz
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_physics::{BodyDef, Fields, Hull, Shape, ragdoll, spawn_joints, vehicle};
use se_render::{Camera, Mesh, RenderConfig, Renderer, Target, win32};
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFFFF) as f32 / 16_777_216.0
}

/// Rock hulls (P3e): each has its own mesh, from 5 on.
static ROCKS: OnceLock<Vec<Arc<Hull>>> = OnceLock::new();

fn rocks() -> &'static [Arc<Hull>] {
    ROCKS.get_or_init(|| {
        (0..6u32)
            .map(|k| {
                // 14 points on a squashed, jittered sphere
                let pts: Vec<[f32; 3]> = (0..14u32)
                    .map(|i| {
                        let (u, v) = (hash(k * 97 + i * 2), hash(k * 97 + i * 2 + 1));
                        let (z, a) = (2.0 * u - 1.0, v * std::f32::consts::TAU);
                        let r = (1.0 - z * z).sqrt();
                        let s = 0.35 + 0.15 * hash(k * 31 + i + 500);
                        [s * r * a.cos() * 1.3, s * z * 0.8, s * r * a.sin()]
                    })
                    .collect();
                Arc::new(Hull::new(&pts).expect("rock hull"))
            })
            .collect()
    })
}

fn spawn(f: &mut Fabric, pattern: &str, defs: &[BodyDef], color: impl Fn(usize) -> [f32; 4]) -> Vec<u32> {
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
            Shape::Hull(ref h) => (5 + rocks().iter().position(|r| Arc::ptr_eq(r, h)).expect("a demo rock") as u32, [1.0; 3]),
        };
        f.write(id, mesh, m);
        f.write(id, scale, s);
        f.write(id, col, color(k));
    }
    ids
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut spheres, mut frames, mut offscreen, mut capture, mut threads) = (10_000u32, None::<u64>, false, None::<PathBuf>, 0usize);
    let mut ragdolls = 40u32;
    let mut cars = 6u32;
    let mut walkers = 16u32;
    let mut rock_count = 300u32;
    let mut bullet_time = 1.0f32;
    let mut capsules = 1000u32;
    let mut look: Option<[f32; 6]> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--spheres" => spheres = args.next().and_then(|v| v.parse().ok()).expect("--spheres N"),
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()),
            "--offscreen" => offscreen = true,
            "--capture" => capture = args.next().map(PathBuf::from),
            "--capsules" => capsules = args.next().and_then(|v| v.parse().ok()).expect("--capsules N"),
            "--ragdolls" => ragdolls = args.next().and_then(|v| v.parse().ok()).expect("--ragdolls N"),
            "--cars" => cars = args.next().and_then(|v| v.parse().ok()).expect("--cars N"),
            "--walkers" => walkers = args.next().and_then(|v| v.parse().ok()).expect("--walkers N"),
            "--rocks" => rock_count = args.next().and_then(|v| v.parse().ok()).expect("--rocks N"),
            "--bullet-time" => bullet_time = args.next().and_then(|v| v.parse().ok()).expect("--bullet-time S"),
            "--look" => {
                let v: Vec<f32> = args.next().expect("--look x,y,z,tx,ty,tz").split(',').filter_map(|x| x.parse().ok()).collect();
                look = Some([v[0], v[1], v[2], v[3], v[4], v[5]]);
            }
            "--threads" => threads = args.next().and_then(|v| v.parse().ok()).expect("--threads N"),
            o => eprintln!("unknown argument {o}"),
        }
    }
    if offscreen && frames.is_none() {
        frames = Some(600);
    }
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/stack");
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/physics_demo");
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions {
        out_dir: out.clone(),
        job_files: vec![se_physics::job_file(), data.join("jobs/probes.slang"), data.join("jobs/characters.slang")],
        cpu_features: host_cpu_features(),
    };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));

    // ---- scene ------------------------------------------------------------------------------------
    let grey = |_| [0.35f32, 0.37, 0.4, 1.0];
    spawn(&mut f, "static", &[BodyDef::new([0.0, -0.5, 0.0], Shape::Box([60.0, 0.5, 60.0]))], grey);
    let (cx, half) = (14.0f32, 8.0f32); // the sphere container, beside the pyramid
    let walls = [
        BodyDef::new([cx + half + 0.25, 3.0, 0.0], Shape::Box([0.25, 3.0, half + 0.5])),
        BodyDef::new([cx - half - 0.25, 3.0, 0.0], Shape::Box([0.25, 3.0, half + 0.5])),
        BodyDef::new([cx, 3.0, half + 0.25], Shape::Box([half + 0.5, 3.0, 0.25])),
        BodyDef::new([cx, 3.0, -half - 0.25], Shape::Box([half + 0.5, 3.0, 0.25])),
    ];
    spawn(&mut f, "static", &walls, |_| [0.3, 0.32, 0.36, 1.0]);
    let mut boxes = Vec::new();
    let rows = 20u32;
    for r in 0..rows {
        for i in 0..rows - r {
            let x = i as f32 * 1.02 - (rows - r - 1) as f32 * 0.51 - 14.0;
            boxes.push(BodyDef::new([x, 0.5 + r as f32, 0.0], Shape::Box([0.5, 0.5, 0.5])));
        }
    }
    spawn(&mut f, "dynamic", &boxes, |k| [0.85, 0.55 + 0.3 * hash(k as u32), 0.25, 1.0]);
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
    spawn(&mut f, "dynamic", &balls, |k| [0.2 + 0.6 * hash(k as u32 * 3), 0.4 + 0.5 * hash(k as u32 * 3 + 1), 0.9, 1.0]);
    // ragdolls rain onto the pyramid
    let mut joints = Vec::new();
    for k in 0..ragdolls {
        let r = ragdoll([-14.0 + (hash(k * 5) - 0.5) * 8.0, 22.0 + 2.2 * k as f32, (hash(k * 5 + 1) - 0.5) * 3.0]);
        let tint = [0.3 + 0.6 * hash(k * 9), 0.3 + 0.6 * hash(k * 9 + 1), 0.3 + 0.6 * hash(k * 9 + 2), 1.0];
        let ids = spawn(&mut f, "dynamic", &r.bodies, |_| tint);
        for &(a, b, j) in &r.joints {
            joints.push((f.handle(ids[a]), f.handle(ids[b]), j));
        }
    }
    // cars drive circles in front of the pyramid and the container (P3c)
    for k in 0..cars {
        let v = vehicle([-40.0 + 16.0 * k as f32, 0.0, -30.0], hash(k * 17) * std::f32::consts::TAU);
        let tint = [0.9 * hash(k * 11), 0.5 + 0.4 * hash(k * 11 + 1), 0.9, 1.0];
        let ids = spawn(&mut f, "dynamic", &v.bodies, |b| if b == 0 { tint } else { [0.12, 0.12, 0.14, 1.0] });
        for &(a, b, mut j) in &v.joints {
            j.motor_speed = 6.0 / v.wheel_radius;
            j.steer_angle = 0.3;
            joints.push((f.handle(ids[a]), f.handle(ids[b]), j));
        }
    }
    spawn_joints(&mut f, &joints);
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
            let shape = rocks()[k as usize % rocks().len()].clone();
            let a = hash(k * 7 + 3) * std::f32::consts::TAU;
            let q = [0.0, (0.5 * a).sin(), 0.0, (0.5 * a).cos()];
            let at = [-22.0 + (hash(k * 7) - 0.5) * 6.0, 4.0 + 0.6 * k as f32 / 4.0, 16.0 + (hash(k * 7 + 1) - 0.5) * 6.0];
            let (pos, rot) = shape.place(at, q);
            BodyDef { rot, ..BodyDef::new(pos, Shape::Hull(shape)) }
        })
        .collect();
    spawn(&mut f, "dynamic", &heap, |k| {
        let g = 0.45 + 0.25 * hash(k as u32 * 5);
        [g, g * 0.92, g * 0.85, 1.0]
    });
    // capsules rain into the container, tilted at random headings
    let caps: Vec<BodyDef> = (0..capsules)
        .map(|k| {
            let a = hash(k * 13) * std::f32::consts::TAU;
            let (sy, cy, sx, cx_) = ((a * 0.5).sin(), (a * 0.5).cos(), 0.35f32.sin(), 0.35f32.cos());
            let q = [cy * sx, sy * cx_, -sy * sx, cy * cx_]; // heading about y, then a tilt about x
            let p =
                [cx + (hash(k * 13 + 1) - 0.5) * (2.0 * half - 2.0), 30.0 + 0.04 * k as f32, (hash(k * 13 + 2) - 0.5) * (2.0 * half - 2.0)];
            BodyDef { rot: q, ..BodyDef::new(p, Shape::Capsule { radius: 0.25, half_height: 0.5 }) }
        })
        .collect();
    spawn(&mut f, "dynamic", &caps, |k| [0.95, 0.4 + 0.4 * hash(k as u32 * 7), 0.3, 1.0]);
    println!("{} boxes, {spheres} spheres, {ragdolls} ragdolls, {cars} cars ({} joints)", boxes.len(), joints.len());

    let p = se_schema::load_project(&data).unwrap().pipeline;
    let mut ex = Executor::load(m).unwrap();
    se_physics::configure(&mut ex, [0.0, -10.0, 0.0], 1.0, 100.0).unwrap();
    let walk = ex.job_id("walk").unwrap();
    ex.set_uniform(walk, "max_radius", 1.0f32).unwrap();
    ex.set_uniform(walk, "max_static_radius", 100.0f32).unwrap();
    let solve = SolveOptions {
        phases: p.phases,
        repeat: p.repeat.into_iter().collect(),
        clocks: p.clocks.into_iter().map(|c| (c.name, c.parent)).collect(),
        phase_clocks: p.phase_clocks.into_iter().collect(),
        ..Default::default()
    };
    let mut rt =
        Runtime::new(f, ex, &solve, RuntimeConfig { threads, reserve: 1, pin: false }).unwrap_or_else(|e| panic!("{}", e.join("\n")));
    // bullet time (spec 09 §3): physics on the world clock slows down; the walkers (game time) do not
    rt.clocks_mut().set_scale(se_exec::CLOCK_WORLD, bullet_time);
    let contact = rt.fabric().schema().find_pattern("contact").unwrap();

    // ---- render -----------------------------------------------------------------------------------
    let window = (!offscreen).then(|| win32::Window::new("Slang-Eng P1 physics", 1600, 900));
    let target = match &window {
        Some(w) => Target::Window(w),
        None => Target::Offscreen { width: 1600, height: 900 },
    };
    let cfg = RenderConfig { validation: false, out_dir: out, vsync: true };
    let meshes = [
        Mesh::cube(),
        Mesh::sphere_lods(24, 16, 3),
        Mesh::capsule(0.25, 0.5, 16, 12),
        Mesh::capsule(0.35, 0.12, 24, 12),
        Mesh::capsule(0.3, 0.6, 16, 12),
    ];
    let mut meshes = meshes.to_vec();
    meshes.extend(rocks().iter().map(|h| Mesh::convex(&h.points, &h.triangles)));
    // the mesh table: Mesh assets 0.. in the fabric (spec 07 §7)
    se_render::store_meshes(rt.fabric_mut(), &meshes, &[]).unwrap_or_else(|e| panic!("{e}"));
    let mut ren = Renderer::new(target, rt.fabric(), &cfg).unwrap_or_else(|e| panic!("{e}"));
    let relax = rt.executor().job_id("relax").unwrap();

    let start = Instant::now();
    let (mut frame, mut stat_t, mut n, mut sim_ms, mut ren_ms) = (0u64, Instant::now(), 0u32, 0.0f64, 0.0f64);
    let mut phases = [0.0f32; 8];
    loop {
        if let Some(w) = &window {
            if !w.pump() {
                break;
            }
            if w.take_resized() {
                ren.resize();
            }
        }
        if frames.is_some_and(|k| frame >= k) {
            break;
        }
        let t = Instant::now();
        let st = rt.run_frame(1.0 / 60.0).unwrap();
        sim_ms += t.elapsed().as_secs_f64() * 1e3;
        for (a, b) in phases.iter_mut().zip(st.phase_us) {
            *a += b as f32 * 1e-3;
        }
        let a = start.elapsed().as_secs_f32() * 0.1;
        let cam = match look {
            Some(l) => Camera::look_at([l[0], l[1], l[2]], [l[3], l[4], l[5]]),
            None => Camera::look_at([a.cos() * 34.0, 16.0, a.sin() * 34.0], [0.0, 4.0, 0.0]),
        };
        if capture.is_some() && frames.is_some_and(|k| frame + 1 == k) {
            ren.capture_next();
        }
        let rep = ren.render(&mut rt, &cam).unwrap_or_else(|e| panic!("{e}"));
        ren_ms += rep.cpu_ms;
        n += 1;
        frame += 1;
        if stat_t.elapsed() >= Duration::from_secs(1) {
            let colors = rt.executor().color_sizes(relax).unwrap();
            let used = colors.iter().filter(|&&c| c > 0).count();
            println!(
                "{:>6.1} fps | sim {:>6.2} ms ({} levels) | render cpu {:>5.2} ms | contacts {:>6} in {used} colors (overflow {}) | +{} -{} contacts/frame",
                n as f64 / stat_t.elapsed().as_secs_f64(),
                sim_ms / n as f64,
                st.levels,
                ren_ms / n as f64,
                rt.fabric().pattern_live(contact),
                colors[colors.len() - 1],
                st.spawned,
                st.despawned,
            );
            let names = ["broad", "pairs", "narrow", "substep", "finish", "islands", "sleep"];
            let parts: Vec<String> = names.iter().zip(phases).map(|(nm, ms)| format!("{nm} {:.2}", ms / n as f32)).collect();
            println!("         phases (ms): {}", parts.join(" | "));
            phases = [0.0; 8];
            stat_t = Instant::now();
            (n, sim_ms, ren_ms) = (0, 0.0, 0.0);
        }
    }
    if let Some(path) = &capture
        && let Some(px) = ren.take_capture()
    {
        let (w, h) = ren.extent();
        se_render::png::write_rgba(path, w, h, &px).expect("write png");
        println!("captured {}", path.display());
    }
    ren.wait_idle();
}
