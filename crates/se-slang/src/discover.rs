//! Job discovery from Slang reflection (spec 02 §1, §7): every function with [Job] in the job module,
//! its attributes, and per-parameter bindings (field columns, component structs,
//! instance id, uniforms). Parameter direction = access mode.
use crate::ffi::{self as slang, Direction, Module};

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
    pub size: usize,  // C-layout element size (spans: filled in from the schema)
    pub access: Access,
    /// Bound through `Span<T>` / `RWSpan<T>`: all elements of the slot's instance (M4e).
    pub span: bool,
}

impl Column {
    pub fn component(&self) -> &str {
        self.path.split('.').next().unwrap()
    }
}

#[derive(Debug, Clone)]
pub enum ParamKind {
    Field {
        col: usize,
    },
    Component {
        ty: String,
        fields: Vec<(String, usize)>,
    }, // (struct field name, column index)
    InstanceId,
    /// `[Span("C.f")] Span<T> / RWSpan<T> name`: the instance's elements of column `col` (M4e).
    Span {
        col: usize,
    },
    /// `[Handle] uint64_t me`: the slot's own handle (M4d).
    Handle,
    /// `Region_<domain> name`: neighbor queries over a spatial domain's index (M6a).
    Region {
        domain: String,
    },
    /// `[PerSlot(n)] [RecordWords(w)] WorldCommands name`: structural commands (M4d); up to n
    /// records per slot with up to w payload words each (default: the largest component).
    World {
        per_slot: u32,
        words: Option<u32>,
    },
    /// `Lookup<C> name`: read-only random access to component C by handle (spec 02 §5).
    Lookup {
        comp: String,
    },
    /// `RWLookup<C> name`: read/write access to C by handle, only in `[Colored]` jobs (spec 08 §4.2).
    RwLookup {
        comp: String,
    },
    /// `[PerSlot(n)] CommandBuffer<E> name`: appends commands of type E (M4c).
    Record {
        command: String,
        per_slot: u32,
    },
    /// `Commands<E> name`: the keyed commands addressed to the slot's instance (M4c).
    /// `Contributions<E> name` (`contributions`): a resolver's contributions to an animated
    /// value (spec 09 §4.3); this form is the track path, routed like `Commands<E>`.
    Queue {
        command: String,
        contributions: bool,
    },
    /// `Asset<T> name`: read-only asset blobs of asset type T (spec 09 §4.4, A0).
    Asset {
        ty: String,
    },
    /// The animator path of a resolver (synthesized, spec 09 §4.2): the slot's animator (hidden
    /// `[Component]` parameter `animator`) is advanced and sampled from the clips (hidden `Asset`
    /// parameter `clips`) into the single contribution passed to the resolver.
    Animate {
        command: String,
        /// Channel suffix `<C>_<f>` of the generated helpers.
        channel: String,
        animator: String,
        clips: String,
        /// The `Frame` uniform parameter.
        frame: String,
        /// Event channels: the hidden `CommandBuffer<AnimEvent>` and `[Handle]` parameters.
        events: Option<(String, String)>,
    },
    Uniform {
        ty: String,
    },
    /// `Global<C>` / `Teams<C>` / `Players<C>` / `Pawns` (spec 10 §7.2): a scope's singletons,
    /// built from the hidden `Lookup` parameter `lookup` and the fabric table (the global
    /// singletons' handles, spec 14 §7). Teams, players and pawns also get the hidden lookup
    /// `slots` of their table (`TeamSlots`, `PlayerSlots`: fabric data of the gameplay module).
    Scope {
        ty: String,
        lookup: String,
        slots: Option<String>,
    },
    /// `[Parent("C.ref")] Parent<P>` (spec 10 §8.3): built from the hidden field parameter
    /// `field` (the slot's InstanceRef) and the hidden `Lookup<P>` parameter `lookup`.
    Parent {
        ty: String,
        lookup: String,
        field: String,
    },
    /// `[Children("P.list")] Children<C>` / `RWChildren<C>` (spec 10 §8.3): the hidden span
    /// `span` over the slot's InstanceRef list and the hidden `Lookup<C>` / `RWLookup<C>` `lookup`.
    Children {
        ty: String,
        lookup: String,
        span: String,
    },
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub dir: Direction,
    pub kind: ParamKind,
    /// Synthesized by the glue (resolver variants, spec 09 §4.2): bound and loaded, but not an
    /// argument of the job function.
    pub hidden: bool,
}

