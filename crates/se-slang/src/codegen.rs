//! Generates the CPU batch entry points for every job and access strategy (spec 02 §2.3):
//!   [noinline] <job>__<S>__batch(columns..., extras..., uniforms..., count, id_start)  - the loop
//!   [shader("compute")][numthreads(1,1,1)] <job>__<S>(uniform ...)                     - the entry
//! All strategies live in one module with unique entry names.
use crate::discover::{JobDecl, ParamKind, Variant};
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strategy {
    Direct,
    Masked,
    Indexed,
}
pub const STRATEGIES: [Strategy; 3] = [Strategy::Direct, Strategy::Masked, Strategy::Indexed];

/// Slang element types of a Region parameter's snapshot columns (set by `se_slang::resolve`).
fn region_types(job: &JobDecl, param: &str) -> Vec<String> {
    job.region_types.iter().find(|(p, _)| p == param).map(|(_, t)| t.clone()).unwrap_or_default()
}

pub fn entry_name(job: &JobDecl, s: Strategy) -> String {
    match job.variant {
        Variant::Job => format!("{}__{s:?}", job.func),
        Variant::Animator => format!("{}__anim__{s:?}", job.func),
    }
}

/// (type, name) of every argument, in order. Names are the binding contract with the glue:
/// c<k> = column k, mask, x<j> = index for column component j, ids, u_<param>, count, id_start.
/// Jobs with `Lookup<C>` parameters also take the arena words `fw`, the block shift `fshift`,
/// the core generation stream's L1 block `fgen`, and `l_<param>`, the L1 block of C.
/// `CommandBuffer<E>` parameters take the batch's record segment `b_<param>`, its counter `bn_<param>` and
/// capacity `bc_<param>`; an `Commands<E>` takes the sorted command stream `q_<param>` and per-slot
/// first command `qf_<param>` and command count `qc_<param>`.
pub fn arguments(job: &JobDecl, s: Strategy) -> Vec<(String, String)> {
    let mut a = Vec::new();
    for (k, c) in job.columns.iter().enumerate() {
        let buf = if c.access.writes() { "RWStructuredBuffer" } else { "StructuredBuffer" };
        a.push((format!("{buf}<{}>", c.ty), format!("c{k}")));
        if c.span {
            // elements per instance, the `used` column (counted LinearN) and whether it exists
            a.push(("uint".into(), format!("sn{k}")));
            a.push(("StructuredBuffer<uint8_t>".into(), format!("su{k}")));
            // 0: fixed, 1: counted LinearN, 2: LookupN list (`sr`: start, len | cap << 16 per key)
            a.push(("uint".into(), format!("sc{k}")));
            a.push(("StructuredBuffer<uint>".into(), format!("sr{k}")));
        }
    }
    match s {
        Strategy::Direct => {}
        Strategy::Masked => a.push(("StructuredBuffer<uint>".into(), "mask".into())),
        Strategy::Indexed => {
            for j in 0..job.column_components().len() {
                a.push(("StructuredBuffer<uint>".into(), format!("x{j}")));
            }
            if job.needs_ids() {
                a.push(("StructuredBuffer<uint>".into(), "ids".into()));
            }
        }
    }
    let lookups = job.lookups();
    let rw = job.rw_lookups();
    if !lookups.is_empty() || !rw.is_empty() || job.uses_handle() || !job.assets().is_empty() {
        a.push(("StructuredBuffer<uint>".into(), "fw".into()));
        a.push(("uint".into(), "fshift".into()));
        a.push(("uint".into(), "fgen".into()));
        // per lookup: the L1 block of C and C's structural epoch (resolved references, 08 §4.3)
        for (name, _) in &lookups {
            a.push(("uint".into(), format!("l_{name}")));
            a.push(("uint".into(), format!("e_{name}")));
        }
    }
    if !rw.is_empty() {
        a.push(("RWStructuredBuffer<uint>".into(), "fwr".into()));
        for (name, _) in &rw {
            a.push(("uint".into(), format!("l_{name}")));
            a.push(("uint".into(), format!("e_{name}")));
        }
    }
    for (name, command, _) in job.buffers() {
        a.push((format!("RWStructuredBuffer<{command}>"), format!("b_{name}")));
        a.push(("RWStructuredBuffer<uint>".into(), format!("bn_{name}")));
        a.push(("uint".into(), format!("bc_{name}")));
    }
    for p in &job.params {
        if let ParamKind::Region { domain } = &p.kind {
            let n = &p.name;
            a.push(("StructuredBuffer<uint4>".into(), format!("rg_{n}")));
            a.push(("StructuredBuffer<uint2>".into(), format!("rgd_{n}")));
            a.push(("StructuredBuffer<uint>".into(), format!("rgi_{n}")));
            for (i, t) in region_types(job, n).iter().enumerate() {
                a.push((format!("StructuredBuffer<{t}>"), format!("rgc{i}_{n}")));
            }
            a.push(("uint".into(), format!("rgn_{n}")));
            a.push(("uint".into(), format!("rgdn_{n}")));
            a.push(("uint".into(), format!("rgne_{n}")));
            let _ = domain;
        }
    }
    if let Some((name, _)) = job.world() {
        a.push(("RWStructuredBuffer<uint>".into(), format!("w_{name}")));
        a.push(("RWStructuredBuffer<uint>".into(), format!("wn_{name}")));
        a.push(("uint".into(), format!("wc_{name}")));
    }
    if let Some((name, command)) = job.queue() {
        a.push((format!("StructuredBuffer<{command}>"), format!("q_{name}")));
        a.push(("StructuredBuffer<uint>".into(), format!("qf_{name}")));
        a.push(("StructuredBuffer<uint>".into(), format!("qc_{name}")));
    }
    // Asset<T> (A0): the asset type's index block (read through the arena words `fw`)
    for (name, _) in job.assets() {
        a.push(("uint".into(), format!("ax_{name}")));
    }
    for p in &job.params {
        if let ParamKind::Uniform { ty } = &p.kind {
            a.push((ty.clone(), format!("u_{}", p.name)));
        }
    }
    a.push(("uint".into(), "count".into()));
    a.push(("uint".into(), "id_start".into()));
    a
}

