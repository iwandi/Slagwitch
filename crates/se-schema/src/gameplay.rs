//! Gameplay config (spec 10): `tuning/*.ron` (§4.1, §4.2), `templates/*.ron` (§4.3),
//! `startup/*.ron` (§5.2), `input/*.ron` (§3.3), and on patterns and schemas `scope`, `template`,
//! `pool`, `reserve` and `relations` (§6, §7, §8). `Project::expand_gameplay` adds the types they
//! generate (tuning asset types, `PlayerInput`, the `Inactive` tag); `Gameplay` carries the rest to
//! the host (`se-game`) and the Slang prelude of generated names to the job build.
use crate::config::{AssetCfg, ComponentCfg, FieldCfg, FieldType, Gpu, Split};
use crate::{Def, Diagnostic, Project};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt::Write;

/// A config value: bool, integer (U32, or I32 when negative), float (F32), a list of floats
/// (F32x2..F32x4), or text (references in templates: `"tuning:group.field"`, `"row:group.row"`,
/// `"asset:name"`).
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    List(Vec<f64>),
    Text(String),
}

macro_rules! tuple_file {
    ($name:ident, $item:ty, $ron:literal) => {
        /// The file's map, read from the one-element tuple struct `
        #[doc = $ron]
        /// ({ ... })`.
        #[derive(Debug, Clone, Default)]
        pub struct $name(pub BTreeMap<String, $item>);
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str(concat!($ron, "({ ... })"))
                    }
                    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<$name, A::Error> {
                        let map = seq.next_element()?.ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                        Ok($name(map))
                    }
                }
                d.deserialize_tuple_struct($ron, 1, V)
            }
        }
    };
}
pub(crate) use tuple_file;

// ---- tuning/*.ron (§4.1, §4.2) ------------------------------------------------------------------
tuple_file!(TuningFile, TuningGroupCfg, "Tuning");

/// A group of shared values (`values`) or a per-kind table (`rows`, numbered in name order).
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct TuningGroupCfg {
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    #[serde(default)]
    pub rows: BTreeMap<String, BTreeMap<String, Value>>,
}

/// A compiled tuning group: asset type `Tuning_<name>`, its fields and its rows (one unnamed row
/// for a value group).
#[derive(Debug, Clone)]
pub struct TuningGroup {
    pub name: String,
    pub fields: Vec<(String, FieldType)>,
    pub rows: Vec<(String, Vec<Value>)>,
    /// A table (`rows`) rather than a value group.
    pub table: bool,
}

impl TuningGroup {
    pub fn asset_type(&self) -> String {
        format!("Tuning_{}", self.name)
    }
    pub fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.0 == name)
    }
    pub fn row(&self, name: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.0 == name)
    }
}

// ---- templates/*.ron (§4.3) ---------------------------------------------------------------------
tuple_file!(TemplatesFile, TemplateCfg, "Templates");

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct TemplateCfg {
    pub pattern: String,
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    /// Seconds until `Lifetime` despawns the instance (the pattern needs `Lifetime`).
    #[serde(default)]
    pub lifetime: Option<f64>,
    /// Prefab parts (spec 14 K4): instances spawned with this one by the host and by startup
    /// spawns (`Game::spawn_prefab`), by name. Jobs spawn the root template only.
    #[serde(default)]
    pub parts: BTreeMap<String, PartCfg>,
    /// Prefab links of the root, as in `PartCfg`.
    #[serde(default)]
    pub refs: BTreeMap<String, String>,
    #[serde(default)]
    pub lists: BTreeMap<String, Vec<String>>,
}

/// One part of a prefab: its template and values; `offset` is added to the root's
/// `Transform.pos`; `refs` set InstanceRef fields to other parts (`"root"`: the root); `lists`
/// push other parts into LookupN list fields; `relation` attaches the part to the root.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct PartCfg {
    pub template: String,
    #[serde(default)]
    pub offset: Option<Value>,
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    #[serde(default)]
    pub refs: BTreeMap<String, String>,
    #[serde(default)]
    pub lists: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub relation: Option<String>,
}

// ---- startup/*.ron (§5.2, 05 §8) ----------------------------------------------------------------
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Startup {
    #[serde(default)]
    pub spawn: Vec<StartupSpawn>,
}

