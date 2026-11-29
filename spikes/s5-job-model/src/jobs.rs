//! Job discovery from Slang reflection: every function with [Job] in the job module,
//! its attributes, and per-parameter bindings (field columns, component structs,
//! instance id, uniforms). Parameter direction = access mode.
use crate::slang::{self, Direction, Module};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Read,
    ReadWrite,
    Write,
}

impl Access {
    pub fn writes(self) -> bool {
        self != Access::Read
    }
    pub fn reads(self) -> bool {
        self != Access::Write
    }
}

#[derive(Debug, Clone)]
pub struct Column {
    pub path: String, // "Component.field"
    pub ty: String,   // Slang spelling of the element type
    pub size: usize,  // C-layout element size
    pub access: Access,
}

impl Column {
    pub fn component(&self) -> &str {
        self.path.split('.').next().unwrap()
    }
}

#[derive(Debug, Clone)]
pub enum ParamKind {
    Field { col: usize },
    Component { ty: String, fields: Vec<(String, usize)> }, // (struct field name, column index)
    InstanceId,
    Uniform { ty: String },
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub dir: Direction,
    pub kind: ParamKind,
}

#[derive(Debug, Clone)]
pub struct JobDecl {
    pub func: String,
    pub name: String,
    pub phase: String,
    pub with: Vec<String>,
    pub without: Vec<String>,
    pub after: Vec<String>,
    pub batch_bytes: Option<usize>,
    pub params: Vec<Param>,
    pub columns: Vec<Column>,
}

impl JobDecl {
    pub fn access_set(&self) -> Vec<(String, Access)> {
        let mut v: Vec<_> = self.columns.iter().map(|c| (c.path.clone(), c.access)).collect();
        v.sort();
        v
    }
    /// Distinct components behind columns, in first-use order.
    pub fn column_components(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for c in &self.columns {
            if !v.iter().any(|x| x == c.component()) {
                v.push(c.component().to_string());
            }
        }
        v
    }
    pub fn required_components(&self) -> Vec<String> {
        let mut v = self.column_components();
        for w in &self.with {
            if !v.contains(w) {
                v.push(w.clone());
            }
        }
        v
    }
    pub fn uses_instance_id(&self) -> bool {
        self.params.iter().any(|p| matches!(p.kind, ParamKind::InstanceId))
    }
    pub fn bytes_per_slot(&self) -> usize {
        self.columns.iter().map(|c| c.size * (c.access.reads() as usize + c.access.writes() as usize)).sum()
    }
}

fn list(args: &[String]) -> Vec<String> {
    args.first().map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default()
}

fn access(d: Direction) -> Access {
    match d {
        Direction::In => Access::Read,
        Direction::InOut => Access::ReadWrite,
        Direction::Out => Access::Write,
    }
}

/// Loads `job_file` (with search path `kernels`) and returns every [Job] function.
pub fn discover(kernels: &str, job_file: &str) -> Result<Vec<JobDecl>, String> {
    // An anchor function compiled into the same module gives us the module's declaration:
    // anchor -> parent (module) -> children (all top-level functions).
    let module = Module::load(&[kernels], &[job_file], &[("__se_anchor.slang", "void __se_anchor() {}")])?;
    let anchor = module.find_function("__se_anchor").ok_or("anchor function not found")?;
    let module_decl = anchor.decl().parent().ok_or("anchor has no parent declaration")?;

    let mut jobs = Vec::new();
    for child in module_decl.children() {
        let Some(f) = child.as_function() else { continue };
        let attrs = f.attributes();
        let Some(job) = attrs.iter().find(|a| a.name == "Job") else { continue };
        let attr = |n: &str| attrs.iter().find(|a| a.name == n).map(|a| a.args.clone()).unwrap_or_default();
        let func = f.name();
        if !f.returns_void() {
            return Err(format!("job {func}: must return void"));
        }

        let mut columns: Vec<Column> = Vec::new();
        let mut params = Vec::new();
        let mut add_col = |path: String, ty: &slang::TypeRef, dir: Direction, what: &str| -> Result<usize, String> {
            let size = ty.column_size().ok_or_else(|| format!("job {func}: {what} type {} is not a column type", ty.text()))?;
            if columns.iter().any(|c| c.path == path) {
                return Err(format!("job {func}: column {path} bound twice"));
            }
            columns.push(Column { path, ty: ty.text(), size, access: access(dir) });
            Ok(columns.len() - 1)
        };

        for p in f.params() {
            let pname = p.name();
            let pattrs = p.attributes();
            let dir = p.direction();
            let ty = p.ty();
            let kind = if let Some(a) = pattrs.iter().find(|a| a.name == "Field") {
                let path = a.args.first().cloned().unwrap_or_default();
                if !path.contains('.') {
                    return Err(format!("job {func}: [Field(\"{path}\")] must be \"Component.field\""));
                }
                ParamKind::Field { col: add_col(path, &ty, dir, &pname)? }
            } else if let Some(a) = pattrs.iter().find(|a| a.name == "Component") {
                let comp = a.args.first().cloned().unwrap_or_default();
                let fields = ty.fields();
                if fields.is_empty() {
                    return Err(format!("job {func}: [Component] parameter {pname} must be a struct"));
                }
                let mut map = Vec::new();
                for fl in fields {
                    let idx = add_col(format!("{comp}.{}", fl.name()), &fl.ty(), dir, &pname)?;
                    map.push((fl.name(), idx));
                }
                ParamKind::Component { ty: ty.text(), fields: map }
            } else if pattrs.iter().any(|a| a.name == "InstanceId") {
                if dir != Direction::In || ty.text() != "uint" {
                    return Err(format!("job {func}: [InstanceId] {pname} must be an input uint"));
                }
                ParamKind::InstanceId
            } else {
                if dir != Direction::In {
                    return Err(format!("job {func}: uniform parameter {pname} cannot be out/inout"));
                }
                ParamKind::Uniform { ty: ty.text() }
            };
            params.push(Param { name: pname, dir, kind });
        }

        jobs.push(JobDecl {
            name: job.args.first().cloned().unwrap_or_else(|| func.clone()),
            func,
            phase: attr("Phase").first().cloned().unwrap_or_else(|| "default".into()),
            with: list(&attr("With")),
            without: list(&attr("Without")),
            after: list(&attr("After")),
            batch_bytes: attr("BatchBytes").first().and_then(|s| s.parse().ok()),
            params,
            columns,
        });
    }
    Ok(jobs)
}
