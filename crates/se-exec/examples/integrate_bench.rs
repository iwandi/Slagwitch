//! M2 exit benchmark: `integrate` over 1M instances in fabric blocks, single thread, vs a plain
//! Rust AVX2 loop over flat arrays with the same layout.
//!   cargo run -p se-exec --release --example integrate_bench
use se_exec::Executor;
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::Path;
use std::time::Instant;

type F3 = [f32; 3];

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
fn rust_integrate(pos: &mut [F3], vel: &[F3], dt: f32) {
    for (p, v) in pos.iter_mut().zip(vel) {
        p[0] += v[0] * dt;
        p[1] += v[1] * dt;
        p[2] += v[2] * dt;
    }
}

fn best<F: FnMut()>(reps: u32, mut f: F) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        for _ in 0..reps {
            f();
        }
        best = best.min(t.elapsed().as_secs_f64() / reps as f64);
    }
    best
}

fn main() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/game");
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/integrate_bench"),
        job_files: vec![data.join("jobs/sim.slang")],
        cpu_features: host_cpu_features(),
    };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    println!("jobs: reflect {:.0} ms, compile+link {:.0} ms", m.reflect_ms, m.compile_ms);
    let mut ex = Executor::load(m).unwrap();

    let n = 1 << 20;
    let unit = f.schema().find_pattern(&std::env::args().nth(1).unwrap_or("crowd".into())).unwrap();
    f.spawn(unit, n, |_| {}).unwrap();
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    for id in 0..n {
        f.write(id, pos, [id as f32, 0.0f32, 1.0f32]);
        f.write(id, vel, [1.0f32, 2.0, 3.0]);
    }
    let ig = ex.job_id("integrate").unwrap();
    ex.set_uniform(ig, "frame.dt", 1.0f32 / 60.0).unwrap();

    let st = ex.run(ig, &mut f);
    let t = best(50, || {
        ex.run(ig, &mut f);
    });
    println!("fabric integrate (Direct): {:.3} ms / 1M  = {:.3} ns/slot   {st:?}", t * 1e3, t * 1e9 / n as f64);

    let mut p: Vec<F3> = vec![[0.0; 3]; n as usize];
    let v: Vec<F3> = vec![[1.0, 2.0, 3.0]; n as usize];
    let r = best(50, || unsafe { rust_integrate(&mut p, &v, 1.0 / 60.0) });
    println!("rust avx2 loop:            {:.3} ms / 1M  = {:.3} ns/slot   ({:.0}% of Rust)", r * 1e3, r * 1e9 / n as f64, 100.0 * r / t);

    // with holes: every 4th despawned -> Masked batches
    for id in (0..n).step_by(4) {
        f.despawn(f.handle(id)).unwrap();
    }
    let st = ex.run(ig, &mut f);
    let t = best(50, || {
        ex.run(ig, &mut f);
    });
    println!("fabric integrate (Masked, 75% live): {:.3} ms = {:.3} ns/slot   {st:?}", t * 1e3, t * 1e9 / n as f64);
}