/// Spawns `count` instances of a template or a pattern before the first frame; `init` fields are
/// generated per instance (a `Grid` sets the count when it is omitted).
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct StartupSpawn {
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub count: Option<u32>,
    #[serde(default)]
    pub init: BTreeMap<String, InitGen>,
    #[serde(default)]
    pub seed: u32,
    /// One instance per map cell whose character is in `chars` (spec 14 §9 K3); `name` defaults
    /// to the active map. `MapCell` init values are those cells' centers.
    #[serde(default)]
    pub map: Option<MapSpawn>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct MapSpawn {
    #[serde(default)]
    pub name: Option<String>,
    pub chars: String,
}

/// Vectors are written as tuples, `(1.0, 2.0, 3.0)`.
#[derive(Deserialize, Debug, Clone)]
pub enum InitGen {
    Value(Value),
    RandomBox {
        min: Value,
        max: Value,
    },
    RandomSphere {
        center: Value,
        radius: f64,
    },
    /// Instance k at `origin + spacing * (k mod dims.x, k / dims.x mod dims.y, ...)`.
    Grid {
        origin: Value,
        spacing: Value,
        dims: Value,
    },
    /// The center of the instance's map cell (a `map` spawn) plus `offset`.
    MapCell {
        #[serde(default)]
        offset: Option<Value>,
    },
}

impl Value {
    /// The numbers of a number or list value.
    pub fn nums(&self) -> Vec<f64> {
        match self {
            Value::Bool(b) => vec![*b as u8 as f64],
            Value::Int(i) => vec![*i as f64],
            Value::Float(x) => vec![*x],
            Value::List(l) => l.clone(),
            Value::Text(_) => Vec::new(),
        }
    }
}

// ---- input/*.ron (§3.3) -------------------------------------------------------------------------
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Input {
    #[serde(default)]
    pub actions: BTreeMap<String, ActionKind>,
    #[serde(default)]
    pub schemes: BTreeMap<String, BTreeMap<String, Binding>>,
    /// How local devices become players (join-in, AI fill); none: players join from the host.
    #[serde(default)]
    pub players: Option<crate::config::PlayersCfg>,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    /// `U32`: bit 0 held, bit 1 pressed this frame, bit 2 released this frame.
    Button,
    /// `F32` in [-1, 1].
    Axis1,
    /// `F32x2` in [-1, 1]².
    Axis2,
}

/// How a device drives an action. Key names: letters, digits, `Space`, `Enter`, `Escape`, `Tab`,
/// `Shift`, `Control`, `Alt`, `Left`, `Right`, `Up`, `Down`, `F1`..`F12`. Mouse buttons: `Left`,
/// `Right`, `Middle`. Pad buttons: `A`, `B`, `X`, `Y`, `LB`, `RB`, `Start`, `Back`, `LS`, `RS`,
/// `DUp`, `DDown`, `DLeft`, `DRight`. Sticks and triggers: `Left`, `Right`.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub enum Binding {
    Key(String),
    Keys1D {
        neg: String,
        pos: String,
    },
    Keys2D {
        up: String,
        down: String,
        left: String,
        right: String,
    },
    Mouse(String),
    /// The cursor in normalized device coordinates.
    Cursor,
    /// The direction from the anchor's screen position to the cursor (the host passes the anchor).
    CursorFrom {
        anchor: String,
    },
    Stick {
        side: String,
        #[serde(default)]
        deadzone: f64,
    },
    Trigger {
        side: String,
        #[serde(default)]
        threshold: f64,
    },
    Pad(String),
    /// Several bindings; the strongest wins.
    Any(Vec<Binding>),
}

// ---- patterns and schemas (§6, §7, §8) ----------------------------------------------------------
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub enum ScopeCfg {
    Global,
    Team { names: Vec<String> },
    Player { max: u32 },
}