/// Which form of a job this declaration is (spec 09 §4.2: a resolver runs as two jobs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Variant {
    /// An ordinary job, or a resolver's track path (contributions routed as commands).
    #[default]
    Job,
    /// A resolver's animator path: entries `<func>__anim__<strategy>`.
    Animator,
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
    /// `[Changed("C.f, C2")]`: detector filter (M4d).
    pub changed: Vec<String>,
    /// `[Colored("C.a, C.b")]`: InstanceRef fields whose targets the job writes through
    /// `RWLookup<C>`; the glue runs the job once per graph color (spec 08 §4.2).
    pub colored: Vec<String>,
    /// Snapshot column types of each Region parameter (filled in by resolve, used by codegen).
    pub region_types: Vec<(String, Vec<String>)>,
    pub variant: Variant,
    pub params: Vec<Param>,
    pub columns: Vec<Column>,
    /// `[GpuJob]`: runs on the GPU (spec 12 §3).
    pub gpu: bool,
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
    /// Components read through `Lookup<C>` parameters, in parameter order.
    pub fn lookups(&self) -> Vec<(String, String)> {
        self.params
            .iter()
            .filter_map(|p| match &p.kind {
                ParamKind::Lookup { comp } => Some((p.name.clone(), comp.clone())),
                _ => None,
            })
            .collect()
    }
    /// Components written through `RWLookup<C>` parameters, in parameter order.
    pub fn rw_lookups(&self) -> Vec<(String, String)> {
        self.params
            .iter()
            .filter_map(|p| match &p.kind {
                ParamKind::RwLookup { comp } => Some((p.name.clone(), comp.clone())),
                _ => None,
            })
            .collect()
    }
    /// `CommandBuffer<E>` parameters: (param, command type, commands per slot).
    pub fn buffers(&self) -> Vec<(String, String, u32)> {
        self.params
            .iter()
            .filter_map(|p| match &p.kind {
                ParamKind::Record { command, per_slot } => Some((p.name.clone(), command.clone(), *per_slot)),
                _ => None,
            })
            .collect()
    }
    /// The `Commands<E>` (or `Contributions<E>`) parameter, if any: (param, command type).
    pub fn queue(&self) -> Option<(String, String)> {
        self.params.iter().find_map(|p| match &p.kind {
            ParamKind::Queue { command, .. } => Some((p.name.clone(), command.clone())),
            _ => None,
        })
    }
    /// `Asset<T>` parameters: (param, asset type).
    pub fn assets(&self) -> Vec<(String, String)> {
        self.params
            .iter()
            .filter_map(|p| match &p.kind {
                ParamKind::Asset { ty } => Some((p.name.clone(), ty.clone())),
                _ => None,
            })
            .collect()
    }
    /// The contribution command of a resolver (`Contributions<E>`, either path).
    pub fn contributions(&self) -> Option<String> {
        self.params.iter().find_map(|p| match &p.kind {
            ParamKind::Queue { command, contributions: true } | ParamKind::Animate { command, .. } => Some(command.clone()),
            _ => None,
        })
    }
    /// Indexed entries take the `ids` array: `[InstanceId]` or `[Handle]`.
    pub fn needs_ids(&self) -> bool {
        self.uses_instance_id() || self.uses_handle()
    }
    /// `Region_<domain>` parameters: (param, domain name).
    pub fn regions(&self) -> Vec<(String, String)> {
        self.params
            .iter()
            .filter_map(|p| match &p.kind {
                ParamKind::Region { domain } => Some((p.name.clone(), domain.clone())),
                _ => None,
            })
            .collect()
    }
    pub fn uses_handle(&self) -> bool {
        self.params.iter().any(|p| matches!(p.kind, ParamKind::Handle))
    }
    /// The `WorldCommands` parameter: (param, records per slot).
    pub fn world(&self) -> Option<(String, u32)> {
        self.params.iter().find_map(|p| match p.kind {
            ParamKind::World { per_slot, .. } => Some((p.name.clone(), per_slot)),
            _ => None,
        })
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

/// Type argument of an engine generic parameter type such as `Lookup<C>` (module qualifiers
/// stripped).
fn generic_arg(ty: &slang::TypeRef, generic: &str) -> Option<String> {
    if ty.name() != generic {
        return None;
    }
    let full = ty.full_name();
    let inner = full.split_once('<').and_then(|(_, r)| r.strip_suffix('>'))?;
    Some(inner.rsplit(['.', ':']).next().unwrap_or(inner).trim().to_string())
}

/// Element type of `Span<T>` / `RWSpan<T>`, spaces removed (e.g. `vector<float,3>`).
pub(crate) fn generic_arg_full(ty: &slang::TypeRef) -> Option<String> {
    let full = ty.full_name();
    let (_, rest) = full.split_once('<')?;
    let inner = rest.strip_suffix('>')?;
    Some(inner.chars().filter(|c| !c.is_whitespace()).collect())
}

fn access(d: Direction) -> Access {
    match d {
        Direction::In => Access::Read,
        Direction::InOut => Access::ReadWrite,
        Direction::Out => Access::Write,
    }
}

/// Front-end compiles `files` as one module and returns every [Job] function in it.
pub fn discover(search_paths: &[&str], files: &[&str]) -> Result<Vec<JobDecl>, String> {
    // An anchor function compiled into the same module gives us the module's declaration:
    // anchor -> parent (module) -> children (all top-level functions).
    let module = Module::load(search_paths, files, &[("__se_anchor.slang", "void __se_anchor() {}")])?;
    let anchor = module.find_function("__se_anchor").ok_or("anchor function not found")?;
    let module_decl = anchor.decl().parent().ok_or("anchor has no parent declaration")?;

    let mut jobs = Vec::new();
    for child in module_decl.children() {
        let Some(f) = child.as_function() else { continue };
        let attrs = f.attributes();
        let Some(job) = attrs.iter().find(|a| a.name == "Job" || a.name == "GpuJob") else { continue };
        let gpu = job.name == "GpuJob";
        let attr = |n: &str| attrs.iter().find(|a| a.name == n).map(|a| a.args.clone()).unwrap_or_default();
        let func = f.name();
        // generated batch functions take these as arguments; a job function of the same name
        // would be shadowed inside them
        if ["count", "id_start", "mask", "ids", "fw", "fshift", "fgen"].contains(&func.as_str()) {
            return Err(format!(
                "job function name `{func}` is reserved by the generated batch entries; rename the function (the [Job] name may stay)"
            ));
        }
        if !f.returns_void() {
            return Err(format!("job {func}: must return void"));
        }

        let mut columns: Vec<Column> = Vec::new();
        let mut params = Vec::new();
        let add_col = |columns: &mut Vec<Column>, path: String, ty: &slang::TypeRef, dir: Direction, what: &str| -> Result<usize, String> {
            let size = ty.column_size().ok_or_else(|| format!("job {func}: {what} type {} is not a column type", ty.text()))?;
            if columns.iter().any(|c| c.path == path) {
                return Err(format!("job {func}: column {path} bound twice"));
            }
            columns.push(Column { path, ty: ty.text(), size, access: access(dir), span: false });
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
                ParamKind::Field { col: add_col(&mut columns, path, &ty, dir, &pname)? }
            } else if let Some(a) = pattrs.iter().find(|a| a.name == "Component") {
                let comp = a.args.first().cloned().unwrap_or_default();
                let fields = ty.fields();
                if fields.is_empty() {
                    return Err(format!("job {func}: [Component] parameter {pname} must be a struct"));
                }
                let mut map = Vec::new();
                for fl in fields {
                    let idx = add_col(&mut columns, format!("{comp}.{}", fl.name()), &fl.ty(), dir, &pname)?;
                    map.push((fl.name(), idx));
                }
                ParamKind::Component { ty: ty.text(), fields: map }
            } else if let Some(a) = pattrs.iter().find(|a| a.name == "Span") {
                let path = a.args.first().cloned().unwrap_or_default();
                if !path.contains('.') {
                    return Err(format!("job {func}: [Span(\"{path}\")] must be \"Component.field\""));
                }
                let rw = match ty.name().as_str() {
                    "Span" => false,
                    "RWSpan" => true,
                    other => return Err(format!("job {func}: [Span] parameter {pname} must be Span<T> or RWSpan<T>, not {other}")),
                };
                if dir != Direction::In {
                    return Err(format!("job {func}: {pname}: spans are passed `in` (RWSpan writes through)"));
                }
                let elem = generic_arg_full(&ty).ok_or_else(|| format!("job {func}: {pname}: cannot read the span's element type"))?;
                if columns.iter().any(|c| c.path == path) {
                    return Err(format!("job {func}: column {path} bound twice"));
                }
                let access = if rw { Access::ReadWrite } else { Access::Read };
                columns.push(Column { path, ty: elem, size: 0, access, span: true });
                ParamKind::Span { col: columns.len() - 1 }
            } else if pattrs.iter().any(|a| a.name == "Handle") {
                if dir != Direction::In || ty.text() != "uint64_t" {
                    return Err(format!("job {func}: [Handle] {pname} must be an input uint64_t"));
                }
                ParamKind::Handle
            } else if let Some(domain) = ty.name().strip_prefix("Region_").map(str::to_string) {
                if dir != Direction::In {
                    return Err(format!("job {func}: Region parameter {pname} must be an input"));
                }
                ParamKind::Region { domain }
            } else if ty.name() == "WorldCommands" {
                if dir != Direction::In {
                    return Err(format!("job {func}: WorldCommands parameter {pname} must be an input"));
                }
                if params.iter().any(|p: &Param| matches!(p.kind, ParamKind::World { .. })) {
                    return Err(format!("job {func}: at most one WorldCommands parameter per job"));
                }
                let per_slot = match (pattrs.iter().find(|a| a.name == "PerSlot"), pattrs.iter().find(|a| a.name == "Spawns")) {
                    (Some(_), Some(_)) => return Err(format!("job {func}: {pname}: [PerSlot] and [Spawns] exclude each other")),
                    (Some(a), None) => match a.args.first().and_then(|s| s.parse::<u32>().ok()) {
                        Some(n) if (1..=1024).contains(&n) => n,
                        _ => return Err(format!("job {func}: [PerSlot] on {pname} must be 1..=1024")),
                    },
                    // spawns per slot, each with up to `overrides` field sets (spec 10 §5.1)
                    (None, Some(a)) => {
                        let n = a.args.first().and_then(|s| s.parse::<u32>().ok());
                        let k = a.args.get(1).map_or(Some(4), |s| s.parse::<u32>().ok());
                        match (n, k) {
                            (Some(n), Some(k)) if n >= 1 && n * (1 + k) <= 1024 => n * (1 + k),
                            _ => {
                                return Err(format!(
                                    "job {func}: [Spawns(n, overrides)] on {pname}: n >= 1 and n * (1 + overrides) <= 1024"
                                ));
                            }
                        }
                    }
                    (None, None) => 1,
                };
                // payload words per record (default: the largest component)
                let words = match pattrs.iter().find(|a| a.name == "RecordWords") {
                    Some(a) => match a.args.first().and_then(|s| s.parse::<u32>().ok()) {
                        Some(n) if n <= 4096 => Some(n),
                        _ => return Err(format!("job {func}: [RecordWords] on {pname} must be 0..=4096")),
                    },
                    None => None,
                };
                ParamKind::World { per_slot, words }
            } else if pattrs.iter().any(|a| a.name == "InstanceId") {
                if dir != Direction::In || ty.text() != "uint" {
                    return Err(format!("job {func}: [InstanceId] {pname} must be an input uint"));
                }
                ParamKind::InstanceId
            } else if let Some((kind, comp)) = ["Global", "Teams", "Players"]
                .iter()
                .find_map(|g| generic_arg(&ty, g).map(|c| (*g, c)))
                .or_else(|| (ty.name() == "Pawns").then(|| ("Pawns", "Player".to_string())))
            {
                // scope singletons (spec 10 §7.2, spec 14 §7): hidden lookups; the singletons' handles
                // come from the fabric table
                if dir != Direction::In {
                    return Err(format!("job {func}: {kind} parameter {pname} must be an input"));
                }
                // a job binds each Lookup once: scope parameters share them (and the job's own)
                let lookup = match params.iter().find(|p| matches!(&p.kind, ParamKind::Lookup { comp: c } if *c == comp)) {
                    Some(p) => p.name.clone(),
                    None => {
                        let l = format!("__{pname}_l");
                        params.push(Param { name: l.clone(), dir, kind: ParamKind::Lookup { comp: comp.clone() }, hidden: true });
                        l
                    }
                };
                // the player or team table: one lookup per job, shared by its scope parameters
                let table = match kind {
                    "Players" | "Pawns" => Some("PlayerSlots"),
                    "Teams" => Some("TeamSlots"),
                    _ => None,
                };
                let slots = table.map(|t| {
                    let shared = params.iter().find(|p| matches!(&p.kind, ParamKind::Lookup { comp } if comp == t));
                    match shared {
                        Some(p) => p.name.clone(),
                        None => {
                            let s = format!("__{pname}_s");
                            params.push(Param { name: s.clone(), dir, kind: ParamKind::Lookup { comp: t.into() }, hidden: true });
                            s
                        }
                    }
                });
                let ty = if kind == "Pawns" { kind.to_string() } else { format!("{kind}<{comp}>") };
                ParamKind::Scope { ty, lookup, slots }
            } else if let Some(a) = pattrs.iter().find(|a| a.name == "Parent") {
                // relation child -> parent (spec 10 §8.3): the slot's InstanceRef field and a Lookup
                let path = a.args.first().cloned().unwrap_or_default();
                let comp = generic_arg(&ty, "Parent").ok_or_else(|| format!("job {func}: [Parent] parameter {pname} must be Parent<C>"))?;
                if dir != Direction::In || !path.contains('.') {
                    return Err(format!(
                        "job {func}: [Parent(\"Component.field\")] Parent<C> {pname} must be an input naming an InstanceRef field"
                    ));
                }
                if columns.iter().any(|c| c.path == path) {
                    return Err(format!("job {func}: column {path} bound twice"));
                }
                let (lookup, field) = (format!("__{pname}_l"), format!("__{pname}_ref"));
                columns.push(Column { path, ty: "uint64_t".into(), size: 8, access: Access::Read, span: false });
                params.push(Param { name: field.clone(), dir, kind: ParamKind::Field { col: columns.len() - 1 }, hidden: true });
                params.push(Param { name: lookup.clone(), dir, kind: ParamKind::Lookup { comp: comp.clone() }, hidden: true });
                ParamKind::Parent { ty: format!("Parent<{comp}>"), lookup, field }
            } else if let Some(a) = pattrs.iter().find(|a| a.name == "Children") {
                // relation parent -> children (spec 10 §8.3): a span over the slot's list and a Lookup
                let path = a.args.first().cloned().unwrap_or_default();
                let (comp, rw) = match (generic_arg(&ty, "Children"), generic_arg(&ty, "RWChildren")) {
                    (Some(c), _) => (c, false),
                    (_, Some(c)) => (c, true),
                    _ => return Err(format!("job {func}: [Children] parameter {pname} must be Children<C> or RWChildren<C>")),
                };
                if dir != Direction::In || !path.contains('.') {
                    return Err(format!("job {func}: [Children(\"Component.field\")] {pname} must be an input naming an InstanceRef list"));
                }
                if columns.iter().any(|c| c.path == path) {
                    return Err(format!("job {func}: column {path} bound twice"));
                }
                let (lookup, span) = (format!("__{pname}_l"), format!("__{pname}_s"));
                columns.push(Column { path, ty: "uint64_t".into(), size: 0, access: Access::Read, span: true });
                params.push(Param { name: span.clone(), dir, kind: ParamKind::Span { col: columns.len() - 1 }, hidden: true });
                let lk = if rw { ParamKind::RwLookup { comp: comp.clone() } } else { ParamKind::Lookup { comp: comp.clone() } };
                params.push(Param { name: lookup.clone(), dir, kind: lk, hidden: true });
                let ty = if rw { format!("RWChildren<{comp}>") } else { format!("Children<{comp}>") };
                ParamKind::Children { ty, lookup, span }
            } else if let Some(comp) = generic_arg(&ty, "RWLookup") {
                if dir != Direction::In {
                    return Err(format!("job {func}: RWLookup parameter {pname} must be an input"));
                }
                ParamKind::RwLookup { comp }
            } else if let Some(comp) = generic_arg(&ty, "Lookup") {
                if dir != Direction::In {
                    return Err(format!("job {func}: Lookup parameter {pname} must be an input"));
                }
                ParamKind::Lookup { comp }
            } else if let Some(command) = generic_arg(&ty, "CommandBuffer") {
                if dir != Direction::In {
                    return Err(format!("job {func}: CommandBuffer parameter {pname} must be an input"));
                }
                let per_slot = match pattrs.iter().find(|a| a.name == "PerSlot") {
                    Some(a) => match a.args.first().and_then(|s| s.parse::<u32>().ok()) {
                        Some(n) if (1..=1024).contains(&n) => n,
                        _ => return Err(format!("job {func}: [PerSlot] on {pname} must be 1..=1024")),
                    },
                    None => 1,
                };
                ParamKind::Record { command, per_slot }
            } else if let Some(ty) = generic_arg(&ty, "Asset") {
                if dir != Direction::In {
                    return Err(format!("job {func}: Asset parameter {pname} must be an input"));
                }
                ParamKind::Asset { ty }
            } else if let Some((command, contributions)) =
                generic_arg(&ty, "Commands").map(|c| (c, false)).or_else(|| generic_arg(&ty, "Contributions").map(|c| (c, true)))
            {
                if dir != Direction::In {
                    return Err(format!("job {func}: Commands / Contributions parameter {pname} must be an input"));
                }
                if params.iter().any(|p: &Param| matches!(p.kind, ParamKind::Queue { .. })) {
                    return Err(format!("job {func}: at most one Commands or Contributions parameter per job"));
                }
                ParamKind::Queue { command, contributions }
            } else {
                if dir != Direction::In {
                    return Err(format!("job {func}: uniform parameter {pname} cannot be out/inout"));
                }
                ParamKind::Uniform { ty: ty.text() }
            };
            params.push(Param { name: pname, dir, kind, hidden: false });
        }

        jobs.push(JobDecl {
            name: job.args.first().cloned().unwrap_or_else(|| func.clone()),
            func,
            phase: attr("Phase").first().cloned().unwrap_or_else(|| "default".into()),
            with: list(&attr("With")),
            without: list(&attr("Without")),
            after: list(&attr("After")),
            batch_bytes: attr("BatchBytes").first().and_then(|s| s.parse().ok()),
            changed: list(&attr("Changed")),
            colored: list(&attr("Colored")),
            region_types: Vec::new(),
            variant: Variant::Job,
            params,

            columns,
            gpu,
        });
    }
    Ok(jobs)
}
