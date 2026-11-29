//! Slang-Eng job toolchain (spec 02 §1, §3, §4, §7; validated by spikes S1–S5).
//!
//! `build_jobs(schema, options)`:
//! 1. generates `schema.slang` (value structs of all components) from the compiled fabric schema,
//! 2. discovers every `[Job]` function in the user job files (Slang C reflection API),
//! 3. validates their parameters against the schema,
//! 4. generates batch entries for every job x strategy into one module (`codegen`),
//! 5. compiles through slang-llvm (+ scalarizer patch, C layout) and links a DLL,
//! 6. returns jobs, the DLL path and every entry's parameter layout.
//!
//! Load time only: this crate allocates and spawns processes.
pub mod abi;
pub mod codegen;
mod compile;
pub mod discover;
mod ffi;
mod json;

pub use compile::{EntryLayout, ParamLayout};
pub use discover::{Access, JobDecl, ParamKind};

use se_fabric::{CORE_GENERATION, CORE_PATTERN, Scalar, Schema};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Directory holding the engine's `fabric.slang`.
pub fn engine_slang_dir() -> PathBuf {
    PathBuf::from(env!("SE_ENGINE_SLANG"))
}

/// The self-built `slangc` (used by se-render for SPIR-V, spec 07 §2).
pub fn slangc_path() -> PathBuf {
    PathBuf::from(env!("SE_SLANGC"))
}

/// LLVM target features for the host CPU (`+avx2,+fma` when available).
pub fn host_cpu_features() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
        return Some("+avx2,+fma".into());
    }
    None
}

// ---------------------------------------------------------------------------------------------
// schema.slang
// ---------------------------------------------------------------------------------------------
fn scalar_name(s: Scalar) -> &'static str {
    match s {
        Scalar::U8 => "uint8_t",
        Scalar::U16 => "uint16_t",
        Scalar::U32 | Scalar::Bool32 => "uint",
        Scalar::U64 => "uint64_t",
        Scalar::I8 => "int8_t",
        Scalar::I16 => "int16_t",
        Scalar::I32 => "int",
        Scalar::I64 => "int64_t",
        Scalar::F16 => "half",
        Scalar::F32 => "float",
        Scalar::F64 => "double",
    }
}

/// Slang spelling of a fabric field type. Matches `TypeRef::text()` of the reflected type.
pub fn field_type_spelling(s: Scalar, lanes: u8) -> String {
    let n = scalar_name(s);
    match (s, lanes) {
        (_, 1) => n.to_string(),
        (_, 2..=4) => format!("vector<{n},{lanes}>"),
        (Scalar::F32, 9) => "matrix<float,3,3>".into(),
        (Scalar::F32, 16) => "matrix<float,4,4>".into(),
        _ => format!("{n}[{lanes}]"),
    }
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

fn store_name(s: Scalar) -> &'static str {
    match s {
        Scalar::U8 => "fab_st_u8",
        Scalar::U16 => "fab_st_u16",
        Scalar::U32 | Scalar::Bool32 => "fab_st_u32",
        Scalar::U64 => "fab_st_u64",
        Scalar::I8 => "fab_st_i8",
        Scalar::I16 => "fab_st_i16",
        Scalar::I32 => "fab_st_i32",
        Scalar::I64 => "fab_st_i64",
        Scalar::F16 => "fab_st_f16",
        Scalar::F32 => "fab_st_f32",
        Scalar::F64 => "fab_st_f64",
    }
}

fn loader_name(s: Scalar) -> &'static str {
    match s {
        Scalar::U8 => "fab_ld_u8",
        Scalar::U16 => "fab_ld_u16",
        Scalar::U32 | Scalar::Bool32 => "fab_ld_u32",
        Scalar::U64 => "fab_ld_u64",
        Scalar::I8 => "fab_ld_i8",
        Scalar::I16 => "fab_ld_i16",
        Scalar::I32 => "fab_ld_i32",
        Scalar::I64 => "fab_ld_i64",
        Scalar::F16 => "fab_ld_f16",
        Scalar::F32 => "fab_ld_f32",
        Scalar::F64 => "fab_ld_f64",
    }
}

