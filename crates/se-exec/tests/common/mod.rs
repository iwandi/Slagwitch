#![allow(dead_code)]
use se_exec::Executor;
use se_fabric::Fabric;
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

pub fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/game")
}

pub fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-exec").join(test)
}

/// RON project -> fabric, Slang jobs -> compiled module.
pub fn build(test: &str) -> (Fabric, JobModule) {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let fabric = Fabric::create(c.arena, &c.schema).expect("fabric");
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data().join("jobs/sim.slang")], cpu_features: host_cpu_features() };
    let module = build_jobs(&fabric.schema(), &opts).unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    (fabric, module)
}

pub fn setup(test: &str) -> (Fabric, Executor) {
    let (f, m) = build(test);
    (f, Executor::load(m).expect("executor"))
}

pub fn spawn(f: &mut Fabric, pattern: &str, n: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    ids
}

pub type F3 = [f32; 3];

pub fn init_motion(f: &mut Fabric, ids: &[u32]) {
    let (pos, vel) = (f.field("Transform.pos").unwrap(), f.field("Velocity.linear").unwrap());
    for &id in ids {
        f.write(id, pos, [id as f32 * 0.25, -(id as f32), 7.0f32]);
        f.write(id, vel, [1.0 + (id % 5) as f32, 2.0f32, -0.5 * (id % 3) as f32]);
    }
}
