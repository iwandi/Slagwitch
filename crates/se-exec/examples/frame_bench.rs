//! M3 exit benchmark (06 roadmap): 1M-instance `integrate` frames on the worker pool.
//!   cargo run -p se-exec --release --example frame_bench [pattern]
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::Path;
use std::time::Instant;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let data = root.join("tests/data/game");
    let pattern = std::env::args().nth(1).unwrap_or_else(|| "crowd".into());
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f0 = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions {
        out_dir: root.join("../../target/frame_bench"),
        job_files: vec![root.join("examples/integrate.slang")],
        cpu_features: host_cpu_features(),
    };
    let module = build_jobs(&f0.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    drop(f0);
    let n = 1u32 << 20;
    let logical = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1);
    println!("1M `{pattern}` integrate frames, pinned workers (SMT-aware), best of 5 x 200 frames");
    println!("{:>8} {:>12} {:>10} {:>10}", "threads", "ms/frame", "GB/s", "stolen");
    for threads in [1, 2, 4, 8, 16, 32].into_iter().filter(|t| *t <= logical) {
        let fabric = Fabric::create(c.arena, &c.schema).unwrap();
        let ex = Executor::load(module.clone()).unwrap();
        let mut rt = Runtime::new(fabric, ex, &SolveOptions::default(), RuntimeConfig { threads, reserve: 0, pin: true }).unwrap();
        let p = rt.fabric().schema().find_pattern(&pattern).unwrap();
        let mut ids = Vec::new();
        rt.fabric_mut().spawn(p, n, |r| ids.extend(r)).unwrap();
        let (pos, vel) = (rt.fabric().field("Transform.pos").unwrap(), rt.fabric().field("Velocity.linear").unwrap());
        for &id in &ids {
            rt.fabric_mut().write(id, pos, [id as f32, 0.0f32, 1.0f32]);
            rt.fabric_mut().write(id, vel, [1.0f32, 2.0, 3.0]);
        }
        let mut stolen = 0;
        for _ in 0..20 {
            stolen = rt.run_frame(1.0 / 60.0).unwrap().stolen; // warm-up
        }
        let mut best = f64::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            for _ in 0..200 {
                rt.run_frame(1.0 / 60.0).unwrap();
            }
            best = best.min(t.elapsed().as_secs_f64() / 200.0);
        }
        println!("{threads:>8} {:>12.4} {:>10.0} {stolen:>10}", best * 1e3, n as f64 * 36.0 / best / 1e9);
    }
}