/// Generated `schema.slang`: one public struct per data component (value form, spec 02 §3).
/// Core and tag (field-less) components get no struct. Every struct implements `IComponent`
/// (`fabric.slang`), so it can be read through `Lookup<C>`: `load` gathers the fields of one slot
/// from the arena words, lane by lane (vectors in order, matrices row-major).
pub fn schema_module(schema: &Schema) -> Result<String, String> {
    let mut out = String::from("// GENERATED from the compiled schema. Do not edit.\nmodule schema;\nimport fabric;\n\n");
    // component ids for WorldCommands.add / remove (tags included)
    for c in 0..schema.component_count() {
        let name = schema.component_name(c);
        if c != CORE_GENERATION && c != CORE_PATTERN && !schema.is_command(c) && is_ident(name) {
            writeln!(out, "public static const uint COMP_{name} = {c}u;").unwrap();
        }
    }
    out.push('\n');
    // pattern ids for WorldCommands.spawn (P1, spec 08 §4.5)
    for p in 1..schema.pattern_count() as u16 {
        let name = schema.pattern_name(p);
        if is_ident(name) {
            writeln!(out, "public static const uint PATTERN_{name} = {p}u;").unwrap();
        }
    }
    out.push('\n');
    for c in 0..schema.component_count() {
        if c == CORE_GENERATION || c == CORE_PATTERN {
            continue;
        }
        let name = schema.component_name(c);
        let cd = schema.component(c);
        if cd.field_count == 0 {
            continue;
        }
        if !is_ident(name) {
            return Err(format!("component \"{name}\" is not a valid Slang identifier"));
        }
        writeln!(out, "public struct {name} : IComponent\n{{").unwrap();
        let mut load = String::new();
        let mut store = String::new();
        let mut store_slot = String::new();
        let layout = CommandLayout::of(schema, c);
        for i in 0..cd.field_count as u32 {
            let f = schema.component_field(c, i);
            let fname = schema.field_name(&f);
            if !is_ident(fname) {
                return Err(format!("field \"{name}.{fname}\" is not a valid Slang identifier"));
            }
            let s = Scalar::from_u8(f.scalar).ok_or("bad scalar in schema")?;
            let spelling = field_type_spelling(s, f.lanes);
            writeln!(out, "    public {spelling} {fname};").unwrap();
            writeln!(load, "        b = fab_column(w, bw, {i}u) + slot * {}u;", f.size).unwrap();
            writeln!(store_slot, "        b = fab_column_rw(w, bw, {i}u) + slot * {}u;", f.size).unwrap();
            let (ld, ss) = (loader_name(s), s.size());
            let matrix = spelling.starts_with("matrix");
            for l in 0..f.lanes as usize {
                let lhs = match f.lanes {
                    1 => format!("v.{fname}"),
                    n if matrix => {
                        let cols = if n == 9 { 3 } else { 4 };
                        format!("v.{fname}[{}][{}]", l / cols, l % cols)
                    }
                    _ => format!("v.{fname}[{l}]"),
                };
                writeln!(load, "        {lhs} = {ld}(w, bw, b + {}u);", l * ss).unwrap();
                writeln!(store, "        {}(w, at, {}u, {lhs});", store_name(s), layout.fields[i as usize].1 + l * ss).unwrap();
                writeln!(store_slot, "        {}(w, bw, b + {}u, {lhs});", store_name(s), l * ss).unwrap();
            }
        }
        writeln!(
            out,
            "    public static {name} load(StructuredBuffer<uint> w, uint bw, uint slot)\n    {{\n        {name} v;\n        uint b;\n{load}        return v;\n    }}"
        )
        .unwrap();
        writeln!(out, "    public static {name} zero()\n    {{\n        {name} v = {{}};\n        return v;\n    }}").unwrap();
        writeln!(out, "    public static uint id() {{ return {c}u; }}").unwrap();
        writeln!(out, "    public static uint words() {{ return {}u; }}", layout.stride.div_ceil(4)).unwrap();
        writeln!(out, "    public static void store(RWStructuredBuffer<uint> w, uint at, {name} v)\n    {{\n{store}    }}").unwrap();
        writeln!(
            out,
            "    public static void store_slot(RWStructuredBuffer<uint> w, uint bw, uint slot, {name} v)\n    {{\n        uint b;\n{store_slot}    }}"
        )
        .unwrap();
        writeln!(out, "}};\n").unwrap();
    }
    for d in 0..schema.domain_count() {
        region_module(&mut out, schema, d)?;
    }
    Ok(out)
}

/// Snapshot columns of spatial domain `d` (M6a): its key field first, then every field of the
/// group components of the patterns indexed in it, by (component, field). Shared by codegen
/// (`Region_<domain>`) and the glue that builds the index.
pub fn domain_fields(schema: &Schema, d: u32) -> Vec<(u32, u16)> {
    let dd = schema.domain(d);
    let mut v = vec![(dd.key_comp, dd.key_field)];
    let mut rest = Vec::new();
    for p in 1..schema.pattern_count() as u16 {
        if schema.pattern_domain(p) != Some(d) {
            continue;
        }
        for e in schema.pattern_entries(p).filter(|e| e.grouped()) {
            for f in 0..schema.component(e.comp).field_count {
                if (e.comp, f) != (dd.key_comp, dd.key_field) && !rest.contains(&(e.comp, f)) {
                    rest.push((e.comp, f));
                }
            }
        }
    }
    rest.sort();
    v.extend(rest);
    v
}

fn f32_lit(x: f32) -> String {
    let s = format!("{x:?}");
    if s.contains(['.', 'e', 'E']) { s } else { format!("{s}.0") }
}

/// Dense prefix table size of a domain (M6b): one `(first, count)` per cell when the grid has at
/// most 2^18 cells (refilled on every index build), else 0 (binary searches over the cell table).
pub fn dense_cells(dd: &se_fabric::DomainDef) -> u32 {
    let n = (0..dd.dims as usize).map(|a| dd.cells(a) as u64).product::<u64>();
    if n <= 1 << 18 { n as u32 } else { 0 }
}

