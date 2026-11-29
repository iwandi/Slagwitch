//! Schema diff and migration planning for config reload (spec 01 §8.3, M5a).
//!
//! `plan_migration` compares the running fabric's schema with a newly compiled one by name
//! (component `aliases` cover renames) and decides per field how the data moves: copied when
//! the type is unchanged, cast or defaulted per the field's `migrate` rule when it changed.
//! Changes that would lose live data the plan cannot carry (a removed pattern with instances,
//! a type change without a rule) are errors: the running state stays as it is.
use crate::config::Migrate;
use crate::{Diagnostic, Project};
use se_fabric::{CORE_GENERATION, CORE_PATTERN, Fabric, FieldMap, MigrationPlan, Scalar, Schema};

/// A planned migration and the human-readable list of what changes.
#[derive(Debug, Clone)]
pub struct Migration {
    pub plan: MigrationPlan,
    pub changes: Vec<String>,
    /// The new schema is byte-identical to the running one: no data migration needed.
    pub identical: bool,
}

fn ty(s: &Schema, c: u32, i: u32) -> (u8, u8) {
    let f = s.component_field(c, i);
    (f.scalar, f.lanes)
}

fn type_name(t: (u8, u8)) -> String {
    let s = match Scalar::from_u8(t.0) {
        Some(Scalar::U8) => "U8",
        Some(Scalar::U16) => "U16",
        Some(Scalar::U32) => "U32",
        Some(Scalar::U64) => "U64",
        Some(Scalar::I8) => "I8",
        Some(Scalar::I16) => "I16",
        Some(Scalar::I32) => "I32",
        Some(Scalar::I64) => "I64",
        Some(Scalar::F16) => "F16",
        Some(Scalar::F32) => "F32",
        Some(Scalar::F64) => "F64",
        Some(Scalar::Bool32) => "Bool32",
        None => "?",
    };
    if t.1 == 1 { s.to_string() } else { format!("{s}x{}", t.1) }
}

fn field_index(s: &Schema, c: u32, name: &str) -> Option<u32> {
    (0..s.component(c).field_count as u32).find(|&i| s.field_name(&s.component_field(c, i)) == name)
}

fn storage(s: &Schema, p: u16, c: u32) -> Option<String> {
    let e = s.pattern_entry(p, c)?;
    let kind = if e.is_list() {
        "LookupN".to_string()
    } else if e.is_lookup() {
        "Lookup1".to_string()
    } else if e.repeat() > 1 || e.counted() {
        format!("LinearN({}{})", e.repeat(), if e.counted() { ", counted" } else { "" })
    } else {
        "Linear1".to_string()
    };
    Some(if e.optional() { format!("optional {kind}") } else { kind })
}

fn kind_name(s: &Schema, c: u32) -> &'static str {
    if s.is_command(c) {
        "command type"
    } else if s.is_asset(c) {
        "asset type"
    } else {
        "component"
    }
}

