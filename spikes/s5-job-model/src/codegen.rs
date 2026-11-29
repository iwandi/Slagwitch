//! Generates the CPU batch entry points for every job and access strategy (spec 02 §2.3):
//!   [noinline] <job>__<S>__batch(columns..., extras..., uniforms..., count, id_start)  - the loop
//!   [shader("compute")][numthreads(1,1,1)] <job>__<S>(uniform ...)                     - the entry
//! All strategies live in one module with unique entry names.
use crate::jobs::{JobDecl, ParamKind};
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strategy {
    Direct,
    Masked,
    Indexed,
}
pub const STRATEGIES: [Strategy; 3] = [Strategy::Direct, Strategy::Masked, Strategy::Indexed];

pub fn entry_name(job: &JobDecl, s: Strategy) -> String {
    format!("{}__{s:?}", job.func)
}

/// (type, name) of every argument, in order. Names are the binding contract with the glue:
/// c<k> = column k, mask, x<j> = index for column component j, ids, u_<param>, count, id_start.
pub fn arguments(job: &JobDecl, s: Strategy) -> Vec<(String, String)> {
    let mut a = Vec::new();
    for (k, c) in job.columns.iter().enumerate() {
        let buf = if c.access.writes() { "RWStructuredBuffer" } else { "StructuredBuffer" };
        a.push((format!("{buf}<{}>", c.ty), format!("c{k}")));
    }
    match s {
        Strategy::Direct => {}
        Strategy::Masked => a.push(("StructuredBuffer<uint>".into(), "mask".into())),
        Strategy::Indexed => {
            for j in 0..job.column_components().len() {
                a.push(("StructuredBuffer<uint>".into(), format!("x{j}")));
            }
            if job.uses_instance_id() {
                a.push(("StructuredBuffer<uint>".into(), "ids".into()));
            }
        }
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
            ParamKind::Uniform { .. } => call.push(format!("u_{}", p.name)),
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
    out
}