/// `Region_<domain>` and `Query_<domain>` for one spatial domain (schema.slang).
fn region_module(out: &mut String, schema: &Schema, d: u32) -> Result<(), String> {
    let name = schema.domain_name(d);
    if !is_ident(name) {
        return Err(format!("spatial domain \"{name}\" is not a valid Slang identifier"));
    }
    let dd = schema.domain(d);
    let dims = dd.dims as usize;
    let fields = domain_fields(schema, d);
    let ty = |c: u32, f: u16| {
        let fd = schema.component_field(c, f as u32);
        field_type_spelling(Scalar::from_u8(fd.scalar).unwrap_or(Scalar::F32), fd.lanes)
    };
    let vt = format!("vector<float,{dims}>");
    let axes = ["x", "y", "z"];
    let cells: Vec<u32> = (0..dims).map(|a| dd.cells(a)).collect();
    writeln!(out, "// spatial domain {name}: {dims}D, cell {} (M6a/M6b)", dd.cell_size).unwrap();
    writeln!(out, "public struct Region_{name}\n{{").unwrap();
    writeln!(out, "    StructuredBuffer<uint4> cells; // (index lo, index hi, first, count), sorted by row-major cell index").unwrap();
    writeln!(out, "    StructuredBuffer<uint2> dense; // (first, count) for every cell, if ndense > 0").unwrap();
    writeln!(out, "    StructuredBuffer<uint> ids;").unwrap();
    for (i, &(c, f)) in fields.iter().enumerate() {
        writeln!(out, "    StructuredBuffer<{}> c{i};", ty(c, f)).unwrap();
    }
    writeln!(out, "    uint ncells;\n    uint ndense;\n    uint nentries;").unwrap();
    let mut args = vec![
        "StructuredBuffer<uint4> cells_".to_string(),
        "StructuredBuffer<uint2> dense_".to_string(),
        "StructuredBuffer<uint> ids_".to_string(),
    ];
    args.extend(fields.iter().enumerate().map(|(i, &(c, f))| format!("StructuredBuffer<{}> c{i}_", ty(c, f))));
    args.extend(["uint ncells_".to_string(), "uint ndense_".to_string(), "uint nentries_".to_string()]);
    writeln!(out, "    public __init({})\n    {{", args.join(", ")).unwrap();
    writeln!(out, "        cells = cells_;\n        dense = dense_;\n        ids = ids_;").unwrap();
    for i in 0..fields.len() {
        writeln!(out, "        c{i} = c{i}_;").unwrap();
    }
    writeln!(out, "        ncells = ncells_;\n        ndense = ndense_;\n        nentries = nentries_;\n    }}").unwrap();
    writeln!(out, "    // number of indexed instances; entries are 0 .. count()").unwrap();
    writeln!(out, "    public uint count() {{ return nentries; }}").unwrap();
    writeln!(out, "    // instance id of entry k").unwrap();
    writeln!(out, "    public uint id(uint k) {{ return ids[k]; }}").unwrap();
    for (i, &(c, f)) in fields.iter().enumerate() {
        let fname = schema.field_name(&schema.component_field(c, f as u32));
        writeln!(out, "    public {} {}_{fname}(uint k) {{ return c{i}[k]; }}", ty(c, f), schema.component_name(c)).unwrap();
    }
    let (cargs, lin) = if dims == 3 {
        ("uint x, uint y, uint z", format!("uint64_t(x) + {}ull * (uint64_t(y) + {}ull * uint64_t(z))", cells[0], cells[1]))
    } else {
        ("uint x, uint y", format!("uint64_t(x) + {}ull * uint64_t(y)", cells[0]))
    };
    writeln!(out, "    // row-major index of a cell").unwrap();
    writeln!(out, "    public uint64_t index({cargs}) {{ return {lin}; }}").unwrap();
    writeln!(out, "    // first entry of the first cell with index >= i (nentries if none)").unwrap();
    writeln!(out, "    public uint start(uint64_t i)\n    {{").unwrap();
    writeln!(out, "        if (ndense > 0u)\n            return i < uint64_t(ndense) ? dense[uint(i)].x : nentries;").unwrap();
    writeln!(out, "        uint k = fab_cell_lower_bound(cells, ncells, i);\n        return k < ncells ? cells[k].z : nentries;\n    }}")
        .unwrap();
    writeln!(out, "    // entries [first, first + count) of one cell").unwrap();
    writeln!(out, "    public bool cell({cargs}, out uint first, out uint count)\n    {{").unwrap();
    let call = if dims == 3 { "index(x, y, z)" } else { "index(x, y)" };
    writeln!(out, "        uint64_t i = {call};\n        first = start(i);\n        count = start(i + 1ull) - first;\n        return count > 0u;\n    }}").unwrap();
    writeln!(out, "    // entries whose key lies within `radius` of `center`").unwrap();
    writeln!(out, "    public Query_{name} sphere({vt} center, float radius) {{ return Query_{name}(this, center, center, radius); }}")
        .unwrap();
    writeln!(out, "    // entries whose key lies in the box [lo, hi]").unwrap();
    writeln!(out, "    public Query_{name} box({vt} lo, {vt} hi) {{ return Query_{name}(this, lo, hi, -1.0); }}").unwrap();
    // k-nearest (M6c): up to 16, sorted by distance; ties keep the earlier visited entry
    let nd = (0..dims).map(|a| format!("d.{0} * d.{0}", axes[a])).collect::<Vec<_>>().join(" + ");
    writeln!(out, "    // the k (<= 16) entries nearest to `center` within `max_radius`, nearest first; the").unwrap();
    writeln!(out, "    // instance `exclude` (e.g. the caller's own id) is skipped").unwrap();
    writeln!(out, "    public Nearest_{name} nearest({vt} center, uint k, float max_radius, uint exclude)\n    {{").unwrap();
    writeln!(
        out,
        "        Nearest_{name} r;\n        r.n = 0u;\n        uint kk = min(k, 16u);\n        if (kk == 0u)\n            return r;"
    )
    .unwrap();
    writeln!(out, "        float r2 = max_radius * max_radius;\n        Query_{name} q = Query_{name}(this, center, center, max_radius);\n        uint first, last;").unwrap();
    writeln!(out, "        while (q.next_range(first, last))\n        {{\n            for (uint i = first; i < last; ++i)\n            {{")
        .unwrap();
    writeln!(out, "                if (ids[i] == exclude)\n                    continue;\n                {vt} d = c0[i] - center;\n                float dd = {nd};").unwrap();
    writeln!(out, "                if (dd > r2 || (r.n == kk && dd >= r.d2[kk - 1u]))\n                    continue;").unwrap();
    writeln!(out, "                uint j = r.n < kk ? r.n : kk - 1u;\n                if (r.n < kk)\n                    r.n += 1u;")
        .unwrap();
    writeln!(out, "                while (j > 0u && r.d2[j - 1u] > dd)\n                {{\n                    r.d2[j] = r.d2[j - 1u];\n                    r.e[j] = r.e[j - 1u];\n                    j -= 1u;\n                }}").unwrap();
    writeln!(out, "                r.d2[j] = dd;\n                r.e[j] = i;\n            }}\n        }}\n        return r;\n    }}")
        .unwrap();
    writeln!(out, "}};\n").unwrap();
    writeln!(out, "// result of Region_{name}.nearest: entries (indices into the region) and squared distances").unwrap();
    writeln!(out, "public struct Nearest_{name}\n{{\n    uint n;\n    uint e[16];\n    float d2[16];").unwrap();
    writeln!(out, "    public uint count() {{ return n; }}\n    public uint entry(uint i) {{ return e[min(i, 15u)]; }}\n    public float dist2(uint i) {{ return d2[min(i, 15u)]; }}\n}};\n").unwrap();

    let inv = 1.0 / dd.cell_size;
    let pad = dd.cell_size / 16.0; // conservative culling: float rounding of cell coordinates
    writeln!(out, "// Iterates the rows of cells (along x; rows z, y ascending) overlapping a sphere or box. A").unwrap();
    writeln!(out, "// row's cells are contiguous entries, so `next_range` yields one entry range per row (the caller").unwrap();
    writeln!(out, "// tests the entries); rows that cannot hold a match are skipped. `next` yields matching entries.").unwrap();
    writeln!(out, "public struct Query_{name}\n{{").unwrap();
    writeln!(out, "    Region_{name} r;\n    {vt} qlo;\n    {vt} qhi;\n    {vt} c;\n    float r2;").unwrap();
    writeln!(out, "    uint lo[{dims}];\n    uint hi[{dims}];\n    uint at[{dims}];\n    uint k;\n    uint end;\n    bool done;").unwrap();
    writeln!(out, "    // radius >= 0: sphere around a == b; radius < 0: box [a, b]").unwrap();
    writeln!(out, "    public __init(Region_{name} region, {vt} a, {vt} b, float radius)\n    {{").unwrap();
    writeln!(out, "        r = region;\n        c = a;\n        r2 = radius < 0.0 ? -1.0 : radius * radius;").unwrap();
    writeln!(out, "        float e = max(radius, 0.0);\n        qlo = a - e;\n        qhi = b + e;").unwrap();
    for (a, ax) in axes.iter().enumerate().take(dims) {
        let lo = f32_lit(dd.min[a]);
        writeln!(out, "        lo[{a}] = fab_cell_coord(qlo.{ax}, {lo}, {}, {}u);", f32_lit(inv), cells[a]).unwrap();
        writeln!(out, "        hi[{a}] = fab_cell_coord(qhi.{ax}, {lo}, {}, {}u);", f32_lit(inv), cells[a]).unwrap();
        writeln!(out, "        at[{a}] = lo[{a}];").unwrap();
    }
    writeln!(out, "        k = 0u;\n        end = 0u;\n        done = false;\n    }}").unwrap();
    writeln!(out, "    [mutating]\n    public bool next_range(out uint first, out uint last)\n    {{\n        while (!done)\n        {{")
        .unwrap();
    for a in 1..dims {
        writeln!(out, "            uint p{a} = at[{a}];").unwrap();
    }
    if dims == 3 {
        writeln!(out, "            at[1] += 1u;\n            if (at[1] > hi[1])\n            {{\n                at[1] = lo[1];\n                at[2] += 1u;\n                if (at[2] > hi[2])\n                    done = true;\n            }}").unwrap();
    } else {
        writeln!(out, "            at[1] += 1u;\n            if (at[1] > hi[1])\n                done = true;").unwrap();
    }
    // cull rows of spheres by their distance in y (and z); edge cells are open
    writeln!(out, "            if (r2 >= 0.0)\n            {{\n                float dd = 0.0;").unwrap();
    for (a, ax) in axes.iter().enumerate().take(dims).skip(1) {
        let (lo, cs) = (dd.min[a], dd.cell_size);
        writeln!(
            out,
            "                {{\n                    float b0 = p{a} == 0u ? -3.0e38 : {} + float(p{a}) * {} - {};\n                    float b1 = p{a} + 1u >= {}u ? 3.0e38 : {} + float(p{a} + 1u) * {} + {};\n                    float t = max(max(b0 - c.{ax}, c.{ax} - b1), 0.0);\n                    dd += t * t;\n                }}",
            f32_lit(lo),
            f32_lit(cs),
            f32_lit(pad),
            cells[a],
            f32_lit(lo),
            f32_lit(cs),
            f32_lit(pad)
        )
        .unwrap();
    }
    writeln!(out, "                if (dd > r2)\n                    continue;\n            }}").unwrap();
    let (rlo, rhi) =
        if dims == 3 { ("r.index(lo[0], p1, p2)", "r.index(hi[0], p1, p2)") } else { ("r.index(lo[0], p1)", "r.index(hi[0], p1)") };
    writeln!(out, "            uint s = r.start({rlo});\n            uint e = r.start({rhi} + 1ull);").unwrap();
    writeln!(out, "            if (e > s)\n            {{\n                first = s;\n                last = e;\n                return true;\n            }}").unwrap();
    writeln!(out, "        }}\n        first = 0u;\n        last = 0u;\n        return false;\n    }}").unwrap();
    let dist = (0..dims).map(|a| format!("d.{0} * d.{0}", axes[a])).collect::<Vec<_>>().join(" + ");
    let inbox = (0..dims).map(|a| format!("p.{0} >= qlo.{0} && p.{0} <= qhi.{0}", axes[a])).collect::<Vec<_>>().join(" && ");
    writeln!(out, "    // next matching entry; false when done").unwrap();
    writeln!(out, "    [mutating]\n    public bool next(out uint e)\n    {{\n        while (true)\n        {{").unwrap();
    writeln!(
        out,
        "            if (k < end)\n            {{\n                uint i = k;\n                k += 1u;\n                {vt} p = r.c0[i];"
    )
    .unwrap();
    writeln!(out, "                bool hit;\n                if (r2 >= 0.0)\n                {{\n                    {vt} d = p - c;\n                    hit = {dist} <= r2;\n                }}\n                else\n                    hit = {inbox};").unwrap();
    writeln!(out, "                if (hit)\n                {{\n                    e = i;\n                    return true;\n                }}\n                continue;\n            }}").unwrap();
    writeln!(out, "            if (!next_range(k, end))\n            {{\n                e = 0u;\n                return false;\n            }}\n        }}\n    }}\n}};\n").unwrap();
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Jobs resolved against the fabric schema
// ---------------------------------------------------------------------------------------------
/// A job column resolved to fabric ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnBinding {
    pub comp: u32,
    pub field: u16,
    pub size: usize,
    pub access: Access,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub decl: JobDecl,
    /// Parallel to `decl.columns` (codegen argument `c<k>`).
    pub columns: Vec<ColumnBinding>,
    /// Distinct column components in `decl.column_components()` order (codegen `x<j>`).
    pub column_comps: Vec<u32>,
    pub with: Vec<u32>,
    pub without: Vec<u32>,
    /// `Lookup<C>` parameters, parallel to `decl.lookups()` (codegen `l_<param>`).
    pub lookups: Vec<LookupBinding>,
    /// `RWLookup<C>` parameters, parallel to `decl.rw_lookups()` (codegen `l_<param>`, spec 08 §4.2).
    pub rw_lookups: Vec<LookupBinding>,
    /// `[Colored]` InstanceRef fields (component, field): the job runs once per graph color.
    pub colored: Vec<(u32, u16)>,
    /// `CommandBuffer<E>` parameters, parallel to `decl.buffers()`.
    pub buffers: Vec<BufferBinding>,
    /// The `Commands<E>` parameter.
    pub queue: Option<CommandsBinding>,
    /// `[Changed]` columns (component, field): the job visits only pages where one changed (M4d).
    pub changed: Vec<(u32, u16)>,
    /// The `WorldCommands` parameter: (param, segment words per slot) (M4d).
    pub world: Option<(String, u32)>,
    /// `Region_<domain>` parameters: (param, domain, snapshot column count) (M6a).
    pub regions: Vec<(String, u32, usize)>,
}

