//! Shared by the nav tests: the test project's fabric and kernel library (spec 15 C1).
#![allow(dead_code)]
use se_fabric::Fabric;
use se_schema::nav::MapCfg;
use se_slang::kernel::{KernelLib, KernelOptions, build_kernels};
use std::path::{Path, PathBuf};

pub fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/nav")
}

pub fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-nav").join(test)
}

/// The test project, a fresh fabric and the nav module's kernels.
pub fn setup(test: &str) -> (se_schema::Project, Fabric, KernelLib) {
    let project = se_schema::load_project(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let c = se_schema::compile(&project).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = KernelOptions {
        out_dir: out_dir(test).join("kernels"),
        files: project.kernel_files(),
        cpu_features: se_slang::host_cpu_features(),
    };
    let k = build_kernels(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    (project, f, k)
}

pub fn map(rows: &[&str]) -> MapCfg {
    MapCfg { cell: 1.0, rows: rows.iter().map(|s| s.to_string()).collect(), legend: Default::default(), tuning: Default::default() }
}

/// The polygon at world point `p` (x, z) by the mesh's cell table (test oracle).
pub fn locate(n: &se_nav::NavMesh, p: [f32; 2]) -> Option<u32> {
    let m = &n.header;
    let x = ((p[0] - m.origin[0]) / m.cell).floor();
    let r = ((p[1] - m.origin[1]) / m.cell).floor();
    if x < 0.0 || r < 0.0 || x >= m.w as f32 || r >= m.h as f32 {
        return None;
    }
    let c = n.cells[r as usize * m.w as usize + x as usize];
    (c != se_nav::NONE).then_some(c)
}

pub fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}