/// Plans the migration of `old` to the schema `new_schema` compiled from `project`.
pub fn plan_migration(old: &Fabric, project: &Project, new_schema: &[u8]) -> Result<Migration, Vec<Diagnostic>> {
    let os = old.schema();
    let ns = Schema::parse(new_schema).map_err(|e| vec![Diagnostic::new(None, format!("new schema: {e:?}"))])?;
    let identical = os.bytes() == ns.bytes();
    let mut errs = Vec::new();
    let mut changes = Vec::new();
    let mut plan = MigrationPlan::default();
    let cfg_of =
        |name: &str| project.components.iter().find(|d| d.name == name).map(|d| (&d.def.aliases, &d.def.fields, d.file.as_deref()));
    let cmd_of = |name: &str| project.commands.iter().find(|d| d.name == name).map(|d| (&d.def.fields, d.file.as_deref()));

    let mut used = vec![false; os.component_count() as usize];
    for nc in 0..ns.component_count() {
        let name = ns.component_name(nc);
        if nc == CORE_GENERATION || nc == CORE_PATTERN {
            plan.components.push(Some(nc));
            plan.fields.push(vec![FieldMap::Copy(0)]);
            used[nc as usize] = true;
            continue;
        }
        let cfg = cfg_of(name);
        let file = cfg.and_then(|c| c.2).or_else(|| cmd_of(name).and_then(|c| c.1));
        let from =
            os.find_component(name).filter(|&c| os.is_command(c) == ns.is_command(nc) && os.is_asset(c) == ns.is_asset(nc)).or_else(|| {
                let aliases = cfg.map(|c| c.0.as_slice()).unwrap_or(&[]);
                aliases.iter().find_map(|a| os.find_component(a).filter(|&c| !used[c as usize] && !os.is_type_only(c)))
            });
        let kind = kind_name(&ns, nc);
        match from {
            None => changes.push(format!("{kind} {name} added")),
            Some(oc) if os.component_name(oc) != name => changes.push(format!("component {} renamed to {name}", os.component_name(oc))),
            _ => {}
        }
        if let Some(oc) = from {
            used[oc as usize] = true;
        }
        let rules = cfg.map(|c| c.1.as_slice()).or_else(|| cmd_of(name).map(|c| c.0.as_slice())).unwrap_or(&[]);
        let mut fields = Vec::new();
        for i in 0..ns.component(nc).field_count as u32 {
            let fname = ns.field_name(&ns.component_field(nc, i));
            let rule = rules.iter().find(|f| f.name == fname).and_then(|f| f.migrate.clone());
            let Some(oc) = from else {
                fields.push(FieldMap::Default);
                continue;
            };
            let Some(of) = field_index(&os, oc, fname) else {
                changes.push(format!("field {name}.{fname} added (default)"));
                fields.push(FieldMap::Default);
                continue;
            };
            let (ot, nt) = (ty(&os, oc, of), ty(&ns, nc, i));
            let m = match (ot == nt, rule) {
                (_, Some(Migrate::Default)) => {
                    changes.push(format!("field {name}.{fname} reset to its default (migrate: Default)"));
                    FieldMap::Default
                }
                (true, _) => FieldMap::Copy(of as u16),
                (false, Some(Migrate::Cast)) => {
                    changes.push(format!("field {name}.{fname}: {} -> {} (cast)", type_name(ot), type_name(nt)));
                    FieldMap::Cast(of as u16)
                }
                (false, Some(Migrate::Keep)) if os.component_field(oc, of).size == ns.component_field(nc, i).size => {
                    changes.push(format!("field {name}.{fname}: {} -> {} (bits kept)", type_name(ot), type_name(nt)));
                    FieldMap::Copy(of as u16)
                }
                (false, Some(Migrate::Keep)) => {
                    errs.push(Diagnostic::new(
                        file,
                        format!("field {name}.{fname}: migrate: Keep needs the same size ({} -> {})", type_name(ot), type_name(nt)),
                    ));
                    FieldMap::Default
                }
                (false, Some(Migrate::Fn(f))) => {
                    errs.push(Diagnostic::new(file, format!("field {name}.{fname}: migrate: Fn(\"{f}\") is not implemented yet")));
                    FieldMap::Default
                }
                (false, None) => {
                    errs.push(Diagnostic::new(
                        file,
                        format!(
                            "field {name}.{fname} changed type {} -> {}; add `migrate: Cast` or `migrate: Default`",
                            type_name(ot),
                            type_name(nt)
                        ),
                    ));
                    FieldMap::Default
                }
            };
            fields.push(m);
        }
        if let Some(oc) = from {
            for j in 0..os.component(oc).field_count as u32 {
                let f = os.field_name(&os.component_field(oc, j));
                if field_index(&ns, nc, f).is_none() {
                    changes.push(format!("field {name}.{f} removed"));
                }
            }
        }
        plan.components.push(from);
        plan.fields.push(fields);
    }
    for oc in 2..os.component_count() {
        if !used[oc as usize] {
            let kind = kind_name(&os, oc);
            changes.push(format!("{kind} {} removed", os.component_name(oc)));
        }
    }

    // patterns: by name; live instances must have a home with the same extent size
    plan.patterns.push(Some(0));
    for np in 1..ns.pattern_count() as u16 {
        let name = ns.pattern_name(np);
        let from = os.find_pattern(name);
        if from.is_none() {
            changes.push(format!("pattern {name} added"));
        }
        if let Some(op) = from {
            if old.pattern_extents(op) > 0 && os.pattern(op).extent_pages_log2 != ns.pattern(np).extent_pages_log2 {
                errs.push(Diagnostic::new(
                    None,
                    format!("pattern {name}: id_pool.extent_pages changed while it has instances (not supported yet)"),
                ));
            }
            for nc in 2..ns.component_count() {
                let oc = plan.components[nc as usize];
                let (before, after) = (oc.and_then(|oc| storage(&os, op, oc)), storage(&ns, np, nc));
                let cname = ns.component_name(nc);
                match (before, after) {
                    (None, Some(a)) => changes.push(format!("pattern {name}: {cname} added ({a})")),
                    (Some(b), Some(a)) if a != b => changes.push(format!("pattern {name}: {cname} {b} -> {a}")),
                    _ => {}
                }
            }
            for oc in 2..os.component_count() {
                if os.pattern_entry(op, oc).is_some() && !plan.components.contains(&Some(oc)) {
                    continue; // reported as a removed component
                }
                if let Some(nc) = plan.components.iter().position(|&x| x == Some(oc))
                    && os.pattern_entry(op, oc).is_some()
                    && ns.pattern_entry(np, nc as u32).is_none()
                {
                    changes.push(format!("pattern {name}: {} dropped (data of its instances is lost)", ns.component_name(nc as u32)));
                }
            }
        }
        plan.patterns.push(from);
    }
    for op in 1..os.pattern_count() as u16 {
        if !plan.patterns.contains(&Some(op)) {
            let live = old.pattern_live(op);
            if live > 0 {
                errs.push(Diagnostic::new(None, format!("pattern {} removed but {live} instances are alive", os.pattern_name(op))));
            } else {
                changes.push(format!("pattern {} removed", os.pattern_name(op)));
            }
        }
    }
    if errs.is_empty() { Ok(Migration { plan, changes, identical }) } else { Err(errs) }
}
