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
pub mod gpu;
mod json;
pub mod kernel;

pub use compile::{EntryLayout, ParamLayout};
pub use discover::{Access, JobDecl, ParamKind, Variant};
pub use gpu::{GpuJob, GpuJobSet, GpuUniform};

use discover::{Column, Param};
use ffi::Direction;
use se_fabric::{CORE_GENERATION, CORE_PATTERN, Interp, Scalar, Schema};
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
        if c != CORE_GENERATION && c != CORE_PATTERN && !schema.is_type_only(c) && is_ident(name) {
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
    // field ids for WorldCommands.set (spec 10 §5.1): component << 16 | field index
    for c in 0..schema.component_count() {
        let name = schema.component_name(c);
        if c == CORE_GENERATION || c == CORE_PATTERN || !is_ident(name) {
            continue;
        }
        for i in 0..schema.component(c).field_count as u32 {
            let f = schema.component_field(c, i);
            let fname = schema.field_name(&f);
            if is_ident(fname) {
                writeln!(out, "public static const uint FIELD_{name}_{fname} = {}u;", c << 16 | i).unwrap();
            }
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
        let mut load_c = String::new();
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
                writeln!(load_c, "        {lhs} = {ld}(w, bw, b + {}u);", layout.fields[i as usize].1 + l * ss).unwrap();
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
        writeln!(out, "    public static uint stride() {{ return {}u; }}", layout.stride).unwrap();
        writeln!(
            out,
            "    public static {name} load_c(StructuredBuffer<uint> w, uint bw, uint b)
    {{
        {name} v;
{load_c}        return v;
    }}"
        )
        .unwrap();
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
    for k in 0..schema.channel_count() {
        channel_module(&mut out, schema, k);
    }
    Ok(out)
}

/// Suffix `<Component>_<field>` of a channel's generated names, its field path and Slang type.
fn channel_names(schema: &Schema, k: u32) -> (String, String, String) {
    let ch = schema.channel(k);
    let comp = schema.component_name(ch.comp);
    let fd = schema.component_field(ch.comp, ch.field as u32);
    let fname = schema.field_name(&fd);
    let ty = field_type_spelling(Scalar::from_u8(fd.scalar).unwrap_or(Scalar::U32), fd.lanes);
    (format!("{comp}_{fname}"), format!("{comp}.{fname}"), ty)
}

/// Generated helpers of animation channel `k` (spec 09 §4): the channel's conformance to the
/// generic animation library of fabric.slang (`AnimChannel_<n> : IAnimChannel`, spec 14 S2) and
/// the per-channel names jobs and resolvers call (`anim_sample_<n>`, `anim_animator_<n>`,
/// `anim_track_<n>`, `anim_blend_<n>`, ...). `Anim_<n>`, `AnimKey_<n>`, `Animator_<n>` and
/// `Track_<n>` are generated structs above.
fn channel_module(out: &mut String, schema: &Schema, k: u32) {
    let ch = schema.channel(k);
    let (n, path, ty) = channel_names(schema, k);
    let interp = ch.interp();
    let ev = ch.events();
    writeln!(out, "// ---- animation channel {path} ({interp:?}{}) ----", if ev { ", events" } else { "" }).unwrap();
    writeln!(out, "public static const uint CHANNEL_{n} = {k}u;").unwrap();
    let (mix, fade, arith) = match interp {
        Interp::Linear | Interp::Cubic => ("a + (b - a) * s", "a + (b - a) * s", true),
        Interp::Rotation => ("fab_quat_slerp(a, b, s)", "fab_quat_slerp(a, b, s)", true),
        Interp::Step => ("s < 1.0 ? a : b", "s >= 0.5 ? b : a", false),
    };
    let rot = interp == Interp::Rotation;
    let (add, sub, scale) = if arith { ("a + b", "a - b", "a * s") } else { ("a", "a", "a") };
    let event = if ev { "k.event" } else { "0u" };
    writeln!(out, "public struct AnimChannel_{n} : {}\n{{", if rot { "IAnimRotation" } else { "IAnimChannel" }).unwrap();
    writeln!(out, "    typealias V = {ty};\n    typealias Key = AnimKey_{n};\n    typealias Contribution = Anim_{n};").unwrap();
    writeln!(out, "    static uint channel() {{ return {k}u; }}\n    static bool cubic() {{ return {}; }}", interp == Interp::Cubic)
        .unwrap();
    writeln!(out, "    static float key_t(Key k) {{ return k.t; }}\n    static V key_v(Key k) {{ return k.v; }}\n    static uint key_event(Key k) {{ return {event}; }}").unwrap();
    writeln!(out, "    static V mix(V a, V b, float s) {{ return {mix}; }}\n    static V fade(V a, V b, float s) {{ return {fade}; }}")
        .unwrap();
    writeln!(out, "    static V add(V a, V b) {{ return {add}; }}\n    static V sub(V a, V b) {{ return {sub}; }}\n    static V scale(V a, float s) {{ return {scale}; }}").unwrap();
    writeln!(out, "    static V zero() {{ return Anim_{n}.zero().value; }}").unwrap();
    writeln!(
        out,
        "    static Contribution contribution(uint64_t target, V value, float weight, uint layer, uint mode)\n    {{\n        Anim_{n} c = Anim_{n}.zero();\n        c.target = target;\n        c.value = value;\n        c.weight = weight;\n        c.layer = layer;\n        c.mode = mode;\n        return c;\n    }}"
    )
    .unwrap();
    writeln!(
        out,
        "    static V c_value(Contribution c) {{ return c.value; }}\n    static float c_weight(Contribution c) {{ return c.weight; }}"
    )
    .unwrap();
    writeln!(
        out,
        "    static uint c_layer(Contribution c) {{ return c.layer; }}\n    static uint c_mode(Contribution c) {{ return c.mode; }}"
    )
    .unwrap();
    if rot {
        writeln!(out, "    static float4 quat(V v) {{ return v; }}\n    static V from_quat(float4 q) {{ return q; }}").unwrap();
    }
    writeln!(out, "}};").unwrap();
    let c = format!("AnimChannel_{n}");
    writeln!(out, "public {ty} anim_mix_{n}({ty} a, {ty} b, float s) {{ return {c}.mix(a, b, s); }}").unwrap();
    writeln!(out, "public float anim_length_{n}(Asset<AnimKey_{n}> clips, uint clip) {{ return anim_length<{c}>(clips, clip); }}").unwrap();
    writeln!(
        out,
        "public {ty} anim_sample_{n}(Asset<AnimKey_{n}> clips, uint clip, float at) {{ return anim_sample<{c}>(clips, clip, at); }}"
    )
    .unwrap();
    // the play state shared by animators and tracks, copied in and out of the components
    let fields = ["clip", "time", "speed", "weight", "clock", "wrap"];
    let load = |out: &mut String, v: &str, extra: &[&str]| {
        writeln!(out, "    AnimPlay p;").unwrap();
        for f in fields.iter().chain(extra) {
            writeln!(out, "    p.{f} = {v}.{f};").unwrap();
        }
    };
    let store = |out: &mut String, v: &str, extra: &[&str]| {
        for f in ["clip", "time"].iter().chain(extra) {
            writeln!(out, "    {v}.{f} = p.{f};").unwrap();
        }
    };
    if ev {
        writeln!(out, "// records an AnimEvent for every event key crossed").unwrap();
        writeln!(out, "public void anim_events_{n}(Asset<AnimKey_{n}> clips, AnimCrossing x, uint wrap, uint64_t target, CommandBuffer<AnimEvent> ev)\n{{").unwrap();
        writeln!(out, "    for (uint k = 0u; k < clips.count(x.clip); ++k)\n    {{\n        AnimEvent e;").unwrap();
        writeln!(out, "        if (!anim_event_key<{c}>(clips, x, wrap, k, e.event, e.time))\n            continue;").unwrap();
        writeln!(out, "        e.target = target;\n        e.channel = CHANNEL_{n};\n        ev.record(e);\n    }}\n}}").unwrap();
    }
    let (evp, eva) = if ev { (", CommandBuffer<AnimEvent> ev, uint64_t me", true) } else { ("", false) };
    writeln!(out, "public Anim_{n} anim_animator_{n}(inout Animator_{n} an, Asset<AnimKey_{n}> clips, Frame frame{evp})\n{{").unwrap();
    let crossfade = ["next", "next_time", "fade", "fade_t"];
    load(out, "an", &crossfade);
    writeln!(
        out,
        "    AnimCrossing x;\n    Anim_{n} c = anim_animator<{c}>(p, clips, frame, {}, x);",
        if eva { "me" } else { "INSTANCE_NULL" }
    )
    .unwrap();
    store(out, "an", &crossfade);
    if eva {
        writeln!(out, "    anim_events_{n}(clips, x, an.wrap, me, ev);").unwrap();
    }
    writeln!(out, "    return c;\n}}").unwrap();
    writeln!(out, "public void anim_crossfade_{n}(inout Animator_{n} an, uint clip, float fade)\n{{\n    an.next = clip;\n    an.next_time = 0.0;\n    an.fade = fade;\n    an.fade_t = 0.0;\n}}").unwrap();
    let tp = if ev { ", CommandBuffer<AnimEvent> ev" } else { "" };
    writeln!(
        out,
        "public void anim_track_{n}(inout Track_{n} tr, Asset<AnimKey_{n}> clips, Frame frame, CommandBuffer<Anim_{n}> contribs{tp})\n{{"
    )
    .unwrap();
    load(out, "tr", &[]);
    writeln!(out, "    p.next = ANIM_NONE;\n    AnimCrossing x;\n    Anim_{n} c;\n    bool has = anim_track<{c}>(p, clips, frame, tr.target, tr.layer, tr.mode, c, x);").unwrap();
    store(out, "tr", &[]);
    if ev {
        writeln!(out, "    anim_events_{n}(clips, x, tr.wrap, tr.target, ev);").unwrap();
    }
    writeln!(out, "    if (has)\n        contribs.record(c);\n}}").unwrap();
    let blend = match interp {
        Interp::Linear | Interp::Cubic => "anim_blend_linear",
        Interp::Rotation => "anim_blend_rotation",
        Interp::Step => "anim_blend_step",
    };
    writeln!(out, "public {ty} anim_blend_{n}({ty} base, Contributions<Anim_{n}> c) {{ return {blend}<{c}>(base, c); }}\n").unwrap();
}

/// Generated track sampler jobs (spec 09 §4.2), one per channel whose `Track_<n>` component some
/// pattern stores. Compiled with the project's jobs.
fn track_jobs(schema: &Schema, tracks: &[bool]) -> String {
    let mut out = String::from("// GENERATED animation track samplers (spec 09 §4.2). Do not edit.\nimport fabric;\nimport schema;\n\n");
    for k in 0..schema.channel_count() {
        if !tracks[k as usize] {
            continue;
        }
        let ch = schema.channel(k);
        let (n, path, _) = channel_names(schema, k);
        let (ep, ea) = if ch.events() { (", [PerSlot(2)] CommandBuffer<AnimEvent> events", ", events") } else { ("", "") };
        // one page per batch: track slots are small, so the default batches would leave workers idle
        writeln!(out, "[Job(\"anim.track.{path}\")]\n[Phase(\"{}\")]\n[BatchBytes(4096)]", schema.channel_phase(k)).unwrap();
        writeln!(
            out,
            "void anim_track_job_{n}([Component(\"Track_{n}\")] inout Track_{n} tr, Asset<AnimKey_{n}> clips, Frame frame, [PerSlot(1)] CommandBuffer<Anim_{n}> contribs{ep})\n{{\n    anim_track_{n}(tr, clips, frame, contribs{ea});\n}}\n"
        )
        .unwrap();
    }
    out
}

/// Generated cell jobs (spec 14 S4), one per spatial domain with a `SpatialCell_<domain>`
/// component: phase `spatial` (run by the runtime before an index build that needs fresh cells),
/// the key's row-major cell index into `SpatialCell_<domain>.cell`.
fn spatial_cell_jobs(schema: &Schema) -> Option<String> {
    let mut out = String::from(
        "// GENERATED spatial cell jobs (spec 14 S4). Do not edit.
import fabric;
import schema;

",
    );
    let mut any = false;
    for d in 0..schema.domain_count() {
        let name = schema.domain_name(d);
        if !is_ident(name) || schema.find_component(&format!("SpatialCell_{name}")).is_none() {
            continue;
        }
        let dd = schema.domain(d);
        let key = format!(
            "{}.{}",
            schema.component_name(dd.key_comp),
            schema.field_name(&schema.component_field(dd.key_comp, dd.key_field as u32))
        );
        let n = dd.dims;
        writeln!(
            out,
            "[Job(\"spatial.{name}.cells\")]
[Phase(\"spatial\")]"
        )
        .unwrap();
        writeln!(
            out,
            "void spatial_cells_{name}([Field(\"{key}\")] float{n} key, [Field(\"SpatialCell_{name}.cell\")] out uint64_t cell)
{{
    cell = region_cell<{n}, Domain_{name}>(key);
}}
"
        )
        .unwrap();
        any = true;
    }
    any.then_some(out)
}

/// Channels whose track component some pattern stores: they get a track sampler job, and their
/// resolvers a track path.
fn channel_tracks(schema: &Schema) -> Vec<bool> {
    (0..schema.channel_count())
        .map(|k| {
            let t = schema.channel(k).track;
            (1..schema.pattern_count() as u16).any(|p| schema.pattern_entry(p, t).is_some())
        })
        .collect()
}

/// A resolver (a job taking `Contributions<Anim_<n>>`, spec 09 §4.2) runs as two jobs that call
/// the same function: the animator path under the job's name (the slot's `Animator_<n>` is
/// advanced and sampled into one contribution, no routing) and, if the channel has tracks, the
/// track path `<name>.tracks` (routed contributions, after the animator path). Other jobs pass.
fn resolver_variants(schema: &Schema, d: JobDecl, tracks: &[bool]) -> Result<Vec<JobDecl>, String> {
    let Some(command) = d.contributions() else { return Ok(vec![d]) };
    let job = d.name.clone();
    let c = schema
        .find_component(&command)
        .ok_or_else(|| format!("job {job}: unknown command type \"{command}\" in Contributions<{command}>"))?;
    let k = schema.channel_of_command(c).ok_or_else(|| {
        format!(
            "job {job}: Contributions<{command}>: {command} is not the contribution type of an animation channel (Anim_<Component>_<field>)"
        )
    })?;
    let ch = schema.channel(k);
    let (n, _, _) = channel_names(schema, k);
    let mut a = d.clone();
    a.variant = Variant::Animator;
    let animator = schema.component_name(ch.animator).to_string();
    let mut hidden = Vec::new();
    let mut fields = Vec::new();
    for i in 0..schema.component(ch.animator).field_count as u32 {
        let fd = schema.component_field(ch.animator, i);
        let fname = schema.field_name(&fd);
        let path = format!("{animator}.{fname}");
        if a.columns.iter().any(|c| c.path == path) {
            return Err(format!("job {job}: a resolver may not bind {path}; the glue advances the animator"));
        }
        let ty = field_type_spelling(Scalar::from_u8(fd.scalar).unwrap_or(Scalar::U32), fd.lanes);
        a.columns.push(Column { path, ty, size: fd.size as usize, access: Access::ReadWrite, span: false });
        fields.push((fname.to_string(), a.columns.len() - 1));
    }
    let param = |name: &str, dir: Direction, kind: ParamKind| Param { name: name.into(), dir, kind, hidden: true };
    hidden.push(param("se_anim", Direction::InOut, ParamKind::Component { ty: animator, fields }));
    hidden.push(param("se_clips", Direction::In, ParamKind::Asset { ty: schema.component_name(ch.keys).into() }));
    let frame = match a.params.iter().find(|p| matches!(&p.kind, ParamKind::Uniform { ty } if ty == "Frame")) {
        Some(p) => p.name.clone(),
        None => {
            hidden.push(param("se_frame", Direction::In, ParamKind::Uniform { ty: "Frame".into() }));
            "se_frame".into()
        }
    };
    let events = ch.events().then(|| {
        hidden.push(param("se_me", Direction::In, ParamKind::Handle));
        hidden.push(param("se_events", Direction::In, ParamKind::Record { command: "AnimEvent".into(), per_slot: 2 }));
        ("se_events".to_string(), "se_me".to_string())
    });
    for p in &mut a.params {
        if matches!(p.kind, ParamKind::Queue { contributions: true, .. }) {
            p.kind = ParamKind::Animate {
                command: command.clone(),
                channel: n.clone(),
                animator: "se_anim".into(),
                clips: "se_clips".into(),
                frame: frame.clone(),
                events: events.clone(),
            };
        }
    }
    // hidden parameters first: the animator step reads them
    hidden.append(&mut a.params);
    a.params = hidden;
    let mut out = vec![a];
    if tracks[k as usize] {
        let mut t = d;
        t.name = format!("{job}.tracks");
        t.after.push(job); // tracks layer over the animator's value
        out.push(t);
    }
    Ok(out)
}

/// Every instance an animation channel reaches is covered by exactly one resolver (spec 09 §4.3):
/// for each pattern with the channel's component, and each presence of the optional components
/// that resolver filters name, the resolvers whose filters match. Animators reach the instances
/// that have the channel's animator; tracks (if the channel has any) every instance with the field.
fn check_resolvers(schema: &Schema, jobs: &[Job], tracks: &[bool]) -> Vec<String> {
    let mut errs: Vec<String> = Vec::new();
    for k in 0..schema.channel_count() {
        let ch = schema.channel(k);
        let (n, path, _) = channel_names(schema, k);
        let rs: Vec<(&str, Vec<u32>, Vec<u32>)> = jobs
            .iter()
            .filter(|j| j.decl.variant == Variant::Animator && j.channel == Some(k))
            .map(|j| (j.name(), j.required().filter(|&c| c != ch.animator).collect(), j.without.clone()))
            .collect();
        let mut relevant = vec![ch.comp, ch.animator];
        for (_, r, w) in &rs {
            for &c in r.iter().chain(w) {
                if !relevant.contains(&c) {
                    relevant.push(c);
                }
            }
        }
        for p in 1..schema.pattern_count() as u16 {
            if schema.pattern_entry(p, ch.comp).is_none() {
                continue;
            }
            // per relevant component: always there, never there, or optional (both cases)
            let fixed: Vec<Option<bool>> = relevant
                .iter()
                .map(|&c| match schema.pattern_entry(p, c) {
                    None => Some(false),
                    Some(e) if e.optional() => None,
                    Some(_) => Some(true),
                })
                .collect();
            let free: Vec<usize> = (0..fixed.len()).filter(|&i| fixed[i].is_none()).collect();
            if free.len() > 12 {
                continue;
            }
            for bits in 0..1u32 << free.len() {
                let has = |c: u32| {
                    let i = relevant.iter().position(|&x| x == c).unwrap();
                    fixed[i].unwrap_or_else(|| bits >> free.iter().position(|&f| f == i).unwrap() & 1 == 1)
                };
                if !has(ch.comp) {
                    continue;
                }
                let matching: Vec<&str> =
                    rs.iter().filter(|(_, r, w)| r.iter().all(|&c| has(c)) && !w.iter().any(|&c| has(c))).map(|r| r.0).collect();
                let state: Vec<String> = free
                    .iter()
                    .filter(|&&i| relevant[i] != ch.comp)
                    .map(|&i| format!("{} {}", if has(relevant[i]) { "with" } else { "without" }, schema.component_name(relevant[i])))
                    .collect();
                let state = if state.is_empty() { String::new() } else { format!(" ({})", state.join(", ")) };
                let pname = schema.pattern_name(p);
                let msg = if matching.len() > 1 {
                    format!(
                        "animation channel {path}: resolvers {} all cover pattern \"{pname}\"{state}; give them disjoint [With]/[Without] filters",
                        matching.join(", ")
                    )
                } else if matching.is_empty() && (has(ch.animator) || tracks[k as usize]) {
                    let by = if has(ch.animator) { "its animators" } else { "tracks" };
                    format!(
                        "animation channel {path}: no resolver covers pattern \"{pname}\"{state}, which {by} reach; add a job taking Contributions<Anim_{n}> for it"
                    )
                } else {
                    continue;
                };
                if !errs.contains(&msg) {
                    errs.push(msg);
                }
            }
        }
    }
    errs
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
    // the domain: the generic index (fabric.slang RegionIndex) with its bounds, the snapshot
    // columns beside the key, typed accessors (spec 14 §5, S1)
    let vt = format!("vector<float,{dims}>");
    let lo = (0..3).map(|a| if a < dims { f32_lit(dd.min[a]) } else { "0.0".into() }).collect::<Vec<_>>().join(", ");
    let cells = (0..3).map(|a| if a < dims { dd.cells(a) } else { 1 }.to_string() + "u").collect::<Vec<_>>().join(", ");
    writeln!(out, "// spatial domain {name}: {dims}D, cell {} (M6a/M6b)", dd.cell_size).unwrap();
    // the bounds as compile-time constants: the generic index specializes on them
    writeln!(
        out,
        "public struct Domain_{name} : IDomain\n{{\n    static float3 lo() {{ return float3({lo}); }}\n    static float size() {{ return {}; }}\n    static uint3 dims() {{ return uint3({cells}); }}\n}};",
        f32_lit(dd.cell_size)
    )
    .unwrap();
    writeln!(out, "public typealias Query_{name} = RegionQuery<{dims}, Domain_{name}>;\npublic typealias Nearest_{name} = RegionNearest;")
        .unwrap();
    writeln!(out, "public struct Region_{name}\n{{\n    public RegionIndex<{dims}, Domain_{name}> r;").unwrap();
    for (i, &(c, f)) in fields.iter().enumerate().skip(1) {
        writeln!(out, "    StructuredBuffer<{}> c{i};", ty(c, f)).unwrap();
    }
    let mut args = vec![
        "StructuredBuffer<uint4> cells_".to_string(),
        "StructuredBuffer<uint2> dense_".to_string(),
        "StructuredBuffer<uint> ids_".to_string(),
    ];
    args.extend(fields.iter().enumerate().map(|(i, &(c, f))| format!("StructuredBuffer<{}> c{i}_", ty(c, f))));
    args.extend(["uint ncells_".to_string(), "uint ndense_".to_string(), "uint nentries_".to_string()]);
    writeln!(out, "    public __init({})\n    {{", args.join(", ")).unwrap();
    writeln!(out, "        r = RegionIndex<{dims}, Domain_{name}>(cells_, dense_, ids_, c0_, ncells_, ndense_, nentries_);").unwrap();
    for i in 1..fields.len() {
        writeln!(out, "        c{i} = c{i}_;").unwrap();
    }
    writeln!(out, "    }}").unwrap();
    writeln!(out, "    public uint count() {{ return r.count(); }}\n    public uint id(uint k) {{ return r.id(k); }}").unwrap();
    for (i, &(c, f)) in fields.iter().enumerate() {
        let fname = schema.field_name(&schema.component_field(c, f as u32));
        let get = if i == 0 { "r.key(k)".to_string() } else { format!("c{i}[k]") };
        writeln!(out, "    public {} {}_{fname}(uint k) {{ return {get}; }}", ty(c, f), schema.component_name(c)).unwrap();
    }
    let (cargs, cell) = if dims == 3 { ("uint x, uint y, uint z", "uint3(x, y, z)") } else { ("uint x, uint y", "uint3(x, y, 0u)") };
    writeln!(out, "    public uint64_t index({cargs}) {{ return r.index({cell}); }}").unwrap();
    writeln!(out, "    public uint start(uint64_t i) {{ return r.start(i); }}").unwrap();
    writeln!(out, "    public bool cell({cargs}, out uint first, out uint count) {{ return r.cell({cell}, first, count); }}").unwrap();
    writeln!(out, "    public Query_{name} sphere({vt} center, float radius) {{ return r.sphere(center, radius); }}").unwrap();
    writeln!(out, "    public Query_{name} box({vt} lo, {vt} hi) {{ return r.box(lo, hi); }}").unwrap();
    writeln!(out, "    public Nearest_{name} nearest({vt} center, uint k, float max_radius, uint exclude) {{ return r.nearest(center, k, max_radius, exclude); }}").unwrap();
    writeln!(out, "}};\n").unwrap();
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
    /// `Asset<T>` parameters, parallel to `decl.assets()` (A0).
    pub assets: Vec<AssetBinding>,
    /// Resolvers (spec 09 §4.3): the animation channel whose contributions the job combines.
    pub channel: Option<u32>,
}

/// An `Asset<T>` parameter: the asset type and its C layout (A0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetBinding {
    pub param: String,
    pub asset: u32,
    pub layout: CommandLayout,
}

impl Job {
    /// Jobs that need the fabric view (`fw`, `fshift`, `fgen`, `fepoch`): `Lookup<C>`,
    /// `RWLookup<C>` or `[Handle]`.
    pub fn needs_fabric_view(&self) -> bool {
        !self.lookups.is_empty() || !self.rw_lookups.is_empty() || self.decl.uses_handle() || !self.assets.is_empty()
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
    // commands and assets are not components: no columns, filters or lookups on them
    for &c in column_comps.iter().chain(&with).chain(&without).chain(lookups.iter().map(|l| &l.comp)) {
        if schema.is_command(c) {
            return Err(format!("job {job}: {} is an command type; use CommandBuffer<{0}> or Commands<{0}>", schema.component_name(c)));
        }
        if schema.is_asset(c) {
            return Err(format!("job {job}: {} is an asset type; read it through Asset<{0}>", schema.component_name(c)));
        }
    }
    let mut assets = Vec::new();
    for (param, name) in d.assets() {
        let a = schema
            .find_component(&name)
            .filter(|&c| schema.is_asset(c))
            .ok_or_else(|| format!("job {job}: Asset<{name}> {param}: {name} is not an asset type (schema `assets`)"))?;
        if assets.iter().any(|x: &AssetBinding| x.param == param) {
            return Err(format!("job {job}: Asset parameter {param} bound twice"));
        }
        assets.push(AssetBinding { param, asset: a, layout: CommandLayout::of(schema, a) });
    }
    let channel =
        match d.contributions() {
            Some(name) => {
                let c = schema.find_component(&name).ok_or_else(|| format!("job {job}: unknown command type \"{name}\""))?;
                Some(schema.channel_of_command(c).ok_or_else(|| {
                    format!("job {job}: Contributions<{name}>: {name} is not the contribution type of an animation channel")
                })?)
            }
            None => None,
        };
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
            .filter(|&c| c != CORE_GENERATION && c != CORE_PATTERN && !schema.is_type_only(c))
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
        // RWChildren<C> (spec 10 §8.3) writes the children of the slot's own 1:n list: exclusive,
        // so it needs no coloring
        let from_children = d.params.iter().any(|p| p.hidden && p.name == param && matches!(p.kind, ParamKind::RwLookup { .. }));
        if colored.is_empty() && !from_children {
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
    Ok(Job {
        decl: d,
        columns,
        column_comps,
        with,
        without,
        lookups,
        rw_lookups,
        colored,
        buffers,
        queue,
        changed,
        world,
        regions,
        assets,
        channel,
    })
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
    /// The domain's cell column `SpatialCell_<name>.cell` (component), written by the generated
    /// cell job (spec 14 S4); None for schemas built without it (the glue computes cells then).
    pub cell: Option<u32>,
}

/// An asset type of the schema (A0): the executor keeps one store per type.
#[derive(Debug, Clone)]
pub struct AssetInfo {
    pub asset: u32,
    pub name: String,
    pub layout: CommandLayout,
}

/// An animation channel (A1): the animated field and its clip key asset type.
#[derive(Debug, Clone)]
pub struct ChannelInfo {
    pub channel: u32,
    /// `"Component.field"`.
    pub path: String,
    pub interp: Interp,
    pub events: bool,
    /// The `AnimKey_<n>` asset type and its layout.
    pub keys: u32,
    pub key_layout: CommandLayout,
}

#[derive(Clone)]
pub struct JobModule {
    pub jobs: Vec<Job>,
    /// Every asset type of the schema.
    pub assets: Vec<AssetInfo>,
    pub channels: Vec<ChannelInfo>,
    pub domains: Vec<DomainInfo>,
    /// (command id, name) of every command type in the schema.
    pub command_names: Vec<(u32, String)>,
    pub dll: PathBuf,
    pub entries: BTreeMap<String, EntryLayout>,
    pub reflect_ms: f64,
    pub compile_ms: f64,
    /// `[GpuJob]` jobs (spec 12): run by the renderer, not the executor.
    pub gpu: GpuJobSet,
}

impl JobModule {
    pub fn job(&self, name: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.decl.name == name)
    }
}

pub fn build_jobs(schema: &Schema, opts: &BuildOptions) -> Result<JobModule, String> {
    build_jobs_with(schema, opts, "")
}

/// [`build_jobs`] with `prelude` appended to the generated `schema.slang`: the project's
/// generated gameplay names (tuning rows, templates, relations, spec 10), from `se-schema`.
pub fn build_jobs_with(schema: &Schema, opts: &BuildOptions, prelude: &str) -> Result<JobModule, String> {
    std::fs::create_dir_all(&opts.out_dir).map_err(|e| format!("{}: {e}", opts.out_dir.display()))?;
    let mut module = schema_module(schema)?;
    module.push_str(prelude);
    std::fs::write(opts.out_dir.join("schema.slang"), &module).map_err(|e| e.to_string())?;

    let mut search = vec![engine_slang_dir(), opts.out_dir.clone()];
    for f in &opts.job_files {
        if let Some(dir) = f.parent() {
            let dir = dir.to_path_buf();
            if !search.contains(&dir) {
                search.push(dir);
            }
        }
    }
    // animation track samplers (spec 09 §4.2) compile with the project's jobs
    let tracks = channel_tracks(schema);
    let mut job_files = opts.job_files.clone();
    if tracks.iter().any(|&t| t) {
        let p = opts.out_dir.join("anim_tracks.slang");
        std::fs::write(&p, track_jobs(schema, &tracks)).map_err(|e| e.to_string())?;
        job_files.push(p);
    }
    // the spatial domains' cell jobs (spec 14 S4)
    if let Some(src) = spatial_cell_jobs(schema) {
        let p = opts.out_dir.join("spatial_cells.slang");
        std::fs::write(&p, src).map_err(|e| e.to_string())?;
        job_files.push(p);
    }
    let to_str = |p: &Path| p.to_string_lossy().into_owned();
    let search_s: Vec<String> = search.iter().map(|p| to_str(p)).collect();
    let files_s: Vec<String> = job_files.iter().map(|p| to_str(p)).collect();

    let t = Instant::now();
    let decls = discover::discover(
        &search_s.iter().map(String::as_str).collect::<Vec<_>>(),
        &files_s.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let mut jobs = Vec::new();
    let mut errs = Vec::new();
    // GPU jobs (spec 12 §3) are validated with the schema; they are not CPU entries
    let (gpu_decls, decls): (Vec<JobDecl>, Vec<JobDecl>) = decls.into_iter().partition(|d| d.gpu);
    let mut gpu_resolved = Vec::new();
    for d in &gpu_decls {
        match resolve(schema, d.clone()) {
            Ok(j) => gpu_resolved.push(j.decl),
            Err(e) => errs.push(e),
        }
    }
    for d in decls {
        let variants = match resolver_variants(schema, d, &tracks) {
            Ok(v) => v,
            Err(e) => {
                errs.push(e);
                continue;
            }
        };
        for d in variants {
            if jobs.iter().any(|j: &Job| j.decl.name == d.name) {
                errs.push(format!("duplicate job name \"{}\"", d.name));
                continue;
            }
            match resolve(schema, d) {
                Ok(j) => jobs.push(j),
                Err(e) => errs.push(e),
            }
        }
    }
    // [After("r")] on a resolver means both of its jobs: also after its track path `r.tracks`
    let names: Vec<String> = jobs.iter().map(|j| j.decl.name.clone()).collect();
    for j in &mut jobs {
        let extra: Vec<String> = j
            .decl
            .after
            .iter()
            .map(|a| format!("{a}.tracks"))
            .filter(|t| *t != j.decl.name && names.contains(t) && !j.decl.after.contains(t))
            .collect();
        j.decl.after.extend(extra);
    }
    if errs.is_empty() {
        errs = check_resolvers(schema, &jobs, &tracks);
    }
    let mut gpu = GpuJobSet::default();
    if errs.is_empty() && !gpu_resolved.is_empty() {
        let cpu: Vec<JobDecl> = jobs.iter().map(|j| j.decl.clone()).collect();
        match gpu::describe(schema, &gpu_resolved, &cpu) {
            Ok((gj, resident, mirrored)) => {
                let src = opts.out_dir.join("gpu_jobs.slang");
                std::fs::write(&src, gpu::generate(schema, &gpu_resolved, &gj, &resident)).map_err(|e| e.to_string())?;
                gpu = GpuJobSet {
                    jobs: gj,
                    resident,
                    mirrored,
                    source: src,
                    files: job_files.clone(),
                    search: search.clone(),
                    schema: module.clone(),
                };
            }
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
    let c = compile::compile(&search, &job_files, &generated, &opts.out_dir, opts.cpu_features.as_deref())?;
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
                cell: schema.find_component(&format!("SpatialCell_{}", schema.domain_name(d))),
            }
        })
        .collect();
    let assets = (0..schema.component_count())
        .filter(|&c| schema.is_asset(c))
        .map(|c| AssetInfo { asset: c, name: schema.component_name(c).to_string(), layout: CommandLayout::of(schema, c) })
        .collect();
    let channels = (0..schema.channel_count())
        .map(|k| {
            let ch = schema.channel(k);
            ChannelInfo {
                channel: k,
                path: channel_names(schema, k).1,
                interp: ch.interp(),
                events: ch.events(),
                keys: ch.keys,
                key_layout: CommandLayout::of(schema, ch.keys),
            }
        })
        .collect();
    Ok(JobModule { jobs, assets, channels, domains, command_names, dll: c.dll, entries: c.entries, reflect_ms, compile_ms, gpu })
}