fn default_grow() -> u32 {
    64
}
fn default_max() -> u32 {
    1 << 20
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct PoolCfg {
    #[serde(default)]
    pub prewarm: u32,
    #[serde(default = "default_grow")]
    pub grow: u32,
    #[serde(default = "default_max")]
    pub max: u32,
    /// Values written into released instances (default: `Renderable.mesh` = u32::MAX when the
    /// pattern has it, so the GPU cull skips them).
    #[serde(default)]
    pub inactive: BTreeMap<String, Value>,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DespawnPolicy {
    #[default]
    Detach,
    Despawn,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct RelationCfg {
    /// The child's `InstanceRef` field, `"Component.field"`.
    pub child: String,
    /// 1:n: the parent's LookupN list of `InstanceRef`.
    #[serde(default)]
    pub parent_list: Option<String>,
    /// 1:1: the parent's `InstanceRef`.
    #[serde(default)]
    pub parent_one: Option<String>,
    #[serde(default)]
    pub on_parent_despawn: DespawnPolicy,
}

// ---- compiled gameplay data ----------------------------------------------------------------------
/// Everything gameplay the host needs besides the binary schema; ids are positions (templates
/// and relations in name order, as the prelude numbers them).
#[derive(Debug, Clone, Default)]
pub struct Gameplay {
    pub tuning: Vec<TuningGroup>,
    pub templates: Vec<(String, TemplateCfg)>,
    pub startup: Vec<StartupSpawn>,
    pub input: Option<Input>,
    pub relations: Vec<(String, RelationCfg)>,
    /// Pooled patterns, singleton scopes and reservations, by pattern name.
    pub pools: Vec<(String, PoolCfg)>,
    pub scopes: Vec<(String, ScopeCfg, Option<String>)>,
    pub reserves: Vec<(String, u32)>,
    /// Navigation maps (spec 13 §2), for `map` startup spawns and map tuning exports.
    pub maps: Vec<(String, crate::nav::MapCfg)>,
    /// Slang appended to `schema.slang` (`se_slang::build_jobs_with`).
    pub prelude: String,
}

impl Gameplay {
    pub fn template(&self, name: &str) -> Option<usize> {
        self.templates.iter().position(|t| t.0 == name)
    }
    pub fn relation(&self, name: &str) -> Option<usize> {
        self.relations.iter().position(|r| r.0 == name)
    }
    pub fn tuning_group(&self, name: &str) -> Option<&TuningGroup> {
        self.tuning.iter().find(|g| g.name == name)
    }
}

/// The field type a tuning value asks for; `None` for text and lists outside 2..=4.
fn value_type(v: &Value) -> Option<FieldType> {
    Some(match v {
        Value::Bool(_) => FieldType::U32,
        Value::Int(i) if *i < 0 => FieldType::I32,
        Value::Int(_) => FieldType::U32,
        Value::Float(_) => FieldType::F32,
        Value::List(l) => match l.len() {
            2 => FieldType::F32x2,
            3 => FieldType::F32x3,
            4 => FieldType::F32x4,
            _ => return None,
        },
        Value::Text(_) => return None,
    })
}

/// Joins two inferred types of one key: integers widen to floats, unsigned to signed.
fn join_type(a: &FieldType, b: &FieldType) -> Option<FieldType> {
    use FieldType::*;
    Some(match (a, b) {
        (x, y) if x == y => x.clone(),
        (F32, U32 | I32) | (U32 | I32, F32) => F32,
        (U32, I32) | (I32, U32) => I32,
        _ => return None,
    })
}

/// Named rows of tuning values.
type Rows<'a> = Vec<(String, &'a BTreeMap<String, Value>)>;

/// Compiles one tuning group into its fields and rows.
pub fn compile_tuning(name: &str, g: &TuningGroupCfg) -> Result<TuningGroup, String> {
    let (rows, table): (Rows, bool) = match (g.values.is_empty(), g.rows.is_empty()) {
        (false, true) => (vec![(String::new(), &g.values)], false),
        (true, false) => (g.rows.iter().map(|(k, v)| (k.clone(), v)).collect(), true),
        (true, true) => return Err(format!("tuning group \"{name}\" has neither values nor rows")),
        (false, false) => return Err(format!("tuning group \"{name}\": values and rows exclude each other")),
    };
    let mut fields: Vec<(String, FieldType)> = Vec::new();
    for (row, map) in &rows {
        for (k, v) in map.iter() {
            let t = value_type(v).ok_or_else(|| format!("tuning \"{name}\" {row} {k}: {v:?} is not a number, bool or 2..4 numbers"))?;
            match fields.iter_mut().find(|f| &f.0 == k) {
                Some(f) => f.1 = join_type(&f.1, &t).ok_or_else(|| format!("tuning \"{name}\".{k}: rows disagree on the type"))?,
                None => fields.push((k.clone(), t)),
            }
        }
    }
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::new();
    for (row, map) in rows {
        let mut vals = Vec::new();
        for (k, _) in &fields {
            vals.push(map.get(k).cloned().ok_or_else(|| format!("tuning \"{name}\" row \"{row}\" has no {k}"))?);
        }
        out.push((row, vals));
    }
    Ok(TuningGroup { name: name.into(), fields, rows: out, table })
}

fn ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|x| x.is_ascii_alphabetic() || x == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

impl Project {
    /// Adds the types gameplay config generates (spec 10): one asset type `Tuning_<group>` per
    /// tuning group, `PlayerInput` from the input actions, and the `Inactive` tag on pooled
    /// patterns. Idempotent; `load_project` calls it.
    pub fn expand_gameplay(&mut self, errs: &mut Vec<Diagnostic>) {
        if self.gameplay_expanded {
            return;
        }
        self.gameplay_expanded = true;
        let field = |name: &str, ty: FieldType| FieldCfg { name: name.into(), ty, default: None, migrate: None };
        for g in self.tuning.clone() {
            let file = g.file.as_deref();
            if !ident(&g.name) {
                errs.push(Diagnostic::new(file, format!("tuning group \"{}\" is not an identifier", g.name)));
                continue;
            }
            match compile_tuning(&g.name, &g.def) {
                Ok(t) => {
                    let name = t.asset_type();
                    if self.assets.iter().any(|a| a.name == name) || self.components.iter().any(|c| c.name == name) {
                        errs.push(Diagnostic::new(file, format!("tuning group \"{}\": the type {name} is already defined", g.name)));
                        continue;
                    }
                    let def = AssetCfg { fields: t.fields.iter().map(|(n, ty)| field(n, ty.clone())).collect() };
                    self.assets.push(Def { name, def, file: g.file.clone() });
                }
                Err(e) => errs.push(Diagnostic::new(file, e)),
            }
        }
        if let Some((input, file)) = &self.input {
            if self.components.iter().any(|c| c.name == "PlayerInput") {
                errs.push(Diagnostic::new(file.as_deref(), "input actions generate PlayerInput; do not define it in a schema"));
            } else {
                let mut fields: Vec<FieldCfg> = input
                    .actions
                    .iter()
                    .map(|(n, k)| {
                        field(
                            n,
                            match k {
                                ActionKind::Button => FieldType::U32,
                                ActionKind::Axis1 => FieldType::F32,
                                ActionKind::Axis2 => FieldType::F32x2,
                            },
                        )
                    })
                    .collect();
                fields.push(field("frame", FieldType::U32));
                // buttons held last frame (bit per action), for the pressed and released edges
                fields.push(field("held", FieldType::U32));
                let def = ComponentCfg { fields, aliases: Vec::new(), split: Split::Component, gpu: Gpu::None };
                self.components.push(Def { name: "PlayerInput".into(), def, file: file.clone() });
            }
        }
        if self.patterns.iter().any(|p| p.def.pool.is_some()) {
            if !self.components.iter().any(|c| c.name == "Inactive") {
                let def = ComponentCfg { fields: Vec::new(), aliases: Vec::new(), split: Split::Component, gpu: Gpu::None };
                self.components.push(Def { name: "Inactive".into(), def, file: None });
            }
            for p in &mut self.patterns {
                if p.def.pool.is_some() && !p.def.optional.iter().any(|o| o == "Inactive") {
                    p.def.optional.push("Inactive".into());
                }
            }
        }
    }

    /// The gameplay data and the Slang prelude of generated names (call after a successful compile).
    pub fn gameplay(&self) -> Result<Gameplay, Vec<Diagnostic>> {
        let mut errs = Vec::new();
        let mut g = Gameplay::default();
        for t in &self.tuning {
            match compile_tuning(&t.name, &t.def) {
                Ok(x) => g.tuning.push(x),
                Err(e) => errs.push(Diagnostic::new(t.file.as_deref(), e)),
            }
        }
        g.tuning.sort_by(|a, b| a.name.cmp(&b.name));
        g.templates = self.templates.iter().map(|t| (t.name.clone(), t.def.clone())).collect();
        g.templates.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, t) in &g.templates {
            if !self.patterns.iter().any(|p| p.name == t.pattern) {
                errs.push(Diagnostic::new(None, format!("template \"{name}\": no pattern \"{}\"", t.pattern)));
            }
        }
        g.startup = self.startup.iter().flat_map(|s| s.1.spawn.clone()).collect();
        g.maps = self.maps.iter().map(|m| (m.name.clone(), m.def.clone())).collect();
        g.input = self.input.as_ref().map(|i| i.0.clone());
        g.relations = self.relations.iter().map(|r| (r.name.clone(), r.def.clone())).collect();
        g.relations.sort_by(|a, b| a.0.cmp(&b.0));
        for p in &self.patterns {
            if let Some(pool) = &p.def.pool {
                if p.def.scope.is_some() {
                    errs.push(Diagnostic::new(p.file.as_deref(), format!("pattern \"{}\": a scope pattern cannot be pooled", p.name)));
                }
                g.pools.push((p.name.clone(), pool.clone()));
            }
            if let Some(s) = &p.def.scope {
                g.scopes.push((p.name.clone(), s.clone(), p.def.template.clone()));
            }
            if p.def.reserve > 0 {
                g.reserves.push((p.name.clone(), p.def.reserve));
            }
        }
        for (name, r) in &g.relations {
            if r.parent_list.is_some() && r.parent_one.is_some() {
                errs.push(Diagnostic::new(None, format!("relation \"{name}\": parent_list and parent_one exclude each other")));
            }
        }
        g.prelude = self.prelude(&g);
        // the modules' prelude libraries (spec 14 §5): Slang files, part of the schema module
        for f in self.prelude_files() {
            match std::fs::read_to_string(&f) {
                Ok(text) => {
                    g.prelude.push_str(&format!(
                        "
// ---- {} ----
",
                        f.display()
                    ));
                    g.prelude.push_str(&text);
                }
                Err(e) => errs.push(Diagnostic::new(Some(&f), format!("cannot read: {e}"))),
            }
        }
        if errs.is_empty() { Ok(g) } else { Err(errs) }
    }

    /// A field value as a Slang literal of the field's type; None for references and text.
    fn slang_literal(&self, path: &str, v: &Value) -> Option<String> {
        let (c, f) = path.split_once('.')?;
        let ty = &self.components.iter().find(|d| d.name == c)?.def.fields.iter().find(|x| x.name == f)?.ty;
        let fl = |x: f64| {
            let s = format!("{x:?}");
            if s.contains('.') || s.contains('e') { s } else { format!("{s}.0") }
        };
        let nums = match v {
            Value::Text(_) => return None,
            v => v.nums(),
        };
        let vec = |kind: &str, n: usize| {
            (nums.len() == n).then(|| format!("{kind}{n}({})", nums.iter().map(|&x| fl(x)).collect::<Vec<_>>().join(", ")))
        };
        match ty {
            FieldType::F32 if nums.len() == 1 => Some(fl(nums[0])),
            FieldType::F32x2 => vec("float", 2),
            FieldType::F32x3 => vec("float", 3),
            FieldType::F32x4 => vec("float", 4),
            FieldType::U32 | FieldType::Bool32 if nums.len() == 1 => Some(format!("{}u", nums[0] as u32)),
            FieldType::I32 if nums.len() == 1 => Some(format!("{}", nums[0] as i32)),
            _ => None,
        }
    }

    /// `uint64_t spawn_prefab_<name>(WorldCommands w, float3 pos)`: spawns prefab `name` from a
    /// job at `pos` (parts at their offsets), sets the parts' values and links them; handles of
    /// this frame's spawns resolve at the sync point. None if a value is not a literal.
    fn prefab_function(&self, g: &Gameplay, name: &str, t: &TemplateCfg) -> Option<String> {
        if !ident(name) {
            return None;
        }
        let tk = |n: &str| g.template(n).map(|k| format!("{k}u"));
        let mut s = format!(
            "public uint64_t spawn_prefab_{name}(WorldCommands w, float3 pos)\n{{\n    uint64_t root = w.spawn_template({});\n    w.set(root, FIELD_Transform_pos, pos);\n",
            tk(name)?
        );
        let parts: Vec<(&String, &PartCfg)> = t.parts.iter().collect();
        let var =
            |n: &str| if n == "root" { Some("root".to_string()) } else { parts.iter().position(|p| p.0 == n).map(|k| format!("p{k}")) };
        for (k, (_, pc)) in parts.iter().enumerate() {
            writeln!(s, "    uint64_t p{k} = w.spawn_template({});", tk(&pc.template)?).unwrap();
            if let Some(off) = &pc.offset {
                let o = off.nums();
                writeln!(
                    s,
                    "    w.set(p{k}, FIELD_Transform_pos, pos + float3({:?}, {:?}, {:?}));",
                    o.first().copied().unwrap_or(0.0) as f32,
                    o.get(1).copied().unwrap_or(0.0) as f32,
                    o.get(2).copied().unwrap_or(0.0) as f32
                )
                .unwrap();
            }
            for (path, v) in &pc.values {
                writeln!(s, "    w.set(p{k}, FIELD_{}, {});", path.replace('.', "_"), self.slang_literal(path, v)?).unwrap();
            }
        }
        let links = std::iter::once(("root".to_string(), &t.refs, &t.lists, None))
            .chain(parts.iter().enumerate().map(|(k, (_, pc))| (format!("p{k}"), &pc.refs, &pc.lists, pc.relation.as_deref())));
        for (me, refs, lists, relation) in links {
            for (path, target) in refs {
                writeln!(s, "    w.set({me}, FIELD_{}, {});", path.replace('.', "_"), var(target)?).unwrap();
            }
            for (path, targets) in lists {
                let (c, f) = path.split_once('.')?;
                for target in targets {
                    writeln!(
                        s,
                        "    {{\n        {c} e = {c}.zero();\n        e.{f} = {};\n        w.push_value({me}, e);\n    }}",
                        var(target)?
                    )
                    .unwrap();
                }
            }
            if let Some(r) = relation {
                writeln!(s, "    w.attach({me}, root, {}u);", g.relation(r)?).unwrap();
            }
        }
        s.push_str("    return root;\n}\n");
        Some(s)
    }

    fn prelude(&self, g: &Gameplay) -> String {
        let mut out = String::from("\n// ---- GENERATED gameplay names (spec 10) ----\n");
        for t in &g.tuning {
            if t.table {
                for (k, (row, _)) in t.rows.iter().enumerate() {
                    if ident(row) {
                        writeln!(out, "public static const uint TUNING_{}_{row} = {k}u;", t.name).unwrap();
                    }
                }
                writeln!(out, "public static const uint TUNING_{}_ROWS = {}u;", t.name, t.rows.len()).unwrap();
            }
        }
        for (k, (name, _)) in g.templates.iter().enumerate() {
            if ident(name) {
                writeln!(out, "public static const uint TEMPLATE_{name} = {k}u;").unwrap();
            }
        }
        // prefabs for jobs (spec 14 K4): spawn the root and its parts, place them, link them
        for (name, t) in &g.templates {
            if !t.parts.is_empty()
                && let Some(code) = self.prefab_function(g, name, t)
            {
                out.push_str(&code);
            }
        }
        for (k, (name, _)) in g.relations.iter().enumerate() {
            if ident(name) {
                writeln!(out, "public static const uint REL_{name} = {k}u;").unwrap();
            }
        }
        // the Player-scope pattern: what player_slots spawns (spec 14 §6)
        let player = self.patterns.iter().find(|p| matches!(p.def.scope, Some(ScopeCfg::Player { .. })));
        if let Some(p) = player {
            let max = match p.def.scope {
                Some(ScopeCfg::Player { max }) => max,
                _ => 0,
            };
            writeln!(out, "public static const uint PLAYER_MAX = {max}u;").unwrap();
            match p.def.template.as_ref().and_then(|t| g.template(t)) {
                Some(k) => writeln!(out, "public uint64_t spawn_player(WorldCommands w) {{ return w.spawn_template({k}u); }}").unwrap(),
                None => writeln!(out, "public uint64_t spawn_player(WorldCommands w) {{ return w.spawn(PATTERN_{}); }}", p.name).unwrap(),
            }
        }
        // input actions (spec 14 §6): kinds and the writer of PlayerInput the input_map job uses
        if let Some(input) = &g.input {
            writeln!(out, "public static const uint INPUT_ACTIONS = {}u;", input.actions.len()).unwrap();
            let mut kinds = String::new();
            let mut write = String::new();
            for (k, (name, kind)) in input.actions.iter().enumerate() {
                if ident(name) {
                    writeln!(out, "public static const uint ACTION_{name} = {k}u;").unwrap();
                }
                let (code, set) = match kind {
                    ActionKind::Button => (0, format!("p.{name} = bits;")),
                    ActionKind::Axis1 => (1, format!("p.{name} = axis.x;")),
                    ActionKind::Axis2 => (2, format!("p.{name} = axis;")),
                };
                writeln!(kinds, "    case {k}u: return {code}u;").unwrap();
                writeln!(write, "    case {k}u: {set} break;").unwrap();
            }
            writeln!(out, "// 0 button, 1 axis, 2 two axes\npublic uint input_kind(uint k)\n{{\n    switch (k)\n    {{\n{kinds}    default: return 0u;\n    }}\n}}").unwrap();
            writeln!(out, "public void input_write(inout PlayerInput p, uint k, uint bits, float2 axis)\n{{\n    switch (k)\n    {{\n{write}    default: break;\n    }}\n}}").unwrap();
        }
        out
    }
}
