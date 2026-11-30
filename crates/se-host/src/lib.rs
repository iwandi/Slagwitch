//! Slang-Eng host (spec 04): opens a project (RON config + Slang jobs) into a running
//! [`Runtime`] and hot-reloads it (spec 04 §6, spec 01 §8.3; milestone M5a).
//!
//! A reload is **transactional**: the new config is compiled, the migration planned, a new
//! fabric built (config changes only), the jobs rebuilt into a fresh output directory, loaded
//! and the plan solved, all next to the running state. Only when every step succeeded does
//! [`Runtime::swap`] replace the executor (and fabric). On any error the old state keeps
//! running and the error is returned.
//!
//! - **Kernel reload**: the compiled schema is unchanged (only Slang sources or the pipeline
//!   changed). The fabric stays; jobs are rebuilt and swapped, uniforms carried over.
//! - **Config reload**: the schema changed. `se_schema::plan_migration` diffs it by name and
//!   `Fabric::migrate` copies every instance (ids and generations kept) into a new fabric.
//!
//! [`Engine::poll_reload`] runs the build half (config compile + Slang build) on a background
//! thread and the swap half (migration plan against the current data, migration, kernel load,
//! swap) on the caller's thread once the build is ready (M5b).
//!
//! Load-time code: this crate allocates and spawns the Slang toolchain.
mod watch;

pub use watch::Watcher;

use se_exec::Executor;
use se_exec::plan::{Ambiguity, SolveOptions, WriteGranularity};
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_fabric::{MigrationStats, Schema};
use se_schema::Compiled;
use se_schema::{Project, report};
use se_slang::JobModule;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where a project lives and how it runs.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Project directory (`engine.ron`, `schema/`, `patterns/`, `pipeline.ron`).
    pub project: PathBuf,
    /// Slang job modules, compiled together.
    pub jobs: Vec<PathBuf>,
    /// Build directory; each build goes to `gen-<n>` (a loaded kernel DLL cannot be overwritten).
    pub out_dir: PathBuf,
    pub threads: usize,
    /// Quiet time after the last file change before `poll_reload` reloads.
    pub debounce: Duration,
    /// Config reloads migrate the running fabric in place (M5c, the default); `false` copies the
    /// world into a new fabric (M5a/M5b). Changed arena parameters always copy.
    pub in_place: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadKind {
    /// Schema unchanged: jobs rebuilt and swapped, fabric kept.
    Kernels,
    /// Schema changed: data migrated into a new fabric, jobs rebuilt.
    Config,
}

#[derive(Debug, Clone)]
pub struct ReloadReport {
    pub kind: ReloadKind,
    /// Build generation now running.
    pub generation: u32,
    /// What changed in the data (empty for kernel reloads).
    pub changes: Vec<String>,
    /// Config compile + Slang build (off the frame loop with `poll_reload`).
    pub build_ms: f64,
    /// Plan, migration, kernel load and swap (on the caller's thread).
    pub swap_ms: f64,
    /// Config reloads: blocks kept (in place) or copied whole, and instances converted.
    pub migration: Option<MigrationStats>,
}

/// Output of a build: everything a reload needs that does not depend on the running data.
struct Built {
    project: Project,
    compiled: Compiled,
    module: JobModule,
    generation: u32,
    build_ms: f64,
}

pub struct Engine {
    cfg: EngineConfig,
    rt: Runtime,
    generation: u32,
    /// Generation number of the next build (builds that were superseded keep theirs).
    next_build: u32,
    watcher: Watcher,
    pending: Option<JoinHandle<Result<Built, String>>>,
    restart: bool,
}

/// Same arena geometry (an in-place reload keeps the running arena).
fn same_arena(a: se_fabric::ArenaConfig, b: se_fabric::ArenaConfig) -> bool {
    let max = 1u64 << b.max_order;
    (a.min_order, a.max_order, a.reserve_bytes) == (b.min_order, b.max_order, b.reserve_bytes.next_multiple_of(max))
}

/// The solver options of a project's pipeline.
pub fn solve_options(p: &Project) -> SolveOptions {
    let pl = &p.pipeline;
    SolveOptions {
        phases: pl.phases.clone(),
        repeat: pl.repeat.iter().map(|(k, &v)| (k.clone(), v)).collect(),
        ambiguity: match pl.ambiguity {
            se_schema::config::Ambiguity::Error => Ambiguity::Error,
            se_schema::config::Ambiguity::Warn => Ambiguity::Warn,
            se_schema::config::Ambiguity::DeclarationOrder => Ambiguity::DeclarationOrder,
        },
        write_granularity: match pl.write_granularity {
            se_schema::config::WriteGranularity::Field => WriteGranularity::Field,
            se_schema::config::WriteGranularity::Component => WriteGranularity::Component,
        },
        clocks: pl.clocks.iter().map(|c| (c.name.clone(), c.parent.clone())).collect(),
        phase_clocks: pl.phase_clocks.iter().map(|(p, c)| (p.clone(), c.clone())).collect(),
    }
}

/// Loads and compiles the project and builds its jobs into `gen-<generation>`. Needs no
/// running state, so it can run on any thread.
fn build(cfg: &EngineConfig, generation: u32) -> Result<Built, String> {
    let t = Instant::now();
    let project = se_schema::load_project(&cfg.project).map_err(|e| report(&e))?;
    let compiled = se_schema::compile(&project).map_err(|e| report(&e))?;
    let schema = Schema::parse(&compiled.schema).map_err(|e| format!("schema: {e:?}"))?;
    let opts = BuildOptions {
        out_dir: cfg.out_dir.join(format!("gen-{generation}")),
        job_files: cfg.jobs.clone(),
        cpu_features: host_cpu_features(),
    };
    let module = build_jobs(&schema, &opts)?;
    Ok(Built { project, compiled, module, generation, build_ms: t.elapsed().as_secs_f64() * 1e3 })
}

