#![allow(dead_code)]
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_game::Game;
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use std::path::{Path, PathBuf};

pub fn arena() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/arena")
}

pub fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-game").join(test)
}

/// Loads `dir`, builds its jobs (with the gameplay module's) into the test's own directory and
/// installs the game. The `emit` uniform starts at 0.
pub fn setup(test: &str, dir: &Path, threads: usize) -> (Runtime, Game) {
    let (c, mut game) = Game::load(dir).unwrap_or_else(|e| panic!("{e}"));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    game.prepare_fabric(&mut f).unwrap_or_else(|e| panic!("{e}"));
    // the module jobs the project needs (players, relations, and the pool release job with its
    // pools: spec 14 P3, P4), then the project's jobs
    let files = se_schema::load_project(dir).unwrap().job_files(&[]);
    let opts = BuildOptions { out_dir: out_dir(test), job_files: files, cpu_features: host_cpu_features() };
    let mut m = build_jobs_with(&f.schema(), &opts, game.prelude()).unwrap_or_else(|e| panic!("build_jobs:\n{e}"));
    game.prepare_jobs(&f, &mut m);
    let pipeline = se_schema::load_project(dir).unwrap().pipeline;
    let ex = Executor::load(m).unwrap();
    let solve = SolveOptions { phases: pipeline.phases, ..Default::default() };
    let mut rt = Runtime::new(f, ex, &solve, RuntimeConfig { threads, reserve: 0, pin: false }).unwrap_or_else(|e| panic!("{e:?}"));
    game.install(&mut rt).unwrap_or_else(|e| panic!("{e}"));
    set_emit(&mut rt, false);
    (rt, game)
}

pub fn set_emit(rt: &mut Runtime, on: bool) {
    let j = rt.executor().job_id("emit").unwrap();
    rt.executor_mut().set_uniform(j, "emit", on as u32).unwrap();
}

pub fn ids_of(f: &Fabric, pattern: &str) -> Vec<u32> {
    let p = f.schema().find_pattern(pattern).unwrap();
    (0..f.id_page_end() << se_fabric::PAGE_BITS).filter(|&id| f.pattern_of(id) == p).collect()
}

/// Live instances of `pattern` that are not inactive pool members.
pub fn active(f: &Fabric, pattern: &str) -> Vec<u32> {
    let inactive = f.schema().find_component("Inactive");
    ids_of(f, pattern).into_iter().filter(|&id| inactive.is_none_or(|c| !f.has(id, c))).collect()
}
