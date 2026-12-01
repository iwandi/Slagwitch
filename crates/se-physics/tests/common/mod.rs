#![allow(dead_code)]
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_physics::{BodyDef, Fields, Hull, Shape};
use se_slang::kernel::{KernelLib, KernelOptions, build_kernels};
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const DT: f32 = 1.0 / 60.0;

pub fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/stack")
}

pub fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

pub fn module(test: &str) -> JobModule {
    let f = fabric();
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-physics").join(test),
        job_files: [se_physics::job_files(), vec![data().join("jobs/probes.slang"), data().join("jobs/characters.slang")]].concat(),
        cpu_features: host_cpu_features(),
    };
    build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("build_jobs:\n{e}"))
}

/// The test project's kernels (the physics module's `hull_build`), built once per test binary.
fn kernels() -> &'static Mutex<KernelLib> {
    static K: OnceLock<Mutex<KernelLib>> = OnceLock::new();
    K.get_or_init(|| {
        let project = se_schema::load_project(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
        let opts = KernelOptions {
            out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-physics").join("kernels"),
            files: project.kernel_files(),
            cpu_features: host_cpu_features(),
        };
        Mutex::new(build_kernels(&fabric().schema(), &opts).unwrap_or_else(|e| panic!("build_kernels:\n{e}")))
    })
}

/// The convex hull of `pts` (the kernel `hull_build`).
pub fn hull(pts: &[[f32; 3]]) -> Result<Hull, String> {
    Hull::new(&mut kernels().lock().unwrap(), pts)
}

pub fn runtime(m: &JobModule, f: Fabric, threads: usize) -> Runtime {
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let ex = Executor::load(m.clone()).unwrap();
    let opts = SolveOptions {
        phases: p.phases,
        repeat: p.repeat.into_iter().collect(),
        clocks: p.clocks.into_iter().map(|c| (c.name, c.parent)).collect(),
        phase_clocks: p.phase_clocks.into_iter().collect(),
        ..Default::default()
    };
    let mut rt =
        Runtime::new(f, ex, &opts, RuntimeConfig { threads, reserve: 0, pin: false }).unwrap_or_else(|e| panic!("{}", e.join("\n")));
    se_physics::configure(&mut rt, [0.0, -10.0, 0.0], 1.0, 100.0).unwrap();
    rt
}

/// Spawns bodies of `pattern` and sets them up.
pub fn spawn(f: &mut Fabric, pattern: &str, defs: &[BodyDef]) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, defs.len() as u32, |r| ids.extend(r)).unwrap();
    let fields = Fields::new(f);
    let (mesh, color, scale) =
        (f.field("Renderable.mesh").unwrap(), f.field("Renderable.color").unwrap(), f.field("Transform.scale").unwrap());
    for (&id, d) in ids.iter().zip(defs) {
        fields.write(f, id, d);
        let (m, s) = match d.shape {
            Shape::Sphere(r) => (1u32, [r; 3]),
            Shape::Box(h) => (0u32, h.map(|x| 2.0 * x)),
            Shape::Capsule { .. } => (2u32, [1.0; 3]), // mesh 2: a capsule of the body's size
            Shape::Hull(_) => (3u32, [1.0; 3]),        // the tests do not draw
        };
        f.write(id, mesh, m);
        f.write(id, scale, s);
        f.write(id, color, [0.8f32, 0.6, 0.4, 1.0]);
    }
    ids
}

/// A static ground box with its top at y = 0.
pub fn ground(f: &mut Fabric, half: f32) -> u32 {
    spawn(f, "static", &[BodyDef::new([0.0, -0.5, 0.0], Shape::Box([half, 0.5, half]))])[0]
}

pub fn pos(f: &Fabric, id: u32) -> [f32; 3] {
    f.read(id, f.field("Transform.pos").unwrap()).unwrap()
}

pub fn vel(f: &Fabric, id: u32) -> [f32; 3] {
    let s: [f32; 16] = f.read(id, f.field("Body.state").unwrap()).unwrap();
    [s[0], s[1], s[2]]
}
