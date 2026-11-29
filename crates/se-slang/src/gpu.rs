//! GPU jobs (spec 12 §3): `[GpuJob]` declarations are validated against the schema and get a
//! generated GPU entry: one thread per instance id of a page list, the slot's components loaded
//! from the fabric mirror (mirrored components) or from GPU columns (GPU-resident components:
//! written by GPU jobs), the job function called, its outputs stored to the GPU columns. The
//! renderer compiles the wrapper with the job files to SPIR-V and dispatches the jobs.
//!
//! Parameter block of one job (words, read through the push-constant offset `gj_push.base`):
//!   [0] page count, [1] block shift, [2] generation stream L1,
//!   per bound component k: [3 + 2k] its L1 block in the mirror, [4 + 2k] its GPU column's
//!   first word (u32::MAX: mirrored),
//!   then per `[Without]` component its L1, per `Lookup<C>` C's L1, per `Asset<T>` T's index
//!   block, the uniforms' words, and the page list.
use crate::discover::{JobDecl, ParamKind};
use se_fabric::Schema;
use std::fmt::Write;
use std::path::PathBuf;

/// The engine uniform every GPU job may take (fabric.slang `GpuView`): 24 words.
pub const GPU_VIEW_WORDS: u32 = 24;

/// A uniform of a GPU job: its parameter name, Slang type, words and offset in the block.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuUniform {
    pub name: String,
    pub ty: String,
    pub words: u32,
    pub offset: u32,
}

/// One GPU job as the renderer runs it.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuJob {
    pub name: String,
    /// SPIR-V entry point.
    pub entry: String,
    pub phase: String,
    /// Components bound per slot (fields and components), in block order; the instances walked
    /// have all of them and the `[With]` ones. The first is the page source.
    pub comps: Vec<u32>,
    /// Bound components the job writes (`out` / `inout`): GPU-resident.
    pub writes: Vec<u32>,
    /// `[With]` components that are not bound, `[Without]` components.
    pub with: Vec<u32>,
    pub without: Vec<u32>,
    pub lookups: Vec<u32>,
    pub assets: Vec<u32>,
    pub uniforms: Vec<GpuUniform>,
    /// Words of the block before the page list.
    pub header_words: u32,
}

impl GpuJob {
    pub fn lookup_offset(&self) -> u32 {
        3 + 2 * self.comps.len() as u32 + self.with.len() as u32 + self.without.len() as u32
    }
    pub fn with_offset(&self) -> u32 {
        3 + 2 * self.comps.len() as u32
    }
    pub fn asset_offset(&self) -> u32 {
        self.lookup_offset() + self.lookups.len() as u32
    }
}

/// The GPU jobs of a job module and how to compile them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuJobSet {
    pub jobs: Vec<GpuJob>,
    /// GPU-resident components: written by GPU jobs.
    pub resident: Vec<u32>,
    /// Components GPU jobs read from the mirror (fields, components, lookups): the renderer
    /// mirrors them.
    pub mirrored: Vec<u32>,
    /// The generated wrapper (`gpu_jobs.slang`), the job files and include paths.
    pub source: PathBuf,
    pub files: Vec<PathBuf>,
    pub search: Vec<PathBuf>,
    /// The `schema.slang` the jobs were built against (with the project's prelude): the GPU
    /// build uses it, whatever else writes a `schema.slang` into the output directory.
    pub schema: String,
}

impl GpuJobSet {
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}

/// Words of a uniform type a GPU job may take (scalars and vectors of 32-bit float, uint, int,
/// or `GpuView`).
fn uniform_words(ty: &str) -> Option<(u32, &'static str)> {
    let t: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    if t == "GpuView" {
        return Some((GPU_VIEW_WORDS, "view"));
    }
    for (base, kind) in [("float", "asfloat"), ("uint", "asuint"), ("int", "asint")] {
        if t == base {
            return Some((1, kind));
        }
        for n in 2..=4u32 {
            if t == format!("{base}{n}") || t == format!("vector<{base},{n}>") {
                return Some((n, kind));
            }
        }
    }
    None
}

fn comp_of(schema: &Schema, name: &str, job: &str) -> Result<u32, String> {
    schema.find_component(name).ok_or_else(|| format!("GPU job {job}: unknown component \"{name}\""))
}

/// The GPU jobs, the GPU-resident components and the components GPU jobs read from the mirror.
pub type Described = (Vec<GpuJob>, Vec<u32>, Vec<u32>);

