#![allow(dead_code)]
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::kernel::{KernelLib, KernelOptions, build_kernels};
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/scene")
}

pub fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-render").join(test)
}

pub fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

/// The render module's kernels (meshes, meshlets), built once per test binary.
pub fn kernels() -> &'static Mutex<KernelLib> {
    static K: OnceLock<Mutex<KernelLib>> = OnceLock::new();
    K.get_or_init(|| {
        let opts = KernelOptions { out_dir: out_dir("kernels"), files: se_render::kernel_files(), cpu_features: host_cpu_features() };
        Mutex::new(build_kernels(&fabric().schema(), &opts).unwrap_or_else(|e| panic!("build_kernels:\n{e}")))
    })
}

/// The scene project's runtime (job `spin`), on `threads` workers.
pub fn runtime(test: &str, threads: usize) -> Runtime {
    let f = fabric();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![data().join("jobs/spin.slang")], cpu_features: host_cpu_features() };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    let ex = Executor::load(m).unwrap();
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    Runtime::new(f, ex, &SolveOptions { phases: p.phases, ..Default::default() }, RuntimeConfig { threads, reserve: 0, pin: false })
        .unwrap()
}

pub fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFFFF) as f32 / 16_777_216.0
}

/// Spawns `n` instances of `pattern` on an `side` × `side` grid in the XZ plane (spacing 2),
/// mesh `i % meshes`, hashed colors; spinners get speeds. Returns their ids.
pub fn grid(f: &mut Fabric, pattern: &str, n: u32, side: u32, meshes: u32) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, n, |r| ids.extend(r)).unwrap();
    let (pos, mesh, color) = (f.field("Transform.pos").unwrap(), f.field("Renderable.mesh").unwrap(), f.field("Renderable.color").unwrap());
    let speed = f.field("Spin.speed");
    for (i, &id) in ids.iter().enumerate() {
        let (x, z) = ((i as u32 % side) as f32, (i as u32 / side) as f32);
        f.write(id, pos, [x * 2.0 - side as f32, 0.0, -z * 2.0 - 4.0]);
        f.write(id, mesh, i as u32 % meshes);
        f.write(id, color, [0.3 + 0.7 * hash(id * 3), 0.3 + 0.7 * hash(id * 3 + 1), 0.3 + 0.7 * hash(id * 3 + 2), 1.0f32]);
        if let Some(s) = speed.filter(|s| f.has(id, s.comp)) {
            f.write(id, s, 1.0 + hash(id * 7) * 3.0);
        }
    }
    ids
}
