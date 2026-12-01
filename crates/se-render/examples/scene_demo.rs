//! M8a demo (spec 07 R2): N instances (default 1M) in the fabric, a fraction of them spinning
//! (a CPU job: only their pages are uploaded), GPU instance cull + compute meshlet cull + mesh-shader draw.
//!
//!   cargo run -p se-render --release --example scene_demo
//!   cargo run -p se-render --release --example scene_demo -- --frames 600 --capture scene.png
//!   options: --instances N  --spin F (fraction, default 0.1)  --offscreen  --validation  --novsync
//!            --overview (camera high above: every instance in view)  --stats (meshlet/triangle counters)
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_render::{Camera, Mesh, RenderConfig, Renderer, Target, win32};
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFFFF) as f32 / 16_777_216.0
}

#[derive(Default)]
struct Acc {
    frames: u32,
    sim_ms: f64,
    cpu_ms: f64,
    upload_ms: f64,
    gpu_ms: f64,
    bytes: usize,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut n, mut spin, mut frames, mut capture) = (1_000_000u32, 0.1f32, None::<u64>, None::<PathBuf>);
    let (mut offscreen, mut validation, mut vsync, mut overview, mut stats) = (false, false, true, false, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--instances" => n = args.next().and_then(|v| v.parse().ok()).expect("--instances N"),
            "--spin" => spin = args.next().and_then(|v| v.parse().ok()).expect("--spin F"),
            "--frames" => frames = args.next().and_then(|v| v.parse().ok()),
            "--capture" => capture = args.next().map(PathBuf::from),
            "--offscreen" => offscreen = true,
            "--overview" => overview = true,
            "--stats" => stats = true,
            "--validation" => validation = true,
            "--novsync" => vsync = false,
            o => eprintln!("unknown argument {o}"),
        }
    }
    if offscreen && frames.is_none() {
        frames = Some(300);
    }

    // ---- fabric + jobs ------------------------------------------------------------------------------
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/scene");
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/scene_demo");
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions { out_dir: out.clone(), job_files: vec![data.join("jobs/spin.slang")], cpu_features: host_cpu_features() };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let t = Instant::now();
    let spinners = (n as f32 * spin) as u32;
    let mut ids = Vec::with_capacity(n as usize);
    for (pat, k) in [("prop", n - spinners), ("spinner", spinners)] {
        let p = f.schema().find_pattern(pat).unwrap();
        f.spawn(p, k, |r| ids.extend(r)).unwrap();
    }
    let side = (n as f32).sqrt().ceil() as u32;
    let fr = |p: &str| f.field(p).unwrap();
    let (pos, rot, scale, mesh, color, speed) =
        (fr("Transform.pos"), fr("Transform.rot"), fr("Transform.scale"), fr("Renderable.mesh"), fr("Renderable.color"), fr("Spin.speed"));
    // spinners are spread over the grid (shuffled slots), so they are on screen
    let mut slots: Vec<u32> = (0..n).collect();
    for i in (1..slots.len()).rev() {
        slots.swap(i, (hash(i as u32 * 31) * (i + 1) as f32) as usize % (i + 1));
    }
    for (&id, &slot) in ids.iter().zip(&slots) {
        let (gx, gz) = ((slot % side) as f32, (slot / side) as f32);
        let s = 0.4 + 0.5 * hash(id * 11);
        f.write(id, pos, [(gx - side as f32 * 0.5) * 2.0, s * 0.5 + hash(id * 13) * 1.5, (gz - side as f32 * 0.5) * 2.0]);
        let a = hash(id * 17) * std::f32::consts::TAU;
        f.write(id, rot, [0.0f32, (a * 0.5).sin(), 0.0, (a * 0.5).cos()]);
        f.write(id, scale, [s, s * (0.6 + hash(id * 19)), s]);
        f.write(id, mesh, (hash(id) * 2.0) as u32);
        f.write(id, color, [0.25 + 0.75 * hash(id * 3), 0.25 + 0.75 * hash(id * 3 + 1), 0.25 + 0.75 * hash(id * 3 + 2), 1.0f32]);
        if f.has(id, speed.comp) {
            f.write(id, speed, 0.5 + 2.5 * hash(id * 7));
        }
    }
    println!(
        "{n} instances ({spinners} spinning) in {:.0} ms, arena {:.1} MiB",
        t.elapsed().as_secs_f64() * 1e3,
        f.arena().brk() as f64 / (1 << 20) as f64
    );
    let p = se_schema::load_project(&data).unwrap().pipeline;
    let ex = Executor::load(m).unwrap();
    let mut rt =
        Runtime::new(f, ex, &SolveOptions { phases: p.phases, ..Default::default() }, RuntimeConfig { threads: 0, reserve: 1, pin: false })
            .unwrap();

    // ---- renderer -------------------------------------------------------------------------------------
    let window = (!offscreen).then(|| win32::Window::new("Slang-Eng M8a scene", 1600, 900));
    let target = match &window {
        Some(w) => Target::Window(w),
        None => Target::Offscreen { width: 1600, height: 900 },
    };
    // the render module's kernels (spec 15 C3): the meshes and their meshlets
    let ko = se_slang::kernel::KernelOptions {
        out_dir: out.join("kernels"),
        files: se_render::kernel_files(),
        cpu_features: host_cpu_features(),
    };
    let mut k = se_slang::kernel::build_kernels(&rt.fabric().schema(), &ko).unwrap_or_else(|e| panic!("{e}"));
    let meshes = [Mesh::cube(&mut k).unwrap(), Mesh::sphere_lods(&mut k, 24, 16, 3).unwrap()];
    let cfg = RenderConfig { validation, out_dir: out, vsync };
    // the mesh table: Mesh assets 0.. in the fabric (spec 07 §7)
    se_render::store_meshes(rt.fabric_mut(), &mut k, &meshes, &[]).unwrap_or_else(|e| panic!("{e}"));
    let mut r = Renderer::new(target, rt.fabric(), &cfg).unwrap_or_else(|e| panic!("{e}"));
    r.stats = stats;

    let start = Instant::now();
    let (mut frame, mut stat_t, mut acc) = (0u64, Instant::now(), Acc::default());
    loop {
        if let Some(w) = &window {
            if !w.pump() {
                break;
            }
            if w.take_resized() {
                r.resize();
            }
        }
        if frames.is_some_and(|k| frame >= k) {
            break;
        }
        let ts = Instant::now();
        rt.run_frame(1.0 / 60.0).unwrap();
        acc.sim_ms += ts.elapsed().as_secs_f64() * 1e3;
        let t = start.elapsed().as_secs_f32() * 0.05;
        let radius = side as f32 * 0.35;
        let eye = if overview {
            [t.cos() * radius * 0.3, side as f32 * 1.9, t.sin() * radius * 0.3 + 1.0]
        } else {
            [t.cos() * radius, 40.0 + 25.0 * (t * 1.7).sin(), t.sin() * radius]
        };
        let cam = Camera { near: 0.5, ..Camera::look_at(eye, [0.0, 0.0, 0.0]) };
        if capture.is_some() && frames.is_some_and(|k| frame + 1 == k) {
            r.capture_next();
        }
        let rep = r.render(&mut rt, &cam).unwrap_or_else(|e| panic!("{e}"));
        acc.frames += 1;
        acc.cpu_ms += rep.cpu_ms;
        acc.upload_ms += rep.upload_ms;
        acc.gpu_ms += rep.gpu.map(|g| g.gpu_ms).unwrap_or(0.0);
        acc.bytes += rep.upload.bytes;
        frame += 1;
        if stat_t.elapsed() >= Duration::from_secs(1) {
            let k = acc.frames as f64;
            let g = rep.gpu.unwrap_or_default();
            println!(
                "{:>6.1} fps | sim {:>5.2} ms | render cpu {:>5.2} ms (upload {:>5.2}) | gpu {:>5.2} ms | {:>6.2} MiB/frame | visible {:>7} | meshlets {:>7}/{:<7} | {:>5.1} Mtri",
                k / stat_t.elapsed().as_secs_f64(),
                acc.sim_ms / k,
                acc.cpu_ms / k,
                acc.upload_ms / k,
                acc.gpu_ms / k,
                acc.bytes as f64 / k / (1 << 20) as f64,
                g.dispatched,
                g.meshlets_drawn,
                g.meshlets_in,
                g.triangles as f64 * 1e-6
            );
            stat_t = Instant::now();
            acc = Acc::default();
        }
    }
    if let Some(path) = &capture
        && let Some(px) = r.take_capture()
    {
        let (w, h) = r.extent();
        se_render::png::write_rgba(path, w, h, &px).expect("write png");
        println!("captured {}", path.display());
    }
    r.wait_idle();
    let (e, w) = se_render::validation_counts();
    println!("frames: {frame}, validation: {e} errors, {w} warnings");
}