impl Job {
    /// Jobs that need the fabric view (`fw`, `fshift`, `fgen`, `fepoch`): `Lookup<C>`,
    /// `RWLookup<C>` or `[Handle]`.
    pub fn needs_fabric_view(&self) -> bool {
        !self.lookups.is_empty() || !self.rw_lookups.is_empty() || self.decl.uses_handle()
    }
}

/// An `CommandBuffer<E>` parameter: command type, commands per slot and the command struct's C layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferBinding {
    pub param: String,
    pub command: u32,
    pub per_slot: u32,
    pub layout: CommandLayout,
}

/// An `Commands<E>` parameter of a keyed command type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandsBinding {
    pub param: String,
    pub command: u32,
    pub layout: CommandLayout,
}

/// C layout (`-fvk-use-c-layout`) of an command's generated struct: what an `CommandBuffer<E>` segment
/// holds per command. Fields are aligned to their scalar size; the stride to the largest one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLayout {
    pub stride: usize,
    /// (field name, byte offset, byte size) in schema order.
    pub fields: Vec<(String, usize, usize)>,
    /// Byte offset of the key (`InstanceRef`) field of keyed commands.
    pub key: Option<usize>,
}

impl CommandLayout {
    pub fn of(schema: &Schema, c: u32) -> CommandLayout {
        let cd = schema.component(c);
        let (mut off, mut align) = (0usize, 1usize);
        let mut fields = Vec::new();
        for i in 0..cd.field_count as u32 {
            let f = schema.component_field(c, i);
            let a = Scalar::from_u8(f.scalar).map_or(1, |s| s.size());
            off = off.next_multiple_of(a);
            align = align.max(a);
            fields.push((schema.field_name(&f).to_string(), off, f.size as usize));
            off += f.size as usize;
        }
        let key = schema.command_key(c).map(|k| fields[k as usize].1);
        CommandLayout { stride: off.next_multiple_of(align).max(1), fields, key }
    }
    /// Byte offset and size of field `name`.
    pub fn field(&self, name: &str) -> Option<(usize, usize)> {
        self.fields.iter().find(|f| f.0 == name).map(|f| (f.1, f.2))
    }
}