/// Validates the GPU jobs and describes them; `cpu` are the CPU jobs (which may not touch a
/// GPU-resident component).
pub fn describe(schema: &Schema, gpu: &[JobDecl], cpu: &[JobDecl]) -> Result<Described, String> {
    let mut errs = Vec::new();
    let mut jobs = Vec::new();
    let mut resident: Vec<u32> = Vec::new();
    let mut mirrored: Vec<u32> = Vec::new();
    for d in gpu {
        let job = &d.name;
        let mut comps: Vec<u32> = Vec::new();
        let mut writes: Vec<u32> = Vec::new();
        let mut lookups = Vec::new();
        let mut assets = Vec::new();
        let mut uniforms = Vec::new();
        let mut bad = |e: String| errs.push(e);
        for c in &d.columns {
            let Some((comp, _)) = schema.find_field(&c.path) else {
                bad(format!("GPU job {job}: unknown field \"{}\"", c.path));
                continue;
            };
            if !comps.contains(&comp) {
                comps.push(comp);
            }
            if c.access.writes() && !writes.contains(&comp) {
                writes.push(comp);
            }
        }
        for p in &d.params {
            match &p.kind {
                ParamKind::Field { .. } | ParamKind::Component { .. } | ParamKind::Handle | ParamKind::InstanceId => {}
                ParamKind::Lookup { comp } => match comp_of(schema, comp, job) {
                    Ok(c) => lookups.push(c),
                    Err(e) => bad(e),
                },
                ParamKind::Asset { ty } => match schema.find_component(ty).filter(|&c| schema.is_asset(c)) {
                    Some(c) => assets.push(c),
                    None => bad(format!("GPU job {job}: no asset type \"{ty}\"")),
                },
                ParamKind::Uniform { ty } => match uniform_words(ty) {
                    Some((words, _)) => uniforms.push(GpuUniform { name: p.name.clone(), ty: ty.clone(), words, offset: 0 }),
                    None => {
                        bad(format!("GPU job {job}: uniform {} of type {ty}: GPU jobs take 32-bit scalars, vectors and GpuView", p.name))
                    }
                },
                _ => bad(format!("GPU job {job}: parameter {} is not available on the GPU (spec 12 §3)", p.name)),
            }
        }
        if comps.is_empty() {
            bad(format!("GPU job {job}: binds no component (the instances it runs over come from its fields)"));
            continue;
        }
        let with: Vec<u32> =
            d.with.iter().filter_map(|w| comp_of(schema, w, job).map_err(&mut bad).ok()).filter(|c| !comps.contains(c)).collect();
        let without: Vec<u32> = d.without.iter().filter_map(|w| comp_of(schema, w, job).map_err(&mut bad).ok()).collect();
        for &c in &writes {
            if !resident.contains(&c) {
                resident.push(c);
            }
        }
        let mut j = GpuJob {
            name: d.name.clone(),
            entry: format!("gpujob_{}", d.func),
            phase: d.phase.clone(),
            comps,
            writes,
            with,
            without,
            lookups,
            assets,
            uniforms,
            header_words: 0,
        };
        let mut at = j.asset_offset() + j.assets.len() as u32;
        for u in &mut j.uniforms {
            u.offset = at;
            at += u.words;
        }
        j.header_words = at;
        jobs.push(j);
    }
    // what GPU jobs read from the mirror; GPU-resident components cannot be looked up
    for j in &jobs {
        for &c in j.comps.iter().chain(&j.lookups).chain(&j.with).chain(&j.without) {
            if !resident.contains(&c) && !mirrored.contains(&c) {
                mirrored.push(c);
            }
        }
        for &c in &j.lookups {
            if resident.contains(&c) {
                errs.push(format!(
                    "GPU job {}: Lookup<{}> reads the mirror, but GPU jobs write {}",
                    j.name,
                    schema.component_name(c),
                    schema.component_name(c)
                ));
            }
        }
    }
    // CPU jobs may not touch GPU-resident components
    for d in cpu {
        let touches =
            d.columns.iter().filter_map(|c| schema.find_field(&c.path).map(|(comp, _)| comp)).chain(d.params.iter().filter_map(|p| {
                match &p.kind {
                    ParamKind::Lookup { comp } | ParamKind::RwLookup { comp } => schema.find_component(comp),
                    _ => None,
                }
            }));
        for c in touches {
            if resident.contains(&c) {
                errs.push(format!(
                    "job {}: {} is written by GPU jobs (GPU-resident, spec 12 §2); CPU jobs cannot access it",
                    d.name,
                    schema.component_name(c)
                ));
            }
        }
    }
    errs.dedup();
    if errs.is_empty() { Ok((jobs, resident, mirrored)) } else { Err(errs.join("\n")) }
}