fn batch(out: &mut String, job: &JobDecl, s: Strategy) {
    let args = arguments(job, s);
    let comps = job.column_components();
    let slot = |k: usize| -> String {
        match s {
            Strategy::Indexed => {
                let j = comps.iter().position(|c| c == job.columns[k].component()).unwrap();
                format!("s{j}")
            }
            _ => "i".into(),
        }
    };
    let sig: Vec<String> = args.iter().map(|(t, n)| format!("{t} {n}")).collect();
    writeln!(out, "[noinline]\nvoid {}__batch({})\n{{", entry_name(job, s), sig.join(", ")).unwrap();
    for (name, comp) in job.lookups() {
        writeln!(out, "    Lookup<{comp}> a_{name} = Lookup<{comp}>(fw, fshift, fgen, e_{name}, l_{name});").unwrap();
    }
    for (name, comp) in job.rw_lookups() {
        writeln!(out, "    RWLookup<{comp}> a_{name} = RWLookup<{comp}>(fw, fwr, fshift, fgen, e_{name}, l_{name});").unwrap();
    }
    if let Some((name, _)) = job.world() {
        writeln!(out, "    WorldCommands a_{name} = WorldCommands(w_{name}, wn_{name}, wc_{name});").unwrap();
    }
    for p in &job.params {
        if let ParamKind::Region { domain } = &p.kind {
            let n = &p.name;
            let cols: Vec<String> = (0..region_types(job, n).len()).map(|i| format!("rgc{i}_{n}")).collect();
            writeln!(
                out,
                "    Region_{domain} a_{n} = Region_{domain}(rg_{n}, rgd_{n}, rgi_{n}, {}, rgn_{n}, rgdn_{n}, rgne_{n});",
                cols.join(", ")
            )
            .unwrap();
        }
    }
    for (name, command, _) in job.buffers() {
        writeln!(out, "    CommandBuffer<{command}> a_{name} = CommandBuffer<{command}>(b_{name}, bn_{name}, bc_{name});").unwrap();
    }
    for (name, ty) in job.assets() {
        writeln!(out, "    Asset<{ty}> a_{name} = Asset<{ty}>(fw, fshift, ax_{name});").unwrap();
    }
    // scope singletons (spec 10 §7.2): the hidden Lookup and the host's ScopeTable uniform
    for p in &job.params {
        if let ParamKind::Scope { ty, lookup, table } = &p.kind {
            writeln!(out, "    {ty} a_{} = {ty}(a_{lookup}, u_{table});", p.name).unwrap();
        }
    }
    writeln!(out, "    for (uint i = 0; i < count; ++i)\n    {{").unwrap();
    match s {
        Strategy::Masked => writeln!(out, "        if (((mask[i >> 5] >> (i & 31u)) & 1u) == 0u) continue;").unwrap(),
        Strategy::Indexed => {
            for j in 0..comps.len() {
                writeln!(out, "        uint s{j} = x{j}[i];").unwrap();
            }
        }
        Strategy::Direct => {}
    }
    let mut call = Vec::new();
    let mut store = Vec::new();
    for p in &job.params {
        let v = format!("a_{}", p.name);
        let n0 = call.len();
        match &p.kind {
            ParamKind::Field { col } => {
                let c = &job.columns[*col];
                if c.access.reads() {
                    writeln!(out, "        {} {v} = c{col}[{}];", c.ty, slot(*col)).unwrap();
                } else {
                    writeln!(out, "        {} {v};", c.ty).unwrap();
                }
                if c.access.writes() {
                    store.push(format!("c{col}[{}] = {v};", slot(*col)));
                }
                call.push(v);
            }
            ParamKind::Component { ty, fields } => {
                writeln!(out, "        {ty} {v};").unwrap();
                for (f, col) in fields {
                    let c = &job.columns[*col];
                    if c.access.reads() {
                        writeln!(out, "        {v}.{f} = c{col}[{}];", slot(*col)).unwrap();
                    }
                    if c.access.writes() {
                        store.push(format!("c{col}[{}] = {v}.{f};", slot(*col)));
                    }
                }
                call.push(v);
            }
            ParamKind::InstanceId => {
                let id = if s == Strategy::Indexed { "ids[i]" } else { "id_start + i" };
                writeln!(out, "        uint {v} = {id};").unwrap();
                call.push(v);
            }
            ParamKind::Lookup { .. }
            | ParamKind::RwLookup { .. }
            | ParamKind::Record { .. }
            | ParamKind::World { .. }
            | ParamKind::Asset { .. }
            | ParamKind::Region { .. } => call.push(v),
            ParamKind::Span { col } => {
                let c = &job.columns[*col];
                let (s, k) = (slot(*col), col);
                let ty = if c.access.writes() { "RWSpan" } else { "Span" };
                let n = &p.name;
                writeln!(out, "        uint f_{n} = {s} * sn{k};").unwrap();
                writeln!(out, "        uint n_{n} = sn{k};").unwrap();
                writeln!(out, "        uint m_{n} = sn{k};").unwrap();
                writeln!(out, "        if (sc{k} == 1u) n_{n} = uint(su{k}[{s}]);").unwrap();
                writeln!(
                    out,
                    "        if (sc{k} == 2u) {{ f_{n} = sr{k}[2u * {s}]; n_{n} = sr{k}[2u * {s} + 1u] & 0xFFFFu; m_{n} = n_{n}; }}"
                )
                .unwrap();
                writeln!(out, "        {ty}<{}> {v} = {ty}<{}>(c{k}, f_{n}, n_{n}, m_{n});", c.ty, c.ty).unwrap();
                call.push(v);
            }
            ParamKind::Handle => {
                let id = if s == Strategy::Indexed { "ids[i]" } else { "id_start + i" };
                writeln!(out, "        uint64_t {v} = fab_handle(fw, fshift, fgen, {id});").unwrap();
                call.push(v);
            }
            ParamKind::Queue { command, contributions } => {
                let n = &p.name;
                let ty = if *contributions { "Contributions" } else { "Commands" };
                writeln!(out, "        {ty}<{command}> {v} = {ty}<{command}>(q_{n}, qf_{n}[i], qc_{n}[i]);").unwrap();
                call.push(v);
            }
            ParamKind::Animate { command, channel, animator, clips, frame, events } => {
                // the animator path (spec 09 §4.2): advance and sample, one contribution
                let ev = match events {
                    Some((buf, me)) => format!(", a_{buf}, a_{me}"),
                    None => String::new(),
                };
                writeln!(out, "        {command} c_{} = anim_animator_{channel}(a_{animator}, a_{clips}, u_{frame}{ev});", p.name).unwrap();
                writeln!(out, "        Contributions<{command}> {v} = Contributions<{command}>(c_{});", p.name).unwrap();
                call.push(v);
            }
            ParamKind::Uniform { .. } => call.push(format!("u_{}", p.name)),
            ParamKind::Scope { .. } => call.push(v),
            // relations (spec 10 §8.3): built per slot from the hidden field / span and lookup
            ParamKind::Parent { ty, lookup, field } => {
                writeln!(out, "        {ty} {v} = {ty}(a_{lookup}, a_{field});").unwrap();
                call.push(v);
            }
            ParamKind::Children { ty, lookup, span } => {
                writeln!(out, "        {ty} {v} = {ty}(a_{span}, a_{lookup});").unwrap();
                call.push(v);
            }
        }
        // hidden parameters (resolver variants) are bound and loaded, not passed
        if p.hidden {
            call.truncate(n0);
        }
    }

    writeln!(out, "        {}({});", job.func, call.join(", ")).unwrap();
    for st in store {
        writeln!(out, "        {st}").unwrap();
    }
    writeln!(out, "    }}\n}}\n").unwrap();

    let names: Vec<&str> = args.iter().map(|(_, n)| n.as_str()).collect();
    let params: Vec<String> = args.iter().map(|(t, n)| format!("uniform {t} {n}")).collect();
    writeln!(
        out,
        "[shader(\"compute\")]\n[numthreads(1, 1, 1)]\nvoid {name}({})\n{{\n    {name}__batch({});\n}}\n",
        params.join(",\n    "),
        names.join(", "),
        name = entry_name(job, s)
    )
    .unwrap();
}

/// Full generated module source for all jobs and strategies.
pub fn generate(jobs: &[JobDecl], imports: &[&str]) -> String {
    let mut out = String::from("// GENERATED by spike S5 codegen. Do not edit.\n");
    for i in imports {
        writeln!(out, "import {i};").unwrap();
    }
    out.push('\n');
    for job in jobs {
        writeln!(out, "// ---- job {} ({}) ----", job.name, job.func).unwrap();
        for s in STRATEGIES {
            batch(&mut out, job, s);
        }
    }
    if jobs.is_empty() {
        // no CPU jobs (only GPU jobs, spec 12): the library still needs an entry to link
        out.push_str(
            "[shader(\"compute\")]
[numthreads(1, 1, 1)]
void se_no_cpu_jobs() {}
",
        );
    }
    out
}