/// A `Lookup<C>` parameter resolved to its component: the job reads every field of C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupBinding {
    pub param: String,
    pub comp: u32,
    pub field_count: u16,
}

impl Job {
    pub fn name(&self) -> &str {
        &self.decl.name
    }
    /// Components a slot must have: column components plus `[With]`.
    pub fn required(&self) -> impl Iterator<Item = u32> + '_ {
        self.column_comps.iter().copied().chain(self.with.iter().copied().filter(|c| !self.column_comps.contains(c)))
    }
}

/// A pattern that stores `comp` with several elements per instance: (pattern, "LinearN" or
/// "LookupN").
fn multi_pattern<'a>(schema: &Schema<'a>, comp: u32) -> Option<(&'a str, &'static str)> {
    (1..schema.pattern_count() as u16).find_map(|p| match schema.pattern_entry(p, comp) {
        Some(e) if e.is_list() => Some((schema.pattern_name(p), "LookupN")),
        Some(e) if e.repeat() > 1 || e.counted() => Some((schema.pattern_name(p), "LinearN")),
        _ => None,
    })
}

fn resolve(schema: &Schema, mut d: JobDecl) -> Result<Job, String> {
    let job = d.name.clone();
    let job = &job;
    let mut columns = Vec::new();
    for c in &mut d.columns {
        let (comp, idx) = schema.find_field(&c.path).ok_or_else(|| format!("job {job}: unknown field \"{}\"", c.path))?;
        let f = schema.component_field(comp, idx);
        let s = Scalar::from_u8(f.scalar).ok_or("bad scalar in schema")?;
        let want = field_type_spelling(s, f.lanes);
        if c.span {
            // reflection spells the element type in full; compare without spaces
            if c.ty != want.replace(' ', "") {
                return Err(format!("job {job}: \"{}\" is {want} in the schema, but the span holds {}", c.path, c.ty));
            }
            c.ty = want;
            c.size = f.size as usize;
        } else {
            if c.ty != want || c.size != f.size as usize {
                return Err(format!("job {job}: \"{}\" is {want} in the schema, but the parameter is {}", c.path, c.ty));
            }
            if let Some((p, kind)) = multi_pattern(schema, comp) {
                return Err(format!(
                    "job {job}: \"{}\" is {kind} in pattern \"{p}\"; bind it with [Span(\"{}\")] Span<{want}>",
                    c.path, c.path
                ));
            }
        }
        columns.push(ColumnBinding { comp, field: idx as u16, size: c.size, access: c.access });
    }
    for p in &d.params {
        if let ParamKind::Component { ty, fields } = &p.kind {
            let comp = d.columns.get(fields.first().map(|f| f.1).unwrap_or(0)).map(|c| c.component()).unwrap_or("");
            if ty != comp {
                return Err(format!(
                    "job {job}: [Component(\"{comp}\")] parameter {} must have type {comp} (schema.slang), not {ty}",
                    p.name
                ));
            }
            let cid = schema.find_component(comp).ok_or_else(|| format!("job {job}: unknown component {comp}"))?;
            if fields.len() != schema.component(cid).field_count as usize {
                return Err(format!("job {job}: parameter {} does not cover all fields of {comp}", p.name));
            }
        }
    }
    let ids = |names: &[String], what: &str| -> Result<Vec<u32>, String> {
        names.iter().map(|n| schema.find_component(n).ok_or_else(|| format!("job {job}: unknown component \"{n}\" in [{what}]"))).collect()
    };
    let column_comps = ids(&d.column_components(), "Field/Component")?;
    let with = ids(&d.with, "With")?;
    let without = ids(&d.without, "Without")?;
    if let Some(c) = without.iter().find(|c| column_comps.contains(c) || with.contains(c)) {
        return Err(format!("job {job}: component {} is both required and excluded", schema.component_name(*c)));
    }
    let mut lookups = Vec::new();
    for (param, name) in d.lookups() {
        let comp =
            schema.find_component(&name).ok_or_else(|| format!("job {job}: unknown component \"{name}\" in Lookup<{name}> {param}"))?;
        let field_count = schema.component(comp).field_count;
        if comp == CORE_GENERATION || comp == CORE_PATTERN || field_count == 0 {
            return Err(format!("job {job}: Lookup<{name}> needs a component with fields"));
        }
        // a job never reads by handle what its own batches write (spec 02 §1.2)
        if let Some(c) = columns.iter().find(|c| c.comp == comp && c.access.writes()) {
            let path = &d.columns[columns.iter().position(|x| x == c).unwrap()].path;
            return Err(format!("job {job}: Lookup<{name}> {param} reads {name}, which the job writes ({path})"));
        }
        if lookups.iter().any(|l: &LookupBinding| l.comp == comp) {
            return Err(format!("job {job}: Lookup<{name}> bound twice"));
        }
        if let Some((p, kind)) = multi_pattern(schema, comp) {
            return Err(format!("job {job}: Lookup<{name}>: {name} is {kind} in pattern \"{p}\" (not supported by Lookup yet)"));
        }
        lookups.push(LookupBinding { param, comp, field_count });
    }
    // commands are not components: no columns, filters or lookups on them
    for &c in column_comps.iter().chain(&with).chain(&without).chain(lookups.iter().map(|l| &l.comp)) {
        if schema.is_command(c) {
            return Err(format!("job {job}: {} is an command type; use CommandBuffer<{0}> or Commands<{0}>", schema.component_name(c)));
        }
    }
    let command = |name: &str, param: &str, what: &str| -> Result<u32, String> {
        let c =
            schema.find_component(name).ok_or_else(|| format!("job {job}: unknown command type \"{name}\" in {what}<{name}> {param}"))?;
        if !schema.is_command(c) {
            return Err(format!("job {job}: {what}<{name}> {param}: {name} is a component, not an command type"));
        }
        Ok(c)
    };
    let mut buffers = Vec::new();
    for (param, name, per_slot) in d.buffers() {
        let c = command(&name, &param, "CommandBuffer")?;
        if buffers.iter().any(|e: &BufferBinding| e.command == c) {
            return Err(format!("job {job}: CommandBuffer<{name}> bound twice"));
        }
        buffers.push(BufferBinding { param, command: c, per_slot, layout: CommandLayout::of(schema, c) });
    }
    let queue = match d.queue() {
        Some((param, name)) => {
            let c = command(&name, &param, "Commands")?;
            if schema.command_key(c).is_none() {
                return Err(format!("job {job}: Commands<{name}> {param}: {name} has no key field (schema `key: \"...\"`)"));
            }
            Some(CommandsBinding { param, command: c, layout: CommandLayout::of(schema, c) })
        }
        None => None,
    };
    let mut changed = Vec::new();
    for path in &d.changed {
        let (comp_name, field) = path.split_once('.').map_or((path.as_str(), None), |(c, f)| (c, Some(f)));
        let comp =
            schema.find_component(comp_name).ok_or_else(|| format!("job {job}: [Changed(\"{path}\")] names an unknown component"))?;
        if schema.is_command(comp) || schema.component(comp).field_count == 0 {
            return Err(format!("job {job}: [Changed(\"{path}\")] needs a component with fields"));
        }
        match field {
            Some(_) => {
                let (_, i) = schema.find_field(path).ok_or_else(|| format!("job {job}: [Changed(\"{path}\")] names an unknown field"))?;
                changed.push((comp, i as u16));
            }
            None => changed.extend((0..schema.component(comp).field_count).map(|i| (comp, i))),
        }
    }
    changed.sort();
    changed.dedup();
    let world = d.world().map(|(param, per_slot)| {
        // largest record: header (4 words) + the largest component value
        let max = (0..schema.component_count())
            .filter(|&c| c != CORE_GENERATION && c != CORE_PATTERN && !schema.is_command(c))
            .map(|c| CommandLayout::of(schema, c).stride.div_ceil(4) as u32)
            .max()
            .unwrap_or(0);
        let words = d.params.iter().find_map(|p| match p.kind {
            ParamKind::World { words, .. } => words,
            _ => None,
        });
        (param, per_slot * (4 + words.unwrap_or(max)))
    });
    let mut regions = Vec::new();
    for (param, dname) in d.regions() {
        let dom = schema.find_domain(&dname).ok_or_else(|| format!("job {job}: Region_{dname} {param}: no spatial domain \"{dname}\""))?;
        if regions.iter().any(|r: &(String, u32, usize)| r.1 == dom) {
            return Err(format!("job {job}: Region_{dname} bound twice"));
        }
        let fields = domain_fields(schema, dom);
        let types = fields
            .iter()
            .map(|&(c, f)| {
                let fd = schema.component_field(c, f as u32);
                field_type_spelling(Scalar::from_u8(fd.scalar).unwrap_or(Scalar::F32), fd.lanes)
            })
            .collect();
        d.region_types.push((param.clone(), types));
        regions.push((param, dom, fields.len()));
    }
    // [Colored] + RWLookup<C> (spec 08 §4.2)
    let mut colored = Vec::new();
    for path in &d.colored {
        let (c, i) = schema.find_field(path).ok_or_else(|| format!("job {job}: [Colored(\"{path}\")] names an unknown field"))?;
        let fd = schema.component_field(c, i);
        if Scalar::from_u8(fd.scalar) != Some(Scalar::U64) || fd.lanes != 1 {
            return Err(format!("job {job}: [Colored(\"{path}\")] must name an InstanceRef field"));
        }
        if !column_comps.contains(&c) && !with.contains(&c) {
            return Err(format!(
                "job {job}: [Colored(\"{path}\")]: the job's instances must have {} (a column or [With])",
                schema.component_name(c)
            ));
        }
        colored.push((c, i as u16));
    }
    let mut rw_lookups = Vec::new();
    for (param, name) in d.rw_lookups() {
        let comp =
            schema.find_component(&name).ok_or_else(|| format!("job {job}: unknown component \"{name}\" in RWLookup<{name}> {param}"))?;
        let field_count = schema.component(comp).field_count;
        if comp == CORE_GENERATION || comp == CORE_PATTERN || field_count == 0 || schema.is_command(comp) {
            return Err(format!("job {job}: RWLookup<{name}> needs a component with fields"));
        }
        if colored.is_empty() {
            return Err(format!(
                "job {job}: RWLookup<{name}> {param} writes other instances; the job needs [Colored(\"...\")] naming the InstanceRef fields it writes through (spec 08 §4.2)"
            ));
        }
        // concurrent stores of one color must never share a 32-bit word
        for f in 0..field_count {
            let fd = schema.component_field(comp, f as u32);
            if Scalar::from_u8(fd.scalar).is_none_or(|s| s.size() < 4) {
                return Err(format!("job {job}: RWLookup<{name}>: field {} is narrower than 32 bits", schema.field_name(&fd)));
            }
        }
        if column_comps.contains(&comp)
            || lookups.iter().any(|l: &LookupBinding| l.comp == comp)
            || rw_lookups.iter().any(|l: &LookupBinding| l.comp == comp)
        {
            return Err(format!("job {job}: RWLookup<{name}>: {name} is bound twice (columns, Lookup or RWLookup)"));
        }
        if let Some((p, kind)) = multi_pattern(schema, comp) {
            return Err(format!("job {job}: RWLookup<{name}>: {name} is {kind} in pattern \"{p}\" (not supported)"));
        }
        rw_lookups.push(LookupBinding { param, comp, field_count });
    }
    if !colored.is_empty() && rw_lookups.is_empty() {
        return Err(format!("job {job}: [Colored] without an RWLookup<C> parameter"));
    }
    if !colored.is_empty() && queue.is_some() {
        return Err(format!("job {job}: [Colored] jobs cannot take Commands<E>"));
    }
    Ok(Job { decl: d, columns, column_comps, with, without, lookups, rw_lookups, colored, buffers, queue, changed, world, regions })
}