/// The generated GPU module: bindings and one entry per job.
pub fn generate(schema: &Schema, decls: &[JobDecl], jobs: &[GpuJob], resident: &[u32]) -> String {
    let mut out = String::from(
        "// GENERATED GPU job entries (spec 12 §3). Do not edit.\nimport fabric;\nimport schema;\n\n\
         [[vk::binding(0, 0)]] StructuredBuffer<uint> gj_fab;\n\
         [[vk::binding(13, 0)]] RWStructuredBuffer<uint> gj_col;\n\
         [[vk::binding(15, 0)]] StructuredBuffer<uint> gj_col_prev;\n\
         [[vk::binding(14, 0)]] StructuredBuffer<uint> gj_par;\n\
         struct GjPush { uint base; };\n\
         [[vk::push_constant]] ConstantBuffer<GjPush> gj_push;\n\n",
    );
    for (d, j) in decls.iter().zip(jobs) {
        let cname = |c: u32| schema.component_name(c).to_string();
        writeln!(out, "// ---- GPU job {} ({}) ----", j.name, d.func).unwrap();
        writeln!(out, "[shader(\"compute\")]\n[numthreads(64, 1, 1)]\nvoid {}(uint3 dtid : SV_DispatchThreadID)\n{{", j.entry).unwrap();
        out.push_str(
            "    uint pb = gj_push.base;\n    uint k = dtid.x >> 8;\n    if (k >= gj_par[pb])\n        return;\n    uint shift = gj_par[pb + 1u];\n    uint gen = gj_par[pb + 2u];\n",
        );
        writeln!(out, "    uint id = (gj_par[pb + {}u + k] << 8) | (dtid.x & 255u);", j.header_words).unwrap();
        // presence: every bound and [With] component, no [Without] one
        for (i, &c) in j.comps.iter().enumerate() {
            writeln!(
                out,
                "    uint bw{i}, sl{i};\n    if (!fab_locate(gj_fab, shift, gj_par[pb + {}u], id, bw{i}, sl{i}))\n        return;",
                3 + 2 * i
            )
            .unwrap();
            let _ = c;
        }
        for (i, _) in j.with.iter().enumerate() {
            writeln!(
                out,
                "    {{ uint bw, sl; if (!fab_locate(gj_fab, shift, gj_par[pb + {}u], id, bw, sl)) return; }}",
                j.with_offset() + i as u32
            )
            .unwrap();
        }
        for (i, _) in j.without.iter().enumerate() {
            writeln!(
                out,
                "    {{ uint bw, sl; if (fab_locate(gj_fab, shift, gj_par[pb + {}u], id, bw, sl)) return; }}",
                j.with_offset() + j.with.len() as u32 + i as u32
            )
            .unwrap();
        }
        // the slot's components
        for (i, &c) in j.comps.iter().enumerate() {
            let n = cname(c);
            if resident.contains(&c) {
                // the last frame's row (columns are double-buffered), loaded even for `out` fields:
                // the row is stored whole, other fields keep their values
                writeln!(out, "    uint at{i} = gj_par[pb + {}u] + id * ({n}.stride() >> 2);", 4 + 2 * i).unwrap();
                writeln!(out, "    {n} s{i} = {n}.load_c(gj_col_prev, at{i}, 0u);").unwrap();
            } else {
                writeln!(out, "    {n} s{i} = {n}.load(gj_fab, bw{i}, sl{i});").unwrap();
            }
        }
        let comp_index = |c: u32| j.comps.iter().position(|&x| x == c).unwrap();
        let mut call = Vec::new();
        let (mut li, mut ai, mut ui) = (0usize, 0usize, 0usize);
        for p in &d.params {
            match &p.kind {
                ParamKind::Field { col } => {
                    let path = &d.columns[*col].path;
                    let (comp, _) = schema.find_field(path).unwrap();
                    let field = path.split_once('.').unwrap().1;
                    call.push(format!("s{}.{field}", comp_index(comp)));
                }
                ParamKind::Component { ty, .. } => {
                    let comp = schema.find_component(ty).unwrap();
                    call.push(format!("s{}", comp_index(comp)));
                }
                ParamKind::Handle => call.push("fab_handle(gj_fab, shift, gen, id)".into()),
                ParamKind::InstanceId => call.push("id".into()),
                ParamKind::Lookup { comp } => {
                    writeln!(
                        out,
                        "    Lookup<{comp}> a_{} = Lookup<{comp}>(gj_fab, shift, gen, 0u, gj_par[pb + {}u]);",
                        p.name,
                        j.lookup_offset() + li as u32
                    )
                    .unwrap();
                    li += 1;
                    call.push(format!("a_{}", p.name));
                }
                ParamKind::Asset { ty } => {
                    writeln!(
                        out,
                        "    Asset<{ty}> a_{} = Asset<{ty}>(gj_fab, shift, gj_par[pb + {}u]);",
                        p.name,
                        j.asset_offset() + ai as u32
                    )
                    .unwrap();
                    ai += 1;
                    call.push(format!("a_{}", p.name));
                }
                ParamKind::Uniform { .. } => {
                    let u = &j.uniforms[ui];
                    ui += 1;
                    let o = u.offset;
                    let (words, kind) = uniform_words(&u.ty).unwrap();
                    if kind == "view" {
                        writeln!(out, "    GpuView u_{} = gpu_view(gj_par, pb + {o}u);", p.name).unwrap();
                    } else {
                        let lanes: Vec<String> = (0..words).map(|w| format!("{kind}(gj_par[pb + {}u])", o + w)).collect();
                        let ty = u.ty.replace(' ', "");
                        writeln!(out, "    {ty} u_{} = {ty}({});", p.name, lanes.join(", ")).unwrap();
                    }
                    call.push(format!("u_{}", p.name));
                }
                _ => {}
            }
        }
        writeln!(out, "    {}({});", d.func, call.join(", ")).unwrap();
        for (i, &c) in j.comps.iter().enumerate() {
            if j.writes.contains(&c) {
                writeln!(out, "    {}.store(gj_col, at{i}, s{i});", cname(c)).unwrap();
            }
        }
        out.push_str("}\n\n");
    }
    out
}
