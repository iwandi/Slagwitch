//! M6 exit benchmark (06 roadmap): 100k boids with neighbor queries.
//!   cargo run -p se-exec --release --example boids_bench
//! Per frame: the `world` domain index is rebuilt (cell-sorted snapshot of position and
//! velocity), `flock` queries every boid's neighbors within r = 4, `move` integrates.
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::Path;
use std::time::Instant;

const N: u32 = 100_000;

fn hash(x: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B9) ^ 0x5bd1_e995;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h % 100_000) as f32 / 100_000.0
}

fn variant() -> &'static str {
    match std::env::args().nth(1).as_deref() {
        Some("cells") => "tests/data/boids/jobs/boids_cells.slang",
        Some("frozen") => "tests/data/boids/jobs/flock_only.slang",
        _ => "tests/data/boids/jobs/boids.slang",
    }
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let data = root.join("examples/boids");
    let p = se_schema::load_project(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let c = se_schema::compile(&p).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f0 = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions {
        out_dir: root
            .join("../../target")
            .join(format!("boids_bench_{}", variant().rsplit('/').next().unwrap().trim_end_matches(".slang"))),
        // `cells`: the next_range variant of flock; `frozen`: flock without move (positions never
        // change, so the domain index is updated in place instead of rebuilt)
        job_files: vec![root.join(variant())],
        cpu_features: host_cpu_features(),
    };
    let module = build_jobs(&f0.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    drop(f0);
    let logical = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1);
    if std::env::args().nth(1).as_deref() == Some("profile") {
        profile(&c, &module);
        return;
    }
    let solve = SolveOptions { phases: p.pipeline.phases.clone(), ..Default::default() };
    println!("{N} boids, 3D domain 128^3 with 4^3 cells, neighbor radius 4; best of 5 x 20 frames");
    println!("{:>8} {:>12} {:>14} {:>14}", "threads", "ms/frame", "index ms", "neighbors/boid");
    for threads in [1, 2, 4, 8, 16, 32].into_iter().filter(|t| *t <= logical) {
        let fabric = Fabric::create(c.arena, &c.schema).unwrap();
        let mut ex = Executor::load(module.clone()).unwrap();
        let flock = ex.job_id("flock").unwrap();
        ex.set_uniform(flock, "radius", 4.0f32).unwrap();
        let mut rt = Runtime::new(fabric, ex, &solve, RuntimeConfig { threads, reserve: 0, pin: true }).unwrap();
        let pat = rt.fabric().schema().find_pattern("boid").unwrap();
        let mut ids = Vec::new();
        rt.fabric_mut().spawn(pat, N, |r| ids.extend(r)).unwrap();
        let (pos, vel) = (rt.fabric().field("Transform.pos").unwrap(), rt.fabric().field("Velocity.linear").unwrap());
        for &id in &ids {
            let x = [hash(id * 3) * 128.0 - 64.0, hash(id * 3 + 1) * 128.0 - 64.0, hash(id * 3 + 2) * 128.0 - 64.0];
            rt.fabric_mut().write(id, pos, x);
            rt.fabric_mut().write(id, vel, [hash(id + 7) - 0.5, hash(id + 11) - 0.5, hash(id + 13) - 0.5]);
        }
        // density at the start (separation scatters the flock over time)
        let all: Vec<[f32; 3]> = ids.iter().map(|&id| rt.fabric().read(id, pos).unwrap()).collect();
        let nb: usize = all
            .iter()
            .step_by(97)
            .map(|p| all.iter().filter(|q| (0..3).map(|a| (q[a] - p[a]) * (q[a] - p[a])).sum::<f32>() <= 16.0).count() - 1)
            .sum();
        let neighbors = nb as f64 / all.iter().step_by(97).count() as f64;
        rt.run_frame(0.05).unwrap(); // warm-up
        let mut best = f64::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            for _ in 0..20 {
                rt.run_frame(0.05).unwrap();
            }
            best = best.min(t.elapsed().as_secs_f64() * 1e3 / 20.0);
        }
        // index build timings of the last frame (parallel on the runtime's pool)
        let world = rt.fabric().schema().find_domain("world").unwrap();
        let st = rt.executor().index_stats(world).unwrap();
        let index_ms = (st.gather_us + st.sort_us + st.scatter_us) / 1e3;
        println!(
            "{threads:>8} {best:>12.3} {index_ms:>14.3} {neighbors:>14.1}   ({:?}: gather {:.0} / sort {:.0} / scatter {:.0} us)",
            st.mode, st.gather_us, st.sort_us, st.scatter_us
        );
    }
}

/// Single-thread breakdown: index build steps, flock at r = 4 and at a tiny radius (query
/// overhead without neighbors), move.
fn profile(c: &se_schema::Compiled, module: &se_slang::JobModule) {
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let mut ex = Executor::load(module.clone()).unwrap();
    let (flock, mv) = (ex.job_id("flock").unwrap(), ex.job_id("move").unwrap());
    let pat = f.schema().find_pattern("boid").unwrap();
    let mut ids = Vec::new();
    f.spawn(pat, N, |r| ids.extend(r)).unwrap();
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    for &id in &ids {
        f.write(id, pos, [hash(id * 3) * 128.0 - 64.0, hash(id * 3 + 1) * 128.0 - 64.0, hash(id * 3 + 2) * 128.0 - 64.0]);
        f.write(id, vel, [0.0f32, 0.0, 0.0]);
    }
    let world = f.schema().find_domain("world").unwrap();
    let time = |ex: &mut Executor, f: &mut Fabric, j, n: u32| {
        ex.run(j, f);
        let t = Instant::now();
        for _ in 0..n {
            ex.run(j, f);
        }
        t.elapsed().as_secs_f64() * 1e3 / n as f64
    };
    for r in [4.0f32, 0.001] {
        ex.set_uniform(flock, "radius", r).unwrap();
        println!("flock r = {r:<6}: {:7.2} ms (index rebuilt in each run)", time(&mut ex, &mut f, flock, 10));
    }
    println!("move           : {:7.2} ms", time(&mut ex, &mut f, mv, 10));
    let st = ex.run(flock, &mut f);
    println!(
        "flock batches  : {} direct, {} masked, {} indexed ({} items)",
        st.direct_batches, st.masked_batches, st.indexed_batches, st.indexed_items
    );
    let s = ex.index_stats(world).unwrap();
    println!(
        "index          : gather {:.0} us, sort {:.0} us, scatter {:.0} us ({} entries, {} cells)",
        s.gather_us, s.sort_us, s.scatter_us, s.entries, s.cells
    );
}