// ---------------------------------------------------------------------------------------------
// Build
// ---------------------------------------------------------------------------------------------
pub struct BuildOptions {
    /// Working directory for generated sources, object, DLL and reflection.
    pub out_dir: PathBuf,
    /// User job modules (`.slang`); compiled together as one module.
    pub job_files: Vec<PathBuf>,
    /// LLVM target features, e.g. `host_cpu_features()`.
    pub cpu_features: Option<String>,
}

/// What the glue needs to build a spatial domain's index (M6a).
#[derive(Debug, Clone)]
pub struct DomainInfo {
    pub domain: u32,
    pub name: String,
    pub dims: u8,
    pub min: [f32; 3],
    pub cell_size: f32,
    pub cells: [u32; 3],
    /// Snapshot columns (`domain_fields`): (component, field, element size); the key first.
    pub fields: Vec<(u32, u16, usize)>,
    /// Patterns indexed in the domain.
    pub patterns: Vec<u16>,
    /// Dense cell directory entries (`dense_cells`; 0 = binary search only).
    pub dense: u32,
}

#[derive(Clone)]
pub struct JobModule {
    pub jobs: Vec<Job>,
    pub domains: Vec<DomainInfo>,
    /// (command id, name) of every command type in the schema.
    pub command_names: Vec<(u32, String)>,
    pub dll: PathBuf,
    pub entries: BTreeMap<String, EntryLayout>,
    pub reflect_ms: f64,
    pub compile_ms: f64,
}

