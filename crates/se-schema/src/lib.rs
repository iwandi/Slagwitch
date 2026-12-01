//! Slang-Eng config loading and schema compilation (spec 04 §3, 05).
//!
//! `load_project(dir)` reads the RON file set (`engine.ron`, `schema/*.ron`, `patterns/*.ron`),
//! merges it and reports every problem with file and position. `compile(&project)` validates it
//! against what the fabric supports and produces the binary schema (`se_fabric::Schema` format)
//! and the arena configuration. Load time only: this crate allocates freely.
pub mod config;
pub mod gameplay;
mod migrate;
pub mod module;
pub mod nav;
pub mod ui;
pub use migrate::{Migration, plan_migration};

use config::*;
use se_fabric::{ArenaConfig, ChannelSpec, DomainSpec, FieldSpec, PatternSpec, Scalar, SchemaBuilder};
use serde::de::DeserializeOwned;
use std::fmt;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub col: Option<usize>,
    pub message: String,
}

impl Diagnostic {
    pub fn new(file: Option<&Path>, message: impl Into<String>) -> Diagnostic {
        Diagnostic { file: file.map(Path::to_path_buf), line: None, col: None, message: message.into() }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.file, self.line, self.col) {
            (Some(p), Some(l), Some(c)) => write!(f, "{}:{l}:{c}: {}", p.display(), self.message),
            (Some(p), _, _) => write!(f, "{}: {}", p.display(), self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

/// Formats a list of diagnostics, one per line.
pub fn report(d: &[Diagnostic]) -> String {
    d.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("\n")
}

fn ron_options() -> ron::Options {
    use ron::extensions::Extensions;
    ron::Options::default().with_default_extension(Extensions::IMPLICIT_SOME | Extensions::UNWRAP_NEWTYPES)
}

/// Parses one RON file as `T` (its top-level type name must match, e.g. `Schema(...)`).
pub fn parse_str<T: DeserializeOwned>(file: Option<&Path>, text: &str) -> Result<T, Diagnostic> {
    ron_options().from_str::<T>(text).map_err(|e| Diagnostic {
        file: file.map(Path::to_path_buf),
        line: Some(e.span.start.line),
        col: Some(e.span.start.col),
        message: e.code.to_string(),
    })
}

fn parse_file<T: DeserializeOwned>(path: &Path) -> Result<T, Diagnostic> {
    let text = std::fs::read_to_string(path).map_err(|e| Diagnostic::new(Some(path), format!("cannot read: {e}")))?;
    parse_str(Some(path), &text)
}

// ---------------------------------------------------------------------------------------------
// Project: the merged file set
// ---------------------------------------------------------------------------------------------
/// A named definition plus the file it came from.
#[derive(Debug, Clone)]
pub struct Def<T> {
    pub name: String,
    pub def: T,
    pub file: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct Project {
    pub engine: Engine,
    pub engine_file: Option<PathBuf>,
    pub components: Vec<Def<ComponentCfg>>,
    pub commands: Vec<Def<CommandCfg>>,
    pub spatial: Vec<Def<SpatialCfg>>,
    /// Asset types (A0).
    pub assets: Vec<Def<AssetCfg>>,
    /// Animation channels by field path (A1).
    pub channels: Vec<Def<ChannelCfg>>,
    /// The channels' generated types were added (`expand_animation`).
    pub animation_expanded: bool,
    pub patterns: Vec<Def<PatternCfg>>,
    pub pipeline: Pipeline,
    pub pipeline_file: Option<PathBuf>,
    /// Module directories from `engine.ron` (`modules`) and their requirements, dependencies first.
    pub module_dirs: Vec<PathBuf>,
    /// The resolved modules (spec 14 §3), in `module_dirs` order.
    pub modules: Vec<module::Module>,
    /// The project directory.
    pub dir: PathBuf,
    /// Gameplay config (spec 10): tuning groups, templates, startup spawns, input, relations.
    pub tuning: Vec<Def<gameplay::TuningGroupCfg>>,
    pub templates: Vec<Def<gameplay::TemplateCfg>>,
    pub startup: Vec<(Option<PathBuf>, gameplay::Startup)>,
    pub input: Option<(gameplay::Input, Option<PathBuf>)>,
    pub relations: Vec<Def<gameplay::RelationCfg>>,
    /// The gameplay types were added (`expand_gameplay`).
    pub gameplay_expanded: bool,
    /// Geometry and UI config (spec 11): generated meshes, fonts, icon sets, screens, strings.
    pub meshes: Vec<Def<ui::MeshGen>>,
    pub fonts: Vec<Def<ui::FontCfg>>,
    pub icons: Vec<Def<ui::IconSetCfg>>,
    pub screens: Vec<Def<ui::Widget>>,
    pub strings: Vec<Def<String>>,
    /// Navigation maps (spec 13 §2).
    pub maps: Vec<Def<nav::MapCfg>>,
}

fn slang_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "slang")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Field names and types equal, in order (defaults may differ).
fn same_fields(a: &ComponentCfg, b: &ComponentCfg) -> bool {
    a.fields.len() == b.fields.len() && a.fields.iter().zip(&b.fields).all(|(x, y)| x.name == y.name && x.ty == y.ty)
}

fn ron_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "ron")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn merge<T>(
    into: &mut Vec<Def<T>>,
    kind: &str,
    items: impl IntoIterator<Item = (String, T)>,
    file: Option<&Path>,
    errs: &mut Vec<Diagnostic>,
) {
    for (name, def) in items {
        if let Some(prev) = into.iter().find(|d| d.name == name) {
            let where_ = prev.file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "<string>".into());
            errs.push(Diagnostic::new(file, format!("duplicate {kind} \"{name}\" (also defined in {where_})")));
            continue;
        }
        into.push(Def { name, def, file: file.map(Path::to_path_buf) });
    }
}

impl Project {
    pub fn add_schema(&mut self, s: Schema, file: Option<&Path>, errs: &mut Vec<Diagnostic>) {
        // a re-declared component with the same fields refines it (D14.5): its attributes win
        let mut fresh = Vec::new();
        for (name, def) in s.components {
            match self.components.iter_mut().find(|d| d.name == name) {
                Some(prev) if same_fields(&prev.def, &def) => {
                    prev.def = def;
                    prev.file = file.map(Path::to_path_buf);
                }
                _ => fresh.push((name, def)),
            }
        }
        merge(&mut self.components, "component", fresh, file, errs);
        merge(&mut self.commands, "command", s.commands, file, errs);
        merge(&mut self.spatial, "spatial domain", s.spatial, file, errs);
        merge(&mut self.assets, "asset type", s.assets, file, errs);
        merge(&mut self.channels, "animation channel", s.animation, file, errs);
        merge(&mut self.relations, "relation", s.relations, file, errs);
    }
    /// Adds the types every animation channel `C.f` generates (spec 09 §4.1), so patterns can
    /// name them: the contribution command `Anim_C_f`, the clip key asset `AnimKey_C_f`, the
    /// components `Animator_C_f` and `Track_C_f`, and (with events) the command `AnimEvent`.
    /// Idempotent; `load_project` calls it.
    pub fn expand_animation(&mut self, errs: &mut Vec<Diagnostic>) {
        if self.animation_expanded {
            return;
        }
        self.animation_expanded = true;
        let f = |name: &str, ty: FieldType, default: Option<f64>| FieldCfg {
            name: name.into(),
            ty,
            default: default.map(DefaultValue::Num),
            migrate: None,
        };
        let taken = |p: &Project, n: &str| {
            p.components.iter().any(|d| d.name == n) || p.commands.iter().any(|d| d.name == n) || p.assets.iter().any(|d| d.name == n)
        };
        let mut events = None;
        for ch in self.channels.clone() {
            let file = ch.file.as_deref();
            let Some((cn, fname)) = ch.name.rsplit_once('.') else {
                errs.push(Diagnostic::new(file, format!("animation channel \"{}\" must be \"Component.field\"", ch.name)));
                continue;
            };
            let Some(ty) = self
                .components
                .iter()
                .find(|c| c.name == cn)
                .and_then(|c| c.def.fields.iter().find(|x| x.name == fname))
                .map(|x| x.ty.clone())
            else {
                errs.push(Diagnostic::new(file, format!("animation channel \"{}\": no such component field", ch.name)));
                continue;
            };
            use FieldType::*;
            let ok = match ch.def.interp {
                Interp::Linear | Interp::Cubic => matches!(ty, F32 | F32x2 | F32x3 | F32x4 | F32x3x3 | F32x4x4),
                Interp::Rotation => ty == F32x4,
                Interp::Step => true,
            };
            if !ok {
                errs.push(Diagnostic::new(
                    file,
                    format!(
                        "animation channel \"{}\": interp {:?} does not apply to {ty:?} (Linear, Cubic: F32 scalars, vectors, matrices; Rotation: F32x4; Step: any)",
                        ch.name, ch.def.interp
                    ),
                ));
                continue;
            }
            if ch.def.events {
                events = Some(ch.file.clone());
            }
            let n = format!("{cn}_{fname}");
            let names = [format!("Anim_{n}"), format!("AnimKey_{n}"), format!("Animator_{n}"), format!("Track_{n}")];
            if let Some(x) = names.iter().find(|x| taken(self, x)) {
                errs.push(Diagnostic::new(file, format!("animation channel \"{}\": its generated type {x} is already defined", ch.name)));
                continue;
            }
            let player = || {
                vec![
                    f("clip", U32, Some(u32::MAX as f64)), // none (ANIM_NONE) until assigned
                    f("time", F32, None),
                    f("speed", F32, Some(1.0)),
                    f("weight", F32, Some(1.0)),
                    f("clock", U32, Some(1.0)), // CLOCK_GAME
                    f("wrap", U32, None),       // 0 loop, 1 clamp, 2 ping-pong
                ]
            };
            let def = |fields: Vec<FieldCfg>| ComponentCfg { fields, aliases: Vec::new(), split: Split::Component, gpu: Gpu::None };
            let command = CommandCfg {
                fields: vec![
                    f("target", InstanceRef, None),
                    f("value", ty.clone(), None),
                    f("weight", F32, Some(1.0)),
                    f("layer", U32, None),
                    f("mode", U32, None),
                ],
                key: Some("target".into()),
                lifetime: 1,
            };
            self.commands.push(Def { name: names[0].clone(), def: command, file: ch.file.clone() });
            let keys = AssetCfg { fields: vec![f("t", F32, None), f("v", ty, None), f("event", U32, None)] };
            self.assets.push(Def { name: names[1].clone(), def: keys, file: ch.file.clone() });
            // crossfade: `next` clip (none: u32::MAX), its time, the fade length and progress
            let mut animator = player();
            animator.extend([
                f("next", U32, Some(u32::MAX as f64)),
                f("next_time", F32, None),
                f("fade", F32, None),
                f("fade_t", F32, None),
            ]);
            self.components.push(Def { name: names[2].clone(), def: def(animator), file: ch.file.clone() });
            let mut track = vec![f("target", InstanceRef, None)];
            track.extend(player());
            track.extend([f("layer", U32, None), f("mode", U32, None)]);
            self.components.push(Def { name: names[3].clone(), def: def(track), file: ch.file.clone() });
        }
        if let Some(file) = events {
            if taken(self, "AnimEvent") {
                errs.push(Diagnostic::new(file.as_deref(), "animation events: the type AnimEvent is already defined"));
            } else {
                let def = CommandCfg {
                    fields: vec![
                        f("target", FieldType::InstanceRef, None),
                        f("event", FieldType::U32, None),
                        f("channel", FieldType::U32, None),
                        f("time", FieldType::F32, None),
                    ],
                    key: Some("target".into()),
                    lifetime: 1,
                };
                self.commands.push(Def { name: "AnimEvent".into(), def, file });
            }
        }
    }
    /// The Slang job files the project builds (spec 14 §3): every module's (with `options` and
    /// `engine.ron` options applied), then the project's `jobs/*.slang`.
    pub fn job_files(&self, options: &[String]) -> Vec<PathBuf> {
        let mut opts: Vec<String> = self.engine.options.iter().chain(options).cloned().collect();
        // the gameplay module's input jobs need the project's input actions
        if self.input.is_some() {
            opts.push("gameplay.input".into());
        }
        // and the pool release job the pooled patterns (it adds their Inactive tag)
        if self.patterns.iter().any(|p| p.def.pool.is_some()) {
            opts.push("gameplay.pools".into());
        }
        let mut v: Vec<PathBuf> = self.modules.iter().flat_map(|m| m.job_files(&opts)).collect();
        v.extend(slang_files(&self.dir.join("jobs")));
        v
    }
    /// The Slang kernel files (spec 15 §2): every module's `kernels`, then the project's
    /// `kernels/*.slang`.
    pub fn kernel_files(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.modules.iter().flat_map(|m| m.cfg.kernels.iter().map(|f| m.dir.join(f))).collect();
        v.extend(slang_files(&self.dir.join("kernels")));
        v
    }
    /// Directories holding the modules' prelude libraries (import search paths).
    pub fn prelude_files(&self) -> Vec<PathBuf> {
        self.modules.iter().flat_map(|m| m.cfg.prelude.iter().map(|f| m.dir.join(f))).collect()
    }
    /// Whether module `name` is part of the project.
    pub fn has_module(&self, name: &str) -> bool {
        self.modules.iter().any(|m| m.cfg.name == name)
    }
    /// Adds per spatial domain `d` the component `SpatialCell_<d>` (the instance's row-major cell
    /// index, U64) to the domain's patterns: the generated cell job writes it in Slang, the index
    /// build reads it (spec 14 S4). Idempotent.
    pub fn expand_spatial(&mut self) {
        for d in self.spatial.clone() {
            let name = format!("SpatialCell_{}", d.name);
            if self.components.iter().any(|c| c.name == name) {
                continue;
            }
            let field = FieldCfg { name: "cell".into(), ty: FieldType::U64, default: None, migrate: None };
            let def = ComponentCfg { fields: vec![field], aliases: Vec::new(), split: Split::Component, gpu: Gpu::None };
            self.components.push(Def { name: name.clone(), def, file: d.file.clone() });
            for p in &mut self.patterns {
                if matches!(&p.def.default, Storage::Spatial { domain, .. } if *domain == d.name) && !p.def.components.contains(&name) {
                    p.def.components.push(name.clone());
                }
            }
        }
    }
    pub fn add_patterns(&mut self, p: Patterns, file: Option<&Path>, errs: &mut Vec<Diagnostic>) {
        merge(&mut self.patterns, "pattern", p.0, file, errs);
    }
}

/// Loads a project directory (spec 05 §2): `engine.ron` and `pipeline.ron` (optional),
/// `schema/*.ron`, `patterns/*.ron`. Files are merged in name order; all problems are reported together.
pub fn load_project(dir: &Path) -> Result<Project, Vec<Diagnostic>> {
    let mut errs = Vec::new();
    let mut p = Project::default();
    let engine = dir.join("engine.ron");
    if engine.exists() {
        match parse_file::<Engine>(&engine) {
            Ok(e) => {
                p.engine = e;
                p.engine_file = Some(engine);
            }
            Err(e) => errs.push(e),
        }
    }
    let pipeline = dir.join("pipeline.ron");
    if pipeline.exists() {
        match parse_file::<Pipeline>(&pipeline) {
            Ok(x) => {
                p.pipeline = x;
                p.pipeline_file = Some(pipeline);
            }
            Err(e) => errs.push(e),
        }
    }
    p.dir = dir.to_path_buf();
    p.modules = module::resolve(dir, &p.engine.module_paths, &p.engine.modules, p.engine_file.as_deref(), &mut errs);
    p.module_dirs = p.modules.iter().map(|m| m.dir.clone()).collect();
    module::place_phases(&mut p.pipeline, &p.modules, &mut errs);
    let roots: Vec<PathBuf> = p.module_dirs.iter().cloned().chain([dir.to_path_buf()]).collect();
    for root in &roots {
        for f in ron_files(&root.join("schema")) {
            match parse_file::<Schema>(&f) {
                Ok(s) => p.add_schema(s, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("patterns")) {
            match parse_file::<Patterns>(&f) {
                Ok(x) => p.add_patterns(x, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        // gameplay roles (spec 10)
        for f in ron_files(&root.join("tuning")) {
            match parse_file::<gameplay::TuningFile>(&f) {
                Ok(x) => merge(&mut p.tuning, "tuning group", x.0, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("templates")) {
            match parse_file::<gameplay::TemplatesFile>(&f) {
                Ok(x) => merge(&mut p.templates, "template", x.0, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("startup")) {
            match parse_file::<gameplay::Startup>(&f) {
                Ok(x) => p.startup.push((Some(f.clone()), x)),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("input")) {
            match parse_file::<gameplay::Input>(&f) {
                Ok(x) => match &mut p.input {
                    None => p.input = Some((x, Some(f.clone()))),
                    Some((into, _)) => {
                        for (k, v) in x.actions {
                            if into.actions.insert(k.clone(), v).is_some() {
                                errs.push(Diagnostic::new(Some(&f), format!("duplicate input action \"{k}\"")));
                            }
                        }
                        into.schemes.extend(x.schemes);
                        if into.players.is_none() {
                            into.players = x.players;
                        }
                    }
                },
                Err(e) => errs.push(e),
            }
        }
    }
    // geometry and UI roles (spec 11), project files after the modules'
    for root in &roots {
        for f in ron_files(&root.join("meshes")) {
            match parse_file::<ui::MeshesFile>(&f) {
                Ok(x) => merge(&mut p.meshes, "mesh", x.0, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("fonts")) {
            match parse_file::<ui::FontsFile>(&f) {
                Ok(x) => {
                    // font files are relative to the directory holding the fonts/ folder
                    let items = x.0.into_iter().map(|(k, mut v)| {
                        if !v.file.starts_with("engine:") {
                            v.file = root.join(&v.file).to_string_lossy().into_owned();
                        }
                        (k, v)
                    });
                    merge(&mut p.fonts, "font", items, Some(&f), &mut errs)
                }
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("maps")) {
            match parse_file::<nav::MapsFile>(&f) {
                Ok(x) => merge(&mut p.maps, "map", x.0, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("icons")) {
            match parse_file::<ui::IconsFile>(&f) {
                Ok(x) => merge(&mut p.icons, "icon set", x.0, Some(&f), &mut errs),
                Err(e) => errs.push(e),
            }
        }
        for f in ron_files(&root.join("ui")) {
            match parse_file::<ui::UiFile>(&f) {
                Ok(x) => {
                    merge(&mut p.screens, "screen", x.screens, Some(&f), &mut errs);
                    merge(&mut p.strings, "string", x.strings, Some(&f), &mut errs);
                }
                Err(e) => errs.push(e),
            }
        }
    }
    p.expand_animation(&mut errs);
    p.expand_gameplay(&mut errs);
    p.expand_spatial();
    if errs.is_empty() { Ok(p) } else { Err(errs) }
}

// ---------------------------------------------------------------------------------------------
// Compilation
// ---------------------------------------------------------------------------------------------
pub struct Compiled {
    /// Binary schema for `se_fabric::Fabric::create`.
    pub schema: Vec<u8>,
    pub arena: ArenaConfig,
    /// Accepted but not yet effective in this milestone.
    pub warnings: Vec<Diagnostic>,
}

/// (scalar, lanes) of a field type. Matrices and arrays flatten to lanes (max 16).
pub fn field_layout(t: &FieldType) -> Result<(Scalar, u8), String> {
    use FieldType::*;
    Ok(match t {
        U8 => (Scalar::U8, 1),
        U16 => (Scalar::U16, 1),
        U32 => (Scalar::U32, 1),
        U64 => (Scalar::U64, 1),
        I8 => (Scalar::I8, 1),
        I16 => (Scalar::I16, 1),
        I32 => (Scalar::I32, 1),
        I64 => (Scalar::I64, 1),
        F16 => (Scalar::F16, 1),
        F32 => (Scalar::F32, 1),
        F64 => (Scalar::F64, 1),
        Bool32 => (Scalar::Bool32, 1),
        F32x2 => (Scalar::F32, 2),
        F32x3 => (Scalar::F32, 3),
        F32x4 => (Scalar::F32, 4),
        F64x2 => (Scalar::F64, 2),
        F64x3 => (Scalar::F64, 3),
        F64x4 => (Scalar::F64, 4),
        I32x2 => (Scalar::I32, 2),
        I32x3 => (Scalar::I32, 3),
        I32x4 => (Scalar::I32, 4),
        U32x2 => (Scalar::U32, 2),
        U32x3 => (Scalar::U32, 3),
        U32x4 => (Scalar::U32, 4),
        F32x3x3 => (Scalar::F32, 9),
        F32x4x4 => (Scalar::F32, 16),
        InstanceRef => (Scalar::U64, 1),
        Array(inner, n) => {
            let (s, l) = field_layout(inner)?;
            let lanes = l as u32 * n;
            if *n == 0 || lanes > 16 {
                return Err(format!("array of {n} x {l} lanes is outside 1..=16 lanes"));
            }
            (s, lanes as u8)
        }
    })
}

fn f32_to_f16(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xFF) as i32;
    let man = x & 0x7F_FFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1F {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (man | 0x80_0000) >> (1 - e);
        let round = (m >> 12) & 1;
        return sign | ((m >> 13) + round) as u16;
    }
    let half = sign | ((e as u16) << 10) | (man >> 13) as u16;
    // round to nearest even on the dropped 13 bits
    let rem = man & 0x1FFF;
    if rem > 0x1000 || (rem == 0x1000 && half & 1 == 1) { half + 1 } else { half }
}

/// Encodes a default value as little-endian bytes of `lanes` x `scalar`.
pub fn encode_default(scalar: Scalar, lanes: u8, v: &DefaultValue) -> Result<Vec<u8>, String> {
    let values: Vec<f64> = match v {
        DefaultValue::Num(n) => vec![*n],
        DefaultValue::List(l) => l.clone(),
        DefaultValue::Bool(b) => {
            if scalar != Scalar::Bool32 {
                return Err("bool default on a non-Bool32 field".into());
            }
            vec![if *b { 1.0 } else { 0.0 }]
        }
    };
    if values.len() != lanes as usize {
        return Err(format!("default has {} value(s), field has {lanes} lane(s)", values.len()));
    }
    let int = |x: f64, lo: f64, hi: f64| -> Result<i128, String> {
        if x.fract() != 0.0 || x < lo || x > hi { Err(format!("{x} is not a valid {scalar:?}")) } else { Ok(x as i128) }
    };
    let mut out = Vec::new();
    for x in values {
        match scalar {
            Scalar::U8 => out.push(int(x, 0.0, u8::MAX as f64)? as u8),
            Scalar::I8 => out.push(int(x, i8::MIN as f64, i8::MAX as f64)? as i8 as u8),
            Scalar::U16 => out.extend((int(x, 0.0, u16::MAX as f64)? as u16).to_le_bytes()),
            Scalar::I16 => out.extend((int(x, i16::MIN as f64, i16::MAX as f64)? as i16).to_le_bytes()),
            Scalar::U32 => out.extend((int(x, 0.0, u32::MAX as f64)? as u32).to_le_bytes()),
            Scalar::I32 => out.extend((int(x, i32::MIN as f64, i32::MAX as f64)? as i32).to_le_bytes()),
            Scalar::U64 => out.extend((int(x, 0.0, u64::MAX as f64)? as u64).to_le_bytes()),
            Scalar::I64 => out.extend((int(x, i64::MIN as f64, i64::MAX as f64)? as i64).to_le_bytes()),
            Scalar::Bool32 => out.extend((if x != 0.0 { 1u32 } else { 0 }).to_le_bytes()),
            Scalar::F16 => out.extend(f32_to_f16(x as f32).to_le_bytes()),
            Scalar::F32 => out.extend((x as f32).to_le_bytes()),
            Scalar::F64 => out.extend(x.to_le_bytes()),
        }
    }
    Ok(out)
}

fn field_specs(owner: &str, fields: &[FieldCfg], file: Option<&Path>, errs: &mut Vec<Diagnostic>) -> Vec<FieldSpec> {
    let mut out = Vec::new();
    for f in fields {
        match field_layout(&f.ty) {
            Ok((s, l)) => {
                let mut spec = FieldSpec::new(&f.name, s, l);
                if f.default.is_none() && matches!(f.ty, FieldType::InstanceRef) {
                    // unset references are null, not instance 0 (spec 01 §4.1)
                    spec = spec.default_bytes(&u64::MAX.to_le_bytes());
                }
                if let Some(d) = &f.default {
                    match encode_default(s, l, d) {
                        Ok(b) => spec = spec.default_bytes(&b),
                        Err(e) => errs.push(Diagnostic::new(file, format!("{owner}.{}: {e}", f.name))),
                    }
                }
                out.push(spec);
            }
            Err(e) => errs.push(Diagnostic::new(file, format!("{owner}.{}: {e}", f.name))),
        }
    }
    out
}

/// Validates the project against what this milestone supports and builds the binary schema.
pub fn compile(p: &Project) -> Result<Compiled, Vec<Diagnostic>> {
    if !p.animation_expanded && !p.channels.is_empty() {
        let mut q = p.clone();
        let mut errs = Vec::new();
        q.expand_animation(&mut errs);
        if !errs.is_empty() {
            return Err(errs);
        }
        return compile(&q);
    }
    let mut errs = Vec::new();
    let mut warns = Vec::new();
    let ef = p.engine_file.as_deref();
    let fc = &p.engine.fabric;

    // ---- engine --------------------------------------------------------------------------------
    if fc.id_page_bits != se_fabric::PAGE_BITS as u8 {
        errs.push(Diagnostic::new(
            ef,
            format!("fabric.id_page_bits = {} is not supported (fixed at {} in M1)", fc.id_page_bits, se_fabric::PAGE_BITS),
        ));
    }
    if fc.decommit != Decommit::Lazy {
        warns.push(Diagnostic::new(ef, format!("fabric.decommit = {:?} is not implemented yet; memory is never decommitted", fc.decommit)));
    }
    if fc.large_pages {
        warns.push(Diagnostic::new(ef, "fabric.large_pages is not implemented yet"));
    }
    let pf = p.pipeline_file.as_deref();
    if p.pipeline.dependency_granularity == DependencyGranularity::Block {
        warns.push(Diagnostic::new(pf, "dependency_granularity: Block is not implemented yet (Job used)"));
    }
    let mut seen = Vec::new();
    for ph in &p.pipeline.phases {
        if seen.contains(&ph) {
            errs.push(Diagnostic::new(pf, format!("phase \"{ph}\" listed twice")));
        }
        seen.push(ph);
    }
    for (ph, &n) in &p.pipeline.repeat {
        if !p.pipeline.phases.contains(ph) {
            errs.push(Diagnostic::new(pf, format!("repeat names unknown phase \"{ph}\" (repeated phases must be listed in phases)")));
        } else if n == 0 {
            errs.push(Diagnostic::new(pf, format!("repeat: phase \"{ph}\" must run at least once")));
        }
    }
    for ph in &p.pipeline.sync.force_after {
        if !p.pipeline.phases.contains(ph) {
            errs.push(Diagnostic::new(pf, format!("sync.force_after names unknown phase \"{ph}\"")));
        }
    }
    let arena = ArenaConfig { reserve_bytes: fc.arena_reserve.0, min_order: fc.min_order, max_order: fc.max_order };

    // ---- components --------------------------------------------------------------------------------
    let mut b = SchemaBuilder::new();
    for c in &p.components {
        let file = c.file.as_deref();
        if c.name.starts_with("core.") {
            errs.push(Diagnostic::new(file, format!("component \"{}\": the \"core.\" prefix is reserved", c.name)));
            continue;
        }
        if c.def.split == Split::Field {
            warns.push(Diagnostic::new(
                file,
                format!("component \"{}\": split: Field is not implemented yet (stored per component)", c.name),
            ));
        }
        // gpu: Mirror is read by se-render (M8a: the mirror keeps the render components current);
        // gpu: Gpu documents a component GPU jobs write: the glue derives the residency from the
        // [GpuJob] declarations (spec 12 §2), the CPU keeps its (unused) storage for the structure
        let specs = field_specs(&c.name, &c.def.fields, file, &mut errs);
        b = b.component(&c.name, specs);
    }

    // ---- commands + spatial: validated, not yet used ----------------------------------------------------
    for e in &p.commands {
        let file = e.file.as_deref();
        if p.components.iter().any(|c| c.name == e.name) {
            errs.push(Diagnostic::new(file, format!("command \"{}\" has the name of a component", e.name)));
            continue;
        }
        if let Some(k) = &e.def.key {
            match e.def.fields.iter().find(|f| &f.name == k) {
                None => errs.push(Diagnostic::new(file, format!("command \"{}\": key \"{k}\" is not one of its fields", e.name))),
                Some(f) if !matches!(f.ty, FieldType::InstanceRef) => {
                    errs.push(Diagnostic::new(file, format!("command \"{}\": key \"{k}\" must be an InstanceRef field", e.name)))
                }
                _ => {}
            }
        }
        if e.def.lifetime != 1 {
            warns.push(Diagnostic::new(
                file,
                format!("command \"{}\": lifetime {} is not implemented yet (commands live one frame)", e.name, e.def.lifetime),
            ));
        }
        let specs = field_specs(&e.name, &e.def.fields, file, &mut errs);
        b = b.command(&e.name, specs, e.def.key.as_deref());
    }
    // ---- asset types (A0) and animation channels (A1) ------------------------------------------
    for a in &p.assets {
        let file = a.file.as_deref();
        if p.components.iter().any(|c| c.name == a.name) || p.commands.iter().any(|c| c.name == a.name) {
            errs.push(Diagnostic::new(file, format!("asset type \"{}\" has the name of a component or command", a.name)));
            continue;
        }
        if a.def.fields.is_empty() {
            errs.push(Diagnostic::new(file, format!("asset type \"{}\" needs at least one field", a.name)));
            continue;
        }
        let specs = field_specs(&a.name, &a.def.fields, file, &mut errs);
        b = b.asset(&a.name, specs);
    }
    for ch in &p.channels {
        let Some((cn, fname)) = ch.name.rsplit_once('.') else { continue };
        let n = format!("{cn}_{fname}");
        b = b.channel(ChannelSpec {
            field: ch.name.clone(),
            interp: match ch.def.interp {
                Interp::Linear => se_fabric::Interp::Linear,
                Interp::Rotation => se_fabric::Interp::Rotation,
                Interp::Step => se_fabric::Interp::Step,
                Interp::Cubic => se_fabric::Interp::Cubic,
            },
            events: ch.def.events,
            phase: ch.def.phase.clone(),
            command: format!("Anim_{n}"),
            keys: format!("AnimKey_{n}"),
            animator: format!("Animator_{n}"),
            track: format!("Track_{n}"),
        });
    }

    for d in &p.spatial {
        let file = d.file.as_deref();
        let dims_ok =
            matches!((d.def.dims, d.def.bounds.min, d.def.bounds.max), (2, Point::P2(_), Point::P2(_)) | (3, Point::P3(_), Point::P3(_)));
        if !dims_ok {
            errs.push(Diagnostic::new(file, format!("spatial \"{}\": dims must be 2 or 3 and match the bounds", d.name)));
        }
        let key_ok = d.def.key.rsplit_once('.').and_then(|(cn, fname)| {
            let c = p.components.iter().find(|c| c.name == cn)?;
            let f = c.def.fields.iter().find(|f| f.name == fname)?;
            Some(matches!((d.def.dims, &f.ty), (2, FieldType::F32x2) | (3, FieldType::F32x3)))
        });
        match key_ok {
            None => errs.push(Diagnostic::new(file, format!("spatial \"{}\": key \"{}\" is not a component field", d.name, d.def.key))),
            Some(false) => {
                errs.push(Diagnostic::new(file, format!("spatial \"{}\": key \"{}\" must be F32x{}", d.name, d.def.key, d.def.dims)))
            }
            Some(true) => {}
        }
        if dims_ok && key_ok == Some(true) {
            let pt = |p: &Point| match *p {
                Point::P2((x, y)) => [x as f32, y as f32, 0.0],
                Point::P3((x, y, z)) => [x as f32, y as f32, z as f32],
            };
            let cs = d.def.cell_size as f32;
            if !(cs > 0.0 && cs.log2().fract() == 0.0) {
                errs.push(Diagnostic::new(file, format!("spatial \"{}\": cell_size {} must be a power of two", d.name, d.def.cell_size)));
                continue;
            }
            b = b.domain(DomainSpec {
                name: d.name.clone(),
                dims: d.def.dims,
                key: d.def.key.clone(),
                min: pt(&d.def.bounds.min),
                max: pt(&d.def.bounds.max),
                cell_size: cs,
                split_at: d.def.split_at,
                merge_threshold: d.def.merge_threshold as f32,
            });
        }
    }

    // ---- patterns ----------------------------------------------------------------------------------
    let mut pools: Vec<(String, String)> = Vec::new(); // (pool, pattern)
    for pat in &p.patterns {
        let file = pat.file.as_deref();
        let name = &pat.name;
        let mut bad = false;
        for c in pat.def.components.iter().chain(&pat.def.optional) {
            if !p.components.iter().any(|x| &x.name == c) {
                errs.push(Diagnostic::new(file, format!("pattern \"{name}\": unknown component \"{c}\"")));
                bad = true;
            }
        }
        for c in &pat.def.optional {
            if pat.def.components.contains(c) {
                errs.push(Diagnostic::new(file, format!("pattern \"{name}\": \"{c}\" is listed in both components and optional")));
                bad = true;
            }
        }
        let pool = pat.def.id_pool.name.clone().unwrap_or_else(|| name.clone());
        if let Some((_, other)) = pools.iter().find(|(p, _)| *p == pool) {
            errs.push(Diagnostic::new(
                file,
                format!("pattern \"{name}\": id pool \"{pool}\" is already used by pattern \"{other}\" (shared pools are not supported)"),
            ));
        }
        pools.push((pool, name.clone()));
        if pat.def.id_pool.reuse != Reuse::Lowest {
            errs.push(Diagnostic::new(
                file,
                format!("pattern \"{name}\": reuse: {:?} is not implemented (only Lowest)", pat.def.id_pool.reuse),
            ));
        }
        let ep = pat.def.id_pool.extent_pages;
        if !ep.is_power_of_two() || ep > 1 << 15 {
            errs.push(Diagnostic::new(file, format!("pattern \"{name}\": extent_pages = {ep} must be a power of two <= 32768")));
            bad = true;
        }
        let default_lookup = matches!(pat.def.default, Storage::Lookup1 { .. });
        // Spatial (M6a): the pattern is indexed in the domain; its components stay Linear1 (the
        // group is snapshotted into the domain index, not yet co-located in cell blocks)
        let spatial = match &pat.def.default {
            Storage::Spatial { domain, group, block_order } => {
                if !p.spatial.iter().any(|d| &d.name == domain) {
                    errs.push(Diagnostic::new(file, format!("pattern \"{name}\": unknown spatial domain \"{domain}\"")));
                    bad = true;
                }
                for g in group {
                    if !pat.def.components.contains(g) {
                        errs.push(Diagnostic::new(
                            file,
                            format!("pattern \"{name}\": spatial group component \"{g}\" is not a required component"),
                        ));
                        bad = true;
                    } else if pat.def.storage.get(g).is_some_and(|s| !matches!(s, Storage::Linear1 { .. })) {
                        errs.push(Diagnostic::new(
                            file,
                            format!("pattern \"{name}\": spatial group component \"{g}\" must be stored Linear1"),
                        ));
                        bad = true;
                    }
                }
                if block_order.is_some() {
                    warns.push(Diagnostic::new(
                        file,
                        format!("pattern \"{name}\": Spatial block_order is ignored until co-located cell blocks (M6b)"),
                    ));
                }
                Some((domain.clone(), group.clone()))
            }
            _ => None,
        };
        let block_order = match &pat.def.default {
            Storage::Linear1 { block_order, layout } => {
                if *layout == Some(Layout::AoS) {
                    warns.push(Diagnostic::new(file, format!("pattern \"{name}\": layout AoS is not implemented yet (SoA used)")));
                }
                block_order.unwrap_or(16)
            }
            Storage::Lookup1 { block_order } => {
                if block_order.is_some() {
                    warns.push(Diagnostic::new(
                        file,
                        format!("pattern \"{name}\": Lookup1 block_order is ignored (Lookup1 blocks size themselves)"),
                    ));
                }
                16
            }
            Storage::Spatial { .. } => 16,
            other => {
                errs.push(Diagnostic::new(
                    file,
                    format!("pattern \"{name}\": default format {} is not implemented yet (Linear1, Lookup1)", other.name()),
                ));
                bad = true;
                16
            }
        };
        let mut linear_n: Vec<(&str, u16, bool)> = Vec::new();
        let mut lookup_n: Vec<&str> = Vec::new();
        let mut lookup: Vec<&str> =
            if default_lookup { pat.def.components.iter().chain(&pat.def.optional).map(String::as_str).collect() } else { Vec::new() };
        for (c, s) in &pat.def.storage {
            if !pat.def.components.contains(c) && !pat.def.optional.contains(c) {
                errs.push(Diagnostic::new(
                    file,
                    format!("pattern \"{name}\": storage override for \"{c}\", which is not one of its components"),
                ));
                bad = true;
            }
            match s {
                Storage::Linear1 { block_order: bo, .. } => {
                    lookup.retain(|x| x != c);
                    if bo.is_some_and(|o| o != block_order) {
                        warns.push(Diagnostic::new(file, format!("pattern \"{name}\": per-component block_order for \"{c}\" is not implemented (pattern order {block_order} used)")));
                    }
                }
                Storage::Lookup1 { .. } => {
                    if !lookup.contains(&c.as_str()) {
                        lookup.push(c);
                    }
                }
                Storage::LookupN { block_order: bo } => {
                    lookup.retain(|x| x != c);
                    if bo.is_some() {
                        warns.push(Diagnostic::new(
                            file,
                            format!("pattern \"{name}\": LookupN block_order for \"{c}\" is ignored (LookupN blocks size themselves)"),
                        ));
                    }
                    lookup_n.push(c);
                }
                Storage::LinearN { repeat, counted, block_order: bo, layout } => {
                    lookup.retain(|x| x != c);
                    if !(1..=4096).contains(repeat) {
                        errs.push(Diagnostic::new(file, format!("pattern \"{name}\": LinearN repeat for \"{c}\" must be 1..=4096")));
                        bad = true;
                    } else if counted.unwrap_or(false) && *repeat > 255 {
                        errs.push(Diagnostic::new(
                            file,
                            format!("pattern \"{name}\": counted LinearN for \"{c}\" allows at most 255 elements"),
                        ));
                        bad = true;
                    }
                    if bo.is_some_and(|o| o != block_order) || *layout == Some(Layout::AoS) {
                        warns.push(Diagnostic::new(
                            file,
                            format!(
                                "pattern \"{name}\": LinearN block_order/layout for \"{c}\" are not implemented (pattern order, SoA used)"
                            ),
                        ));
                    }
                    linear_n.push((c, (*repeat).min(4096) as u16, counted.unwrap_or(false)));
                }
                other => {
                    errs.push(Diagnostic::new(
                        file,
                        format!("pattern \"{name}\": format {} for \"{c}\" is not implemented yet (M4/M6)", other.name()),
                    ));
                    bad = true;
                }
            }
        }
        if pat.def.adapt.is_some() {
            warns.push(Diagnostic::new(file, format!("pattern \"{name}\": adapt is parsed but not used until M7")));
        }
        if !bad {
            let comps: Vec<&str> = pat.def.components.iter().map(String::as_str).collect();
            let opt: Vec<&str> = pat.def.optional.iter().map(String::as_str).collect();
            let mut spec = PatternSpec::new(name, &comps).optional(&opt).lookup1(&lookup).block_order(block_order).extent_pages(ep);
            for (c, n, counted) in linear_n {
                spec = spec.linear_n(c, n, counted);
            }
            spec = spec.lookup_n(&lookup_n);
            if let Some((d, group)) = &spatial {
                let g: Vec<&str> = group.iter().map(String::as_str).collect();
                spec = spec.spatial(d, &g);
            }
            b = b.pattern(spec);
        }
    }

    if !errs.is_empty() {
        return Err(errs);
    }
    match b.build() {
        Ok(schema) => Ok(Compiled { schema, arena, warnings: warns }),
        Err(e) => Err(vec![Diagnostic::new(None, e)]),
    }
}

/// `load_project` + `compile`.
pub fn load_and_compile(dir: &Path) -> Result<Compiled, Vec<Diagnostic>> {
    compile(&load_project(dir)?)
}

/// Loads, compiles and extracts the gameplay data of a project (spec 10).
pub fn load_game(dir: &Path) -> Result<(Compiled, gameplay::Gameplay), Vec<Diagnostic>> {
    let p = load_project(dir)?;
    let c = compile(&p)?;
    Ok((c, p.gameplay()?))
}