impl Engine {
    /// Loads, compiles and builds the project; starts a runtime over an empty fabric.
    pub fn open(cfg: EngineConfig) -> Result<Engine, String> {
        let b = build(&cfg, 0)?;
        let fabric = Fabric::create(b.compiled.arena, &b.compiled.schema).map_err(|e| format!("fabric: {e:?}"))?;
        let exec = Executor::load(b.module).map_err(|e| e.to_string())?;
        let rt = Runtime::new(fabric, exec, &solve_options(&b.project), RuntimeConfig { threads: cfg.threads, reserve: 0, pin: false })
            .map_err(|e| {
                e.join(
                    "
",
                )
            })?;
        let mut watcher = Watcher::new(std::iter::once(cfg.project.clone()).chain(cfg.jobs.iter().cloned()).collect(), cfg.debounce);
        watcher.poll(); // baseline
        Ok(Engine { cfg, rt, generation: 0, next_build: 1, watcher, pending: None, restart: false })
    }

    pub fn runtime(&self) -> &Runtime {
        &self.rt
    }
    pub fn runtime_mut(&mut self) -> &mut Runtime {
        &mut self.rt
    }
    /// Build generation now running.
    pub fn generation(&self) -> u32 {
        self.generation
    }
    /// A background build is running (`poll_reload`).
    pub fn is_building(&self) -> bool {
        self.pending.is_some()
    }

    fn take_generation(&mut self) -> u32 {
        self.next_build += 1;
        self.next_build - 1
    }

    /// Second half of a reload, against the running state: plan the migration, migrate (config
    /// changes), load the kernels, swap. Transactional.
    fn finish(&mut self, b: Built) -> Result<ReloadReport, String> {
        let t = Instant::now();
        let migration = se_schema::plan_migration(self.rt.fabric(), &b.project, &b.compiled.schema).map_err(|e| report(&e))?;
        // kernels loaded and the plan solved before any data moves: a failure here changes nothing
        let exec = Executor::load(b.module).map_err(|e| e.to_string())?;
        let prepared = self.rt.prepare_swap(exec, &solve_options(&b.project)).map_err(|e| e.join("\n"))?;
        let stats = if migration.identical {
            self.rt.commit_swap(prepared, false);
            None
        } else if self.cfg.in_place && same_arena(self.rt.fabric().arena_config(), b.compiled.arena) {
            // in place (M5c): only changed components are rebuilt; on error the fabric is as before
            let st = self.rt.fabric_mut().reload_in_place(&b.compiled.schema, &migration.plan).map_err(|e| format!("reload: {e:?}"))?;
            self.rt.commit_swap(prepared, true);
            Some(st)
        } else {
            // copying (M5a/M5b): new arena parameters, or in-place reload switched off
            let (f, st) = self
                .rt
                .fabric()
                .migrate_stats(b.compiled.arena, &b.compiled.schema, &migration.plan)
                .map_err(|e| format!("migration: {e:?}"))?;
            *self.rt.fabric_mut() = f;
            self.rt.commit_swap(prepared, true);
            Some(st)
        };
        // older generations' DLLs are unloaded now; their build dirs can go
        for g in self.generation.saturating_sub(1)..b.generation.saturating_sub(1) {
            let _ = std::fs::remove_dir_all(self.cfg.out_dir.join(format!("gen-{g}")));
        }
        self.generation = b.generation;
        Ok(ReloadReport {
            kind: if migration.identical { ReloadKind::Kernels } else { ReloadKind::Config },
            generation: b.generation,
            changes: migration.changes,
            build_ms: b.build_ms,
            swap_ms: t.elapsed().as_secs_f64() * 1e3,
            migration: stats,
        })
    }

    /// Reloads config and jobs now, on this thread (see the crate docs). On error the running
    /// state is kept.
    pub fn reload(&mut self) -> Result<ReloadReport, String> {
        let g = self.take_generation();
        let b = build(&self.cfg, g)?;
        self.finish(b)
    }

    fn start_build(&mut self) {
        let (cfg, g) = (self.cfg.clone(), self.take_generation());
        self.pending = Some(std::thread::spawn(move || build(&cfg, g)));
    }

    /// Non-blocking hot reload; call once per frame. When watched files changed and stayed
    /// quiet for the debounce time, a build starts on a background thread while frames keep
    /// running. When it is done, the next call plans the migration against the current data
    /// and swaps (`Some(result)`). A change during a build discards that build and starts again.
    pub fn poll_reload(&mut self) -> Option<Result<ReloadReport, String>> {
        if self.watcher.poll() {
            if self.pending.is_some() {
                self.restart = true;
            } else {
                self.start_build();
            }
        }
        if !self.pending.as_ref().is_some_and(|h| h.is_finished()) {
            return None;
        }
        let res = self.pending.take().unwrap().join().unwrap_or_else(|_| Err("build thread panicked".into()));
        if std::mem::take(&mut self.restart) {
            self.start_build(); // superseded by a newer edit
            return None;
        }
        Some(res.and_then(|b| self.finish(b)))
    }
}