impl JobModule {
    pub fn job(&self, name: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.decl.name == name)
    }
}

pub fn build_jobs(schema: &Schema, opts: &BuildOptions) -> Result<JobModule, String> {
    std::fs::create_dir_all(&opts.out_dir).map_err(|e| format!("{}: {e}", opts.out_dir.display()))?;
    std::fs::write(opts.out_dir.join("schema.slang"), schema_module(schema)?).map_err(|e| e.to_string())?;

    let mut search = vec![engine_slang_dir(), opts.out_dir.clone()];
    for f in &opts.job_files {
        if let Some(dir) = f.parent() {
            let dir = dir.to_path_buf();
            if !search.contains(&dir) {
                search.push(dir);
            }
        }
    }
    let to_str = |p: &Path| p.to_string_lossy().into_owned();
    let search_s: Vec<String> = search.iter().map(|p| to_str(p)).collect();
    let files_s: Vec<String> = opts.job_files.iter().map(|p| to_str(p)).collect();

    let t = Instant::now();
    let decls = discover::discover(
        &search_s.iter().map(String::as_str).collect::<Vec<_>>(),
        &files_s.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let mut jobs = Vec::new();
    let mut errs = Vec::new();
    for d in decls {
        if jobs.iter().any(|j: &Job| j.decl.name == d.name) {
            errs.push(format!("duplicate job name \"{}\"", d.name));
            continue;
        }
        match resolve(schema, d) {
            Ok(j) => jobs.push(j),
            Err(e) => errs.push(e),
        }
    }
    if !errs.is_empty() {
        return Err(errs.join("\n"));
    }
    let reflect_ms = t.elapsed().as_secs_f64() * 1e3;

    let t = Instant::now();
    let decls: Vec<JobDecl> = jobs.iter().map(|j| j.decl.clone()).collect();
    let generated = codegen::generate(&decls, &["fabric", "schema"]);
    let c = compile::compile(&search, &opts.job_files, &generated, &opts.out_dir, opts.cpu_features.as_deref())?;
    let compile_ms = t.elapsed().as_secs_f64() * 1e3;
    let command_names =
        (0..schema.component_count()).filter(|&c| schema.is_command(c)).map(|c| (c, schema.component_name(c).to_string())).collect();
    let domains = (0..schema.domain_count())
        .map(|d| {
            let dd = schema.domain(d);
            DomainInfo {
                domain: d,
                name: schema.domain_name(d).to_string(),
                dims: dd.dims,
                min: dd.min,
                cell_size: dd.cell_size,
                cells: [dd.cells(0), dd.cells(1), if dd.dims == 3 { dd.cells(2) } else { 1 }],
                fields: domain_fields(schema, d)
                    .into_iter()
                    .map(|(c, f)| (c, f, schema.component_field(c, f as u32).size as usize))
                    .collect(),
                patterns: (1..schema.pattern_count() as u16).filter(|&p| schema.pattern_domain(p) == Some(d)).collect(),
                dense: dense_cells(&dd),
            }
        })
        .collect();
    Ok(JobModule { jobs, domains, command_names, dll: c.dll, entries: c.entries, reflect_ms, compile_ms })
}
