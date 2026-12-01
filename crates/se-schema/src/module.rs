//! Modules (spec 14 §3): a directory with a `module.ron` that brings schema, patterns, config
//! roles, Slang jobs, prelude libraries and phases. Found by name on a search path (D14.1):
//! the project's `modules/`, `engine.ron` `module_paths`, then the engine's own modules
//! (`crates/*/<name>/module.ron`). A name holding `/` or `\` or starting with `.` is a path
//! relative to the project.
use crate::config::Pipeline;
use crate::{Diagnostic, parse_file};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields, rename = "Module")]
pub struct ModuleCfg {
    pub name: String,
    /// Modules this one needs; pulled in transitively and merged first.
    #[serde(default)]
    pub requires: Vec<String>,
    /// Slang job files (CPU and GPU), relative to the module directory.
    #[serde(default)]
    pub jobs: Vec<String>,
    /// Slang library files every job of the project may import (spec 14 §5).
    #[serde(default)]
    pub prelude: Vec<String>,
    /// Slang kernel files (spec 15 §2): `[Kernel]` functions, built as their own library.
    #[serde(default)]
    pub kernels: Vec<String>,
    /// Switchable variants: `engine.ron` `options: ["<module>.<option>"]`.
    #[serde(default)]
    pub options: BTreeMap<String, ModuleOption>,
    /// The module's phases and where they go when the project pipeline does not list them.
    #[serde(default)]
    pub phases: Vec<PhaseCfg>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct ModuleOption {
    #[serde(default)]
    pub jobs: Vec<String>,
    /// Job files of the module this option replaces.
    #[serde(default)]
    pub replaces: Vec<String>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct PhaseCfg {
    pub name: String,
    pub place: Place,
    /// Runs this many times per frame unless the project pipeline says otherwise.
    #[serde(default)]
    pub repeat: Option<u32>,
    /// Runs on this clock unless the project pipeline says otherwise.
    #[serde(default)]
    pub clock: Option<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Place {
    First,
    Last,
    After(String),
    Before(String),
}

/// A resolved module.
#[derive(Debug, Clone)]
pub struct Module {
    pub dir: PathBuf,
    pub cfg: ModuleCfg,
    pub file: Option<PathBuf>,
}

impl Module {
    /// Job files with `options` applied (`<module>.<option>` names; others are ignored).
    pub fn job_files(&self, options: &[String]) -> Vec<PathBuf> {
        let mut jobs: Vec<String> = self.cfg.jobs.clone();
        for (name, o) in &self.cfg.options {
            if options.iter().any(|x| *x == format!("{}.{name}", self.cfg.name)) {
                jobs.retain(|j| !o.replaces.contains(j));
                jobs.extend(o.jobs.iter().cloned());
            }
        }
        jobs.iter().map(|j| self.dir.join(j)).collect()
    }
}

/// The engine's own module roots: every crate directory of this workspace.
pub fn engine_module_roots() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut v: Vec<PathBuf> = std::fs::read_dir(&crates)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Drops the `\\?\` verbatim prefix `canonicalize` adds on Windows (tools such as the Slang
/// compiler do not take it).
fn simplify(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if !s.starts_with("UNC") => PathBuf::from(s),
        _ => p,
    }
}

fn is_path(name: &str) -> bool {
    name.starts_with('.') || name.contains('/') || name.contains('\\')
}

/// Finds module `name` for project `dir`; `paths` are extra search roots relative to the project.
pub fn find_module(dir: &Path, paths: &[String], name: &str) -> Option<PathBuf> {
    if is_path(name) {
        let d = dir.join(name);
        return d.is_dir().then_some(d);
    }
    let roots = [dir.join("modules")].into_iter().chain(paths.iter().map(|p| dir.join(p))).chain(engine_module_roots());
    for r in roots {
        let d = r.join(name);
        if d.join("module.ron").is_file() {
            return Some(d);
        }
    }
    None
}

/// Resolves `names` and their requirements, dependencies first. A directory without a
/// `module.ron` (an old path-named module) is a module with only data.
pub fn resolve(dir: &Path, paths: &[String], names: &[String], file: Option<&Path>, errs: &mut Vec<Diagnostic>) -> Vec<Module> {
    let mut out: Vec<Module> = Vec::new();
    let mut visiting: Vec<PathBuf> = Vec::new();
    fn visit(
        dir: &Path,
        paths: &[String],
        name: &str,
        from: Option<&Path>,
        out: &mut Vec<Module>,
        visiting: &mut Vec<PathBuf>,
        errs: &mut Vec<Diagnostic>,
    ) {
        let Some(d) = find_module(dir, paths, name) else {
            errs.push(Diagnostic::new(from, format!("module \"{name}\": not found (project modules/, module_paths, engine modules)")));
            return;
        };
        let d = simplify(d.canonicalize().unwrap_or(d));
        if out.iter().any(|m| m.dir == d) {
            return;
        }
        if visiting.contains(&d) {
            errs.push(Diagnostic::new(from, format!("module \"{name}\": circular requirement")));
            return;
        }
        let mf = d.join("module.ron");
        let (cfg, file) = if mf.is_file() {
            match parse_file::<ModuleCfg>(&mf) {
                Ok(c) => (c, Some(mf)),
                Err(e) => {
                    errs.push(e);
                    return;
                }
            }
        } else {
            let n = d.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            (ModuleCfg { name: n, ..Default::default() }, None)
        };
        visiting.push(d.clone());
        for r in &cfg.requires {
            // requirements are names: the search path, never relative to the module
            visit(dir, paths, r, file.as_deref(), out, visiting, errs);
        }
        visiting.pop();
        if out.iter().any(|m| m.cfg.name == cfg.name) {
            errs.push(Diagnostic::new(file.as_deref(), format!("two modules named \"{}\"", cfg.name)));
            return;
        }
        out.push(Module { dir: d, cfg, file });
    }
    for n in names {
        visit(dir, paths, n, file, &mut out, &mut visiting, errs);
    }
    out
}

/// Inserts module phases the project pipeline does not list (D14.3) and fills in their repeat
/// counts and clocks. An empty project phase list stays empty (phases in order of first use).
pub fn place_phases(pipeline: &mut Pipeline, modules: &[Module], errs: &mut Vec<Diagnostic>) {
    for m in modules {
        for ph in &m.cfg.phases {
            if let Some(n) = ph.repeat {
                pipeline.repeat.entry(ph.name.clone()).or_insert(n);
            }
            if let Some(c) = &ph.clock {
                pipeline.phase_clocks.entry(ph.name.clone()).or_insert_with(|| c.clone());
            }
            if pipeline.phases.is_empty() || pipeline.phases.contains(&ph.name) {
                continue;
            }
            let at = match &ph.place {
                Place::First => Some(0),
                Place::Last => Some(pipeline.phases.len()),
                Place::After(a) => pipeline.phases.iter().position(|p| p == a).map(|i| i + 1),
                Place::Before(b) => pipeline.phases.iter().position(|p| p == b),
            };
            match at {
                Some(i) => pipeline.phases.insert(i, ph.name.clone()),
                None => errs.push(Diagnostic::new(
                    m.file.as_deref(),
                    format!("phase \"{}\": anchor {:?} is not in the pipeline", ph.name, ph.place),
                )),
            }
        }
    }
}
