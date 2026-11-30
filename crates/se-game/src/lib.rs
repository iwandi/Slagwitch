//! Gameplay foundations on the runtime (spec 10). `Game` turns a project's gameplay config
//! (`se_schema::gameplay`) into what runs:
//!
//! - **tuning** (§4.1, §4.2): one asset blob per group (`Tuning_<group>`, blob 0), read by jobs
//!   through `Asset<Tuning_<group>>` and the generated `tuning(a)` / `row(a, k)`; `set_tuning` and
//!   `reload_tuning` rewrite them live without rebuilding jobs;
//! - **templates** (§4.3, §5): resolved to field values (tuning, table rows and named assets
//!   included) and installed in the runtime for `WorldCommands.spawn_template`; `spawn` does the
//!   same from the host;
//! - **startup** spawns (§5.2), **pools** (§6.2) and **reservations** (§6.3);
//! - **scopes** (§7): the global and team singletons, player slots, and the scope tables bound to
//!   jobs with `Global<C>` / `Teams<C>` / `Players<C>` / `Pawns` parameters;
//! - **relations** (§8): installed in the runtime for `attach` / `detach` and despawn policies.
//!
//! Order of use: `Game::load` → `Fabric::create` → store meshes and `name_asset` → `prepare_fabric`
//! → `build_jobs` (with `prelude()` and `job_files()`) → `prepare_jobs` → `Runtime::new` → `install`.
pub mod input;

use se_exec::game::{GameTables, PoolSpec, Relation, Template};
use se_exec::runtime::Runtime;
use se_fabric::{Fabric, FieldRef, Handle, Scalar};
use se_schema::gameplay::{DespawnPolicy, Gameplay, InitGen, ScopeCfg, TuningGroup, Value};
use se_slang::JobModule;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Player slots per game (local; spec 10 §3.2). Scope tables hold up to 8 entries.
pub const MAX_PLAYERS: usize = 4;
pub const MAX_TEAMS: usize = 8;

/// The gameplay module directory (`Engine(modules: [...])` names it relative to the project).
pub fn module_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("gameplay")
}

/// The gameplay module's job files (`lifetime_tick`, phase `lifetime`).
pub fn module_jobs() -> Vec<PathBuf> {
    ["jobs/gameplay.slang", "jobs/players.slang", "jobs/relations.slang"].iter().map(|f| module_dir().join(f)).collect()
}

/// Encodes a config value as one element of field `fr` (C layout).
pub fn encode(v: &Value, fr: FieldRef) -> Result<Vec<u8>, String> {
    let lanes = fr.lanes as usize;
    let nums: Vec<f64> = match v {
        Value::Bool(b) => vec![*b as u8 as f64],
        Value::Int(i) => vec![*i as f64],
        Value::Float(x) => vec![*x],
        Value::List(l) => l.clone(),
        Value::Text(t) if t == "null" => return Ok(u64::MAX.to_ne_bytes()[..fr.size as usize].to_vec()),
        Value::Text(t) => return Err(format!("\"{t}\" is not a value")),
    };
    if nums.len() != lanes {
        return Err(format!("{} values for a field of {lanes}", nums.len()));
    }
    let mut out = Vec::with_capacity(fr.size as usize);
    for x in nums {
        match fr.scalar {
            Scalar::F32 => out.extend((x as f32).to_ne_bytes()),
            Scalar::F64 => out.extend(x.to_ne_bytes()),
            Scalar::U32 => out.extend((x as u32).to_ne_bytes()),
            Scalar::I32 => out.extend((x as i32).to_ne_bytes()),
            Scalar::U64 => out.extend((x as u64).to_ne_bytes()),
            Scalar::I64 => out.extend((x as i64).to_ne_bytes()),
            Scalar::U16 => out.extend((x as u16).to_ne_bytes()),
            Scalar::I16 => out.extend((x as i16).to_ne_bytes()),
            Scalar::U8 => out.push(x as u8),
            Scalar::I8 => out.push(x as i8 as u8),
            s => return Err(format!("{s:?} fields cannot be set from config")),
        }
    }
    Ok(out)
}

/// The C-layout bytes of a tuning group's rows (the blob jobs read).
fn tuning_bytes(f: &Fabric, g: &TuningGroup) -> Result<(u32, Vec<u8>), String> {
    let s = f.schema();
    let c = s.find_component(&g.asset_type()).ok_or_else(|| format!("no asset type {}", g.asset_type()))?;
    let n = s.component(c).field_count as u32;
    let (mut off, mut align, mut layout) = (0usize, 1usize, Vec::new());
    for i in 0..n {
        let fd = s.component_field(c, i);
        let sc = Scalar::from_u8(fd.scalar).ok_or("bad scalar")?;
        off = off.next_multiple_of(sc.size());
        align = align.max(sc.size());
        let name = s.field_name(&fd).to_string();
        layout.push((name, off, FieldRef { comp: c, index: i as u16, size: fd.size, scalar: sc, lanes: fd.lanes }));
        off += fd.size as usize;
    }
    let stride = off.next_multiple_of(align).max(1);
    let mut bytes = vec![0u8; stride * g.rows.len()];
    for (r, (_, vals)) in g.rows.iter().enumerate() {
        for (k, (fname, _)) in g.fields.iter().enumerate() {
            let (_, o, fr) = layout.iter().find(|l| &l.0 == fname).ok_or_else(|| format!("{}: no field {fname}", g.asset_type()))?;
            let b = encode(&vals[k], *fr).map_err(|e| format!("tuning {}.{fname}: {e}", g.name))?;
            bytes[r * stride + o..r * stride + o + b.len()].copy_from_slice(&b);
        }
    }
    Ok((c, bytes))
}

/// Templates and pooled patterns' inactive values as fabric data (spec 14 P4): blob t of
/// `TemplateValue` is template t, blob p of `PoolValue` is pattern p's inactive state (empty when
/// not pooled). Returns the `TemplateValue` type, None without the gameplay module's assets.
fn upload_values(rt: &mut Runtime, t: &GameTables) -> Result<Option<u32>, String> {
    let s = rt.fabric().schema();
    let (Some(tv), Some(pv)) = (s.find_component("TemplateValue"), s.find_component("PoolValue")) else { return Ok(None) };
    let npat = s.pattern_count() as usize;
    let mut blobs: Vec<(u32, u32, Vec<u8>)> = t.templates.iter().enumerate().map(|(k, tp)| (tv, k as u32, tp.rows())).collect();
    for p in 0..npat {
        let rows = match t.pools.get(p).and_then(Option::as_ref) {
            Some(spec) => spec.inactive.rows(),
            None => se_exec::game::Template::default().rows(),
        };
        blobs.push((pv, p as u32, rows));
    }
    for (c, k, b) in blobs {
        let e = |e: se_exec::ExecError| format!("template values: {e:?}");
        if rt.fabric().asset_count(c) <= k {
            rt.add_asset(c, &b).map_err(e)?;
        } else {
            rt.update_asset(c, k, &b).map_err(e)?;
        }
    }
    Ok(Some(tv))
}

/// Deterministic generator for startup values (05 §8).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f64) / (1u64 << 24) as f64
    }
}

/// Field overrides of a host spawn (`Game::spawn`).
pub struct Overrides<'a> {
    f: &'a mut Fabric,
    id: u32,
}

impl Overrides<'_> {
    pub fn id(&self) -> u32 {
        self.id
    }
    /// Sets field `path` of the new instance; false if it has no such field.
    pub fn set<T: Copy>(&mut self, path: &str, v: T) -> bool {
        match self.f.field(path) {
            Some(fr) => self.f.write(self.id, fr, v),
            None => false,
        }
    }
}

/// A scope table as the `ScopeTable` uniform (fabric.slang): 8 handles, count, slot mask.
/// The gameplay state of one running project.
pub struct Game {
    pub gameplay: Gameplay,
    names: BTreeMap<String, u32>,
    /// Named values module hosts publish for templates and map exports (`"map:..."` and others).
    values: BTreeMap<String, Value>,
    /// The map `map` startup spawns and map tuning exports use (spec 14 §9 K3).
    active_map: Option<String>,
    /// (asset type, group index) of each uploaded tuning blob.
    tuning_assets: Vec<u32>,
    /// Global singletons (one per `scope: Global` pattern, spec 14 §4.1), in pattern order.
    globals: Vec<(u16, Handle)>,
    teams: Vec<Handle>,
    /// The gameplay module's player table singleton (`PlayerSlots`).
    table: Option<Handle>,
    /// The Player-scope pattern and its template.
    player_pattern: Option<(u16, Option<usize>)>,
}

impl Game {
    pub fn new(gameplay: Gameplay) -> Game {
        Game {
            gameplay,
            names: BTreeMap::new(),
            values: BTreeMap::new(),
            active_map: None,
            tuning_assets: Vec::new(),
            globals: Vec::new(),
            teams: Vec::new(),
            table: None,
            player_pattern: None,
        }
    }

    /// Loads and compiles a project with its gameplay config.
    pub fn load(dir: &Path) -> Result<(se_schema::Compiled, Game), String> {
        let (c, g) = se_schema::load_game(dir).map_err(|e| se_schema::report(&e))?;
        Ok((c, Game::new(g)))
    }

    /// The Slang prelude for `se_slang::build_jobs_with`.
    pub fn prelude(&self) -> &str {
        &self.gameplay.prelude
    }

    /// Names an asset id for templates (`"asset:<name>"`), e.g. a mesh from `store_meshes`.
    pub fn name_asset(&mut self, name: &str, id: u32) {
        self.names.insert(name.into(), id);
    }

    /// Publishes a named value: a template or map export reference equal to `name` resolves to it.
    pub fn name_value(&mut self, name: &str, v: Value) {
        self.values.insert(name.into(), v);
    }

    /// The active map: `map` startup spawns without a name use it, and its `tuning` exports are
    /// applied by `prepare_fabric`. Default: the first map by name.
    pub fn set_active_map(&mut self, name: &str) -> Result<(), String> {
        if !self.gameplay.maps.iter().any(|m| m.0 == name) {
            return Err(format!("no map \"{name}\" (maps/*.ron)"));
        }
        self.active_map = Some(name.into());
        Ok(())
    }

    /// The active map's name and config.
    pub fn active_map(&self) -> Option<(&str, &se_schema::nav::MapCfg)> {
        match &self.active_map {
            Some(n) => self.gameplay.maps.iter().find(|m| &m.0 == n),
            None => self.gameplay.maps.iter().min_by(|a, b| a.0.cmp(&b.0)),
        }
        .map(|(n, m)| (n.as_str(), m))
    }

    /// Sets a tuning value before `prepare_fabric` (no runtime yet): `"group.field"` or
    /// `"table.row.field"`. Returns the group's index.
    pub fn override_tuning(&mut self, path: &str, v: Value) -> Result<usize, String> {
        let parts: Vec<&str> = path.split('.').collect();
        let (g, row, field) = match parts.as_slice() {
            [g, f] => (*g, None, *f),
            [g, r, f] => (*g, Some(*r), *f),
            _ => return Err(format!("tuning path {path}: group.field or table.row.field")),
        };
        let gi = self.gameplay.tuning.iter().position(|x| x.name == g).ok_or_else(|| format!("no tuning group {g}"))?;
        let grp = &mut self.gameplay.tuning[gi];
        let k = grp.field(field).ok_or_else(|| format!("tuning {g}: no field {field}"))?;
        let r = match row {
            Some(r) => grp.row(r).ok_or_else(|| format!("tuning {g}: no row {r}"))?,
            None => 0,
        };
        // keep the field's type: an integer for a float field and a whole float for an integer one
        let v = match (&grp.rows[r].1[k], v) {
            (Value::Float(_), Value::Int(i)) => Value::Float(i as f64),
            (Value::Int(_), Value::Float(x)) if x.fract() == 0.0 => Value::Int(x as i64),
            (_, v) => v,
        };
        grp.rows[r].1[k] = v;
        Ok(gi)
    }

    /// A map export (`MapCfg::tuning`): `"cell:<c>.<k>"`, `"count:<c>"` or a template reference.
    fn map_value(&self, map: &se_schema::nav::MapCfg, expr: &str) -> Result<Value, String> {
        if let Some(rest) = expr.strip_prefix("cell:") {
            let (c, k) = rest.split_once('.').ok_or_else(|| format!("\"{expr}\": cell:<char>.<k>"))?;
            let ch = c.chars().next().ok_or_else(|| format!("\"{expr}\": no character"))?;
            let cells = map.cells_of(ch);
            let k: usize = k.parse().map_err(|_| format!("\"{expr}\": bad index"))?;
            let &(x, r) = cells.get(k.min(cells.len().saturating_sub(1))).ok_or_else(|| format!("\"{expr}\": no cell '{ch}'"))?;
            return Ok(Value::List(map.center(x, r).iter().map(|&v| v as f64).collect()));
        }
        if let Some(c) = expr.strip_prefix("count:") {
            let ch = c.chars().next().ok_or_else(|| format!("\"{expr}\": no character"))?;
            return Ok(Value::Int(map.cells_of(ch).len() as i64));
        }
        self.resolve(&Value::Text(expr.into()))
    }

    // ---- setup ------------------------------------------------------------------------------------
    /// Uploads the tuning blobs (before `Runtime::new`): blob 0 of each group's asset type.
    pub fn prepare_fabric(&mut self, f: &mut Fabric) -> Result<(), String> {
        if let Some((name, map)) = self.active_map() {
            let name = name.to_string();
            let exports: Vec<(String, Value)> = map
                .tuning
                .iter()
                .map(|(path, expr)| self.map_value(map, expr).map(|v| (path.clone(), v)).map_err(|e| format!("map {name}: {e}")))
                .collect::<Result<_, _>>()?;
            for (path, v) in exports {
                self.override_tuning(&path, v).map_err(|e| format!("map {name}: {e}"))?;
            }
        }
        self.prepare_input(f)?;
        self.prepare_relations(f)?;
        self.tuning_assets.clear();
        for g in &self.gameplay.tuning {
            let (c, bytes) = tuning_bytes(f, g)?;
            if f.asset_count(c) == 0 {
                f.add_asset(c, &bytes).map_err(|e| format!("tuning {}: {e:?}", g.name))?;
            } else {
                f.set_asset(c, 0, &bytes).map_err(|e| format!("tuning {}: {e:?}", g.name))?;
            }
            self.tuning_assets.push(c);
        }
        Ok(())
    }

    /// The input binding table and rules (spec 14 §6), when the project has input actions and the
    /// gameplay module's input asset types.
    fn prepare_input(&self, f: &mut Fabric) -> Result<(), String> {
        for (c, b) in self.input_assets(f)? {
            if f.asset_count(c) == 0 {
                f.add_asset(c, &b).map_err(|e| format!("input assets: {e:?}"))?;
            } else {
                f.set_asset(c, 0, &b).map_err(|e| format!("input assets: {e:?}"))?;
            }
        }
        Ok(())
    }

    /// (asset type, blob 0) of the binding table and the rules; none without input.
    fn input_assets(&self, f: &Fabric) -> Result<Vec<(u32, Vec<u8>)>, String> {
        let s = f.schema();
        let (Some(input), Some(tb), Some(tr)) = (&self.gameplay.input, s.find_component("InputBinding"), s.find_component("InputRules"))
        else {
            return Ok(Vec::new());
        };
        let (recs, rules) = input::compile(input)?;
        if s.c_stride(tb) != size_of::<input::BindingRecord>() || s.c_stride(tr) != size_of::<input::RulesRecord>() {
            return Err("InputBinding / InputRules do not match se-game's records".into());
        }
        let mut bytes = Vec::with_capacity(recs.len().max(1) * size_of::<input::BindingRecord>());
        for r in recs.iter().chain(recs.is_empty().then_some(&input::BindingRecord::default())) {
            for w in [r.scheme, r.action, r.kind, r.code[0], r.code[1], r.code[2], r.code[3], r.param.to_bits()] {
                bytes.extend(w.to_ne_bytes());
            }
        }
        let rb: Vec<u8> = [
            rules.bindings,
            rules.max,
            rules.ai_min,
            rules.attract_after,
            rules.kbm_scheme,
            rules.pad_scheme,
            rules.join_key,
            rules.leave_key,
            rules.join_pad,
            rules.leave_pad,
        ]
        .iter()
        .flat_map(|w| w.to_ne_bytes())
        .collect();
        Ok(vec![(tb, bytes), (tr, rb)])
    }

    /// The relation policy table (spec 14 P3): per relation its child field and cascade flag.
    fn prepare_relations(&self, f: &mut Fabric) -> Result<(), String> {
        let Some(c) = f.schema().find_component("RelationPolicy").filter(|_| !self.gameplay.relations.is_empty()) else { return Ok(()) };
        let mut b = Vec::new();
        for (name, r) in &self.gameplay.relations {
            let fr = f.field(&r.child).ok_or_else(|| format!("relation {name}: no field {}", r.child))?;
            b.extend(((fr.comp << 16) | fr.index as u32).to_ne_bytes());
            b.extend((matches!(r.on_parent_despawn, DespawnPolicy::Despawn) as u32).to_ne_bytes());
        }
        if f.asset_count(c) == 0 {
            f.add_asset(c, &b).map_err(|e| format!("relation policy: {e:?}"))?;
        } else {
            f.set_asset(c, 0, &b).map_err(|e| format!("relation policy: {e:?}"))?;
        }
        Ok(())
    }

    /// Changes how local devices become players while the game runs (the `player_slots` job
    /// reads it next frame); `None`: players join from the host only.
    pub fn set_players(&mut self, rt: &mut Runtime, players: Option<se_schema::config::PlayersCfg>) -> Result<(), String> {
        let input = self.gameplay.input.as_mut().ok_or("no input/*.ron in the project")?;
        input.players = players;
        for (c, b) in self.input_assets(rt.fabric())? {
            rt.update_asset(c, 0, &b).map_err(|e| format!("{e:?}"))?;
        }
        Ok(())
    }

    /// Jobs that run over pooled patterns skip inactive instances (spec 10 §6.2): adds the
    /// `Inactive` tag to their excluded components.
    pub fn prepare_jobs(&self, f: &Fabric, m: &mut JobModule) {
        let s = f.schema();
        let Some(inactive) = s.find_component("Inactive") else { return };
        let pooled: Vec<Vec<u32>> = self
            .gameplay
            .pools
            .iter()
            .filter_map(|(name, _)| s.find_pattern(name))
            .map(|p| s.pattern_entries(p).map(|e| e.comp).collect())
            .collect();
        for job in &mut m.jobs {
            let required: Vec<u32> = job.column_comps.iter().chain(&job.with).copied().collect();
            let touches = pooled.iter().any(|comps| required.iter().all(|c| comps.contains(c)));
            if touches && !job.without.contains(&inactive) {
                job.without.push(inactive);
                job.decl.without.push("Inactive".into());
            }
        }
    }

    /// The runtime tables (templates, pools, relations, protected singletons) for the current
    /// tuning and asset names.
    pub fn tables(&self, f: &Fabric) -> Result<GameTables, String> {
        let s = f.schema();
        let mut t = GameTables { inactive: s.find_component("Inactive"), ..Default::default() };
        t.templates = self.gameplay.templates.iter().map(|(name, _)| self.template(f, name)).collect::<Result<_, _>>()?;
        t.pools = vec![None; s.pattern_count() as usize];
        for (name, cfg) in &self.gameplay.pools {
            let p = s.find_pattern(name).ok_or_else(|| format!("pool: no pattern {name}"))?;
            let mut values = cfg.inactive.clone();
            if s.pattern_entries(p).any(|e| Some(e.comp) == s.find_component("Renderable")) && !values.contains_key("Renderable.mesh") {
                values.insert("Renderable.mesh".into(), Value::Int(u32::MAX as i64));
            }
            let inactive = self.values_template(f, p, &values, None).map_err(|e| format!("pool {name}: {e}"))?;
            t.pools[p as usize] = Some(PoolSpec { grow: cfg.grow, max: cfg.max, inactive });
        }
        for (name, r) in &self.gameplay.relations {
            let fr = |path: &str| f.field(path).ok_or_else(|| format!("relation {name}: no field {path}"));
            t.relations.push(Relation {
                child: fr(&r.child)?,
                parent_list: r.parent_list.as_deref().map(fr).transpose()?,
                parent_one: r.parent_one.as_deref().map(fr).transpose()?,
                cascade: r.on_parent_despawn == DespawnPolicy::Despawn,
            });
        }
        t.protected = vec![false; s.pattern_count() as usize];
        for (name, scope, _) in &self.gameplay.scopes {
            if matches!(scope, ScopeCfg::Global | ScopeCfg::Team { .. }) {
                let p = s.find_pattern(name).ok_or_else(|| format!("scope: no pattern {name}"))?;
                t.protected[p as usize] = true;
            }
        }
        Ok(t)
    }

    /// Template `name` resolved to field values.
    pub fn template(&self, f: &Fabric, name: &str) -> Result<Template, String> {
        let cfg = &self.gameplay.templates[self.gameplay.template(name).ok_or_else(|| format!("no template {name}"))?].1;
        let p = f.schema().find_pattern(&cfg.pattern).ok_or_else(|| format!("template {name}: no pattern {}", cfg.pattern))?;
        self.values_template(f, p, &cfg.values, cfg.lifetime).map_err(|e| format!("template {name}: {e}"))
    }

    fn values_template(&self, f: &Fabric, p: u16, values: &BTreeMap<String, Value>, lifetime: Option<f64>) -> Result<Template, String> {
        let s = f.schema();
        let mut t = Template { pattern: p, ..Default::default() };
        let add = |path: &str, v: &Value, t: &mut Template| -> Result<(), String> {
            let fr = f.field(path).ok_or_else(|| format!("no field {path}"))?;
            if !s.pattern_entries(p).any(|e| e.comp == fr.comp) {
                return Err(format!("pattern {} has no component for {path}", s.pattern_name(p)));
            }
            let v = self.resolve(v)?;
            let b = encode(&v, fr).map_err(|e| format!("{path}: {e}"))?;
            t.writes.push((fr, t.bytes.len() as u32));
            t.bytes.extend(b);
            Ok(())
        };
        for (path, v) in values {
            add(path, v, &mut t)?;
        }
        if let Some(l) = lifetime {
            add("Lifetime.t", &Value::Float(l), &mut t)?;
        }
        Ok(t)
    }

    /// Resolves the references of a template value: `"tuning:group.field"`, `"tuning:table.row.field"`,
    /// `"row:table.row"`, `"asset:name"`.
    pub fn resolve(&self, v: &Value) -> Result<Value, String> {
        let Value::Text(t) = v else { return Ok(v.clone()) };
        if t == "null" {
            return Ok(v.clone());
        }
        if let Some(v) = self.values.get(t) {
            return Ok(v.clone());
        }
        let (kind, path) = t.split_once(':').ok_or_else(|| format!("\"{t}\": expected tuning:, row: or asset:"))?;
        let parts: Vec<&str> = path.split('.').collect();
        let group = |n: &str| self.gameplay.tuning_group(n).ok_or_else(|| format!("\"{t}\": no tuning group {n}"));
        match (kind, parts.as_slice()) {
            ("tuning", [g, field]) => {
                let g = group(g)?;
                let k = g.field(field).ok_or_else(|| format!("\"{t}\": no field {field}"))?;
                Ok(g.rows[0].1[k].clone())
            }
            ("tuning", [g, row, field]) => {
                let g = group(g)?;
                let (r, k) = (
                    g.row(row).ok_or_else(|| format!("\"{t}\": no row {row}"))?,
                    g.field(field).ok_or_else(|| format!("\"{t}\": no field {field}"))?,
                );
                Ok(g.rows[r].1[k].clone())
            }
            ("row", [g, row]) => Ok(Value::Int(group(g)?.row(row).ok_or_else(|| format!("\"{t}\": no row {row}"))? as i64)),
            ("asset", _) => self
                .names
                .get(path)
                .map(|&id| Value::Int(id as i64))
                .ok_or_else(|| format!("\"{t}\": no asset named {path} (Game::name_asset)")),
            _ => Err(format!("\"{t}\": expected tuning:group.field, tuning:table.row.field, row:table.row or asset:name")),
        }
    }

    /// Installs everything in the runtime: tables, pools (prewarmed), reservations, the global and
    /// team singletons, startup spawns, scope tables.
    pub fn install(&mut self, rt: &mut Runtime) -> Result<(), String> {
        let mut tables = self.tables(rt.fabric())?;
        if let Some(c) = tables.inactive {
            rt.executor_mut().exclude_from_indexes(c);
        }
        tables.template_values = upload_values(rt, &tables)?;
        rt.set_game(tables);
        let s = rt.fabric().schema();
        let find = |n: &str| s.find_pattern(n).ok_or_else(|| format!("no pattern {n}"));
        let mut prewarm = Vec::new();
        for (name, cfg) in &self.gameplay.pools {
            prewarm.push((find(name)?, cfg.prewarm));
        }
        let mut reserves = Vec::new();
        for (name, n) in &self.gameplay.reserves {
            reserves.push((find(name)?, *n));
        }
        let mut singletons = Vec::new();
        for (name, scope, template) in &self.gameplay.scopes {
            let p = find(name)?;
            let t = template
                .as_deref()
                .map(|t| self.gameplay.template(t).ok_or_else(|| format!("scope {name}: no template {t}")))
                .transpose()?;
            match scope {
                ScopeCfg::Global => singletons.push((p, t, None)),
                ScopeCfg::Team { names } => {
                    if names.len() > MAX_TEAMS {
                        return Err(format!("scope {name}: at most {MAX_TEAMS} teams"));
                    }
                    for k in 0..names.len() {
                        singletons.push((p, t, Some(k as u32)));
                    }
                }
                ScopeCfg::Player { max } => {
                    if *max as usize > MAX_PLAYERS {
                        return Err(format!("scope {name}: at most {MAX_PLAYERS} players"));
                    }
                    self.player_pattern = Some((p, t));
                }
            }
        }
        for (p, n) in prewarm {
            rt.pool_prewarm(p, n).map_err(|e| format!("{e:?}"))?;
        }
        for (p, n) in reserves {
            // claims ids and blocks once: spawning later reuses them without growing the arena
            let f = rt.fabric_mut();
            let mut ids = Vec::new();
            f.spawn(p, n, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
            for id in ids {
                let h = f.handle(id);
                f.despawn(h).map_err(|e| format!("{e:?}"))?;
            }
        }
        let team_field = rt.fabric().field("Team.index");
        for (p, t, team) in singletons {
            let id = self.spawn_one(rt, p, t)?;
            let h = rt.fabric().handle(id);
            match team {
                None => self.globals.push((p, h)),
                Some(k) => {
                    if let Some(fr) = team_field {
                        rt.fabric_mut().write(id, fr, k);
                    }
                    self.teams.push(h);
                }
            }
        }
        self.table = self.global_of(rt.fabric(), "PlayerSlots");
        for k in 0..self.gameplay.startup.len() {
            let sp = self.gameplay.startup[k].clone();
            self.startup(rt, &sp)?;
        }
        self.publish_scopes(rt);
        Ok(())
    }

    fn spawn_one(&self, rt: &mut Runtime, p: u16, t: Option<usize>) -> Result<u32, String> {
        let tp = t.map(|t| self.template(rt.fabric(), &self.gameplay.templates[t].0)).transpose()?;
        let f = rt.fabric_mut();
        let mut ids = Vec::new();
        f.spawn(p, 1, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
        if let Some(tp) = tp {
            tp.apply(f, ids[0]);
        }
        Ok(ids[0])
    }

    fn startup(&self, rt: &mut Runtime, sp: &se_schema::gameplay::StartupSpawn) -> Result<(), String> {
        let grid = sp.init.values().find_map(|g| match g {
            InitGen::Grid { dims, .. } => Some(dims.nums().iter().map(|&d| d.max(1.0) as u32).product::<u32>()),
            _ => None,
        });
        let cells: Vec<[f32; 3]> = match &sp.map {
            Some(ms) => {
                let map = match &ms.name {
                    Some(n) => self.gameplay.maps.iter().find(|m| &m.0 == n).map(|m| &m.1),
                    None => self.active_map().map(|m| m.1),
                }
                .ok_or("startup map spawn: no such map (maps/*.ron)")?;
                let mut v = Vec::new();
                for r in 0..map.height() {
                    for x in 0..map.width() {
                        if ms.chars.contains(map.at(x, r)) {
                            v.push(map.center(x, r));
                        }
                    }
                }
                v
            }
            None => Vec::new(),
        };
        let n = if sp.map.is_some() { cells.len() as u32 } else { sp.count.or(grid).ok_or("startup spawn: count missing")? };
        if n == 0 {
            return Ok(());
        }
        let (p, tp) = match (&sp.template, &sp.pattern) {
            (Some(t), None) => {
                let tp = self.template(rt.fabric(), t)?;
                (tp.pattern, Some(tp))
            }
            (None, Some(p)) => (rt.fabric().schema().find_pattern(p).ok_or_else(|| format!("startup: no pattern {p}"))?, None),
            _ => return Err("startup spawn: exactly one of template and pattern".into()),
        };
        let mut rng = Rng(sp.seed as u64 ^ 0x9E37_79B9_7F4A_7C15);
        let mut inits = Vec::new();
        for (path, g) in &sp.init {
            inits.push((rt.fabric().field(path).ok_or_else(|| format!("startup: no field {path}"))?, g));
        }
        let f = rt.fabric_mut();
        let mut ids = Vec::new();
        f.spawn(p, n, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
        for (k, &id) in ids.iter().enumerate() {
            if let Some(tp) = &tp {
                tp.apply(f, id);
            }
            for (fr, g) in &inits {
                let v = match g {
                    InitGen::Value(v) => self.resolve(v)?,
                    InitGen::RandomBox { min, max } => {
                        Value::List(min.nums().iter().zip(max.nums()).map(|(a, b)| a + (b - a) * rng.next()).collect())
                    }
                    InitGen::RandomSphere { center, radius } => loop {
                        let center = center.nums();
                        let d: Vec<f64> = center.iter().map(|_| rng.next() * 2.0 - 1.0).collect();
                        if d.iter().map(|x| x * x).sum::<f64>() <= 1.0 {
                            break Value::List(center.iter().zip(&d).map(|(c, x)| c + x * radius).collect());
                        }
                    },
                    InitGen::MapCell { offset } => {
                        let c = cells.get(k).ok_or("startup: MapCell needs a map spawn")?;
                        let o = offset.as_ref().map(|o| o.nums()).unwrap_or_default();
                        Value::List((0..3).map(|a| c[a] as f64 + o.get(a).copied().unwrap_or(0.0)).collect())
                    }
                    InitGen::Grid { origin, spacing, dims } => {
                        let (origin, spacing, dims) = (origin.nums(), spacing.nums(), dims.nums());
                        let dims: Vec<u32> = dims.iter().map(|&d| d.max(1.0) as u32).collect();
                        let mut rest = k as u32;
                        let mut v = Vec::new();
                        for (a, o) in origin.iter().enumerate() {
                            let d = dims.get(a).copied().unwrap_or(1).max(1);
                            v.push(o + spacing.get(a).copied().unwrap_or(0.0) * (rest % d) as f64);
                            rest /= d;
                        }
                        Value::List(v)
                    }
                };
                let v = match (&v, fr.lanes) {
                    (Value::List(l), 1) if l.len() == 1 => Value::Float(l[0]),
                    _ => v,
                };
                let b = encode(&v, *fr)?;
                se_exec::game::write_bytes(f, id, *fr, &b);
            }
        }
        // prefab parts (spec 14 K4) around every spawned root
        if let Some(t) =
            sp.template.as_deref().filter(|t| self.gameplay.template(t).is_some_and(|k| !self.gameplay.templates[k].1.parts.is_empty()))
        {
            for id in ids {
                self.expand_prefab(rt, t, id, &mut |_, _| {})?;
            }
        }
        Ok(())
    }

    // ---- spawning from the host (§5.2) -------------------------------------------------------------
    /// Spawns `n` instances from template `name` now (between frames), then calls `each` to set
    /// overrides. A structural host edit: the next frame rebuilds what depends on structure.
    pub fn spawn(&self, rt: &mut Runtime, name: &str, n: u32, mut each: impl FnMut(u32, &mut Overrides)) -> Result<Vec<u32>, String> {
        let tp = self.template(rt.fabric(), name)?;
        let f = rt.fabric_mut();
        let mut ids = Vec::new();
        f.spawn(tp.pattern, n, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
        for (k, &id) in ids.iter().enumerate() {
            tp.apply(f, id);
            each(k as u32, &mut Overrides { f, id });
        }
        Ok(ids)
    }

    /// Spawns prefab `name` now (between frames, spec 14 K4): its root template at `pos` (if
    /// given), then its parts at the root's position plus their offsets, then their links: refs
    /// (InstanceRef fields naming other parts), list pushes and relations. `each` sees every
    /// spawned instance by part name (`"root"` first) for overrides. Returns the handles by name.
    pub fn spawn_prefab(
        &self,
        rt: &mut Runtime,
        name: &str,
        pos: Option<[f32; 3]>,
        mut each: impl FnMut(&str, &mut Overrides),
    ) -> Result<Vec<(String, Handle)>, String> {
        let root = self.spawn(rt, name, 1, |_, o| {
            if let Some(p) = pos {
                o.set("Transform.pos", p);
            }
            each("root", o);
        })?[0];
        self.expand_prefab(rt, name, root, &mut each)
    }

    /// Spawns the parts of prefab `name` around the spawned root `root` and links them.
    fn expand_prefab(
        &self,
        rt: &mut Runtime,
        name: &str,
        root: u32,
        each: &mut dyn FnMut(&str, &mut Overrides),
    ) -> Result<Vec<(String, Handle)>, String> {
        let cfg = &self.gameplay.templates[self.gameplay.template(name).ok_or_else(|| format!("no template {name}"))?].1;
        let pos_f = rt.fabric().field("Transform.pos");
        let origin: [f32; 3] = pos_f.and_then(|fr| rt.fabric().read(root, fr)).unwrap_or([0.0; 3]);
        let mut out = vec![("root".to_string(), rt.fabric().handle(root))];
        for (part, pc) in &cfg.parts {
            let t =
                self.gameplay.template(&pc.template).ok_or_else(|| format!("prefab {name}, part {part}: no template {}", pc.template))?;
            let tp = self.template(rt.fabric(), &self.gameplay.templates[t].0)?;
            let p = rt.fabric().schema().find_pattern(&self.gameplay.templates[t].1.pattern).unwrap_or(tp.pattern);
            let values = self.values_template(rt.fabric(), p, &pc.values, None).map_err(|e| format!("prefab {name}, part {part}: {e}"))?;
            let f = rt.fabric_mut();
            let mut ids = Vec::new();
            f.spawn(p, 1, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
            let id = ids[0];
            tp.apply(f, id);
            values.apply(f, id);
            if let (Some(off), Some(fr)) = (&pc.offset, pos_f) {
                let o = off.nums();
                let at: [f32; 3] = std::array::from_fn(|a| origin[a] + o.get(a).copied().unwrap_or(0.0) as f32);
                f.write(id, fr, at);
            }
            each(part, &mut Overrides { f, id });
            out.push((part.clone(), f.handle(id)));
        }
        let find = |n: &str| out.iter().find(|x| x.0 == n).map(|x| x.1).ok_or_else(|| format!("prefab {name}: no part {n}"));
        let links = std::iter::once(("root", &cfg.refs, &cfg.lists, None))
            .chain(cfg.parts.iter().map(|(n, pc)| (n.as_str(), &pc.refs, &pc.lists, pc.relation.as_deref())));
        for (part, refs, lists, relation) in links {
            let me = find(part)?;
            for (path, target) in refs {
                let fr = rt.fabric().field(path).ok_or_else(|| format!("prefab {name}, part {part}: no field {path}"))?;
                let h = find(target)?;
                rt.write(me.id(), fr, h.0);
            }
            for (path, targets) in lists {
                let fr = rt.fabric().field(path).ok_or_else(|| format!("prefab {name}, part {part}: no field {path}"))?;
                for target in targets {
                    let h = find(target)?;
                    let k = rt.fabric_mut().list_push(me.id(), fr.comp).map_err(|e| format!("{e:?}"))?;
                    let k = k.ok_or_else(|| format!("prefab {name}, part {part}: {path} is not a list of this part"))?;
                    rt.write_at(me.id(), fr, k, h.0);
                }
            }
            if let Some(r) = relation {
                let rel = self.gameplay.relation(r).ok_or_else(|| format!("prefab {name}, part {part}: no relation {r}"))? as u32;
                rt.attach(me, find("root")?, rel).map_err(|e| format!("{e:?}"))?;
            }
        }
        Ok(out)
    }

    // ---- tuning (§4) -------------------------------------------------------------------------------
    /// A tuning value: `"group.field"` or `"table.row.field"`.
    pub fn tuning(&self, path: &str) -> Option<Value> {
        self.resolve(&Value::Text(format!("tuning:{path}"))).ok()
    }

    /// Sets a tuning value now: the blob is rewritten (jobs see it next frame, nothing is rebuilt)
    /// and templates that copy it are re-resolved.
    pub fn set_tuning(&mut self, rt: &mut Runtime, path: &str, v: Value) -> Result<(), String> {
        let gi = self.override_tuning(path, v)?;
        self.republish(rt, &[gi])
    }

    /// Re-reads `dir/tuning/*.ron` and applies changed groups live (groups not in those files keep
    /// their values). Changing a group's fields or rows (its type) needs a config reload instead.
    /// Returns the groups that changed.
    pub fn reload_tuning(&mut self, rt: &mut Runtime, dir: &Path) -> Result<Vec<String>, String> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("tuning"))
            .map_err(|e| format!("{}: {e}", dir.join("tuning").display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "ron"))
            .collect();
        files.sort();
        let mut fresh = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let groups: se_schema::gameplay::TuningFile = se_schema::parse_str(Some(&file), &text).map_err(|e| e.to_string())?;
            for (name, cfg) in &groups.0 {
                fresh.push(se_schema::gameplay::compile_tuning(name, cfg)?);
            }
        }
        let mut changed = Vec::new();
        for g in fresh {
            let gi = self
                .gameplay
                .tuning
                .iter()
                .position(|x| x.name == g.name)
                .ok_or_else(|| format!("tuning group {} is new: reload the config", g.name))?;
            let old = &self.gameplay.tuning[gi];
            if old.fields != g.fields || old.rows.iter().map(|r| &r.0).ne(g.rows.iter().map(|r| &r.0)) {
                return Err(format!("tuning group {} changed its fields or rows: reload the config", g.name));
            }
            if old.rows != g.rows {
                self.gameplay.tuning[gi] = g;
                changed.push(gi);
            }
        }
        self.republish(rt, &changed)?;
        Ok(changed.iter().map(|&k| self.gameplay.tuning[k].name.clone()).collect())
    }

    fn republish(&mut self, rt: &mut Runtime, groups: &[usize]) -> Result<(), String> {
        for &gi in groups {
            let (c, bytes) = tuning_bytes(rt.fabric(), &self.gameplay.tuning[gi])?;
            rt.update_asset(c, 0, &bytes).map_err(|e| format!("{e:?}"))?;
        }
        if !groups.is_empty() {
            // templates copy tuning values: re-resolve them (pools and relations do not change)
            let tables = self.tables(rt.fabric())?;
            upload_values(rt, &tables)?;
            rt.set_game_templates(tables.templates);
        }
        Ok(())
    }

    // ---- scopes (§7) -------------------------------------------------------------------------------
    pub fn global(&self) -> Option<Handle> {
        self.globals.last().map(|g| g.1)
    }
    /// The global singleton holding component `comp` (`Global<comp>` in jobs).
    pub fn global_of(&self, f: &Fabric, comp: &str) -> Option<Handle> {
        let s = f.schema();
        let c = s.find_component(comp)?;
        self.globals.iter().find(|(p, _)| s.pattern_components(*p).any(|x| x == c)).map(|g| g.1)
    }
    pub fn team(&self, k: usize) -> Option<Handle> {
        self.teams.get(k).copied()
    }
    /// The player in `slot`, if joined.
    /// The player in `slot` (the gameplay module's player table; alive players only).
    pub fn player(&self, f: &Fabric, slot: usize) -> Option<Handle> {
        let t = self.table?;
        if slot >= 8 || f.read::<u32>(t.id(), f.field("PlayerSlots.mask")?)? >> slot & 1 == 0 {
            return None;
        }
        let h = se_exec::game::read_handle(f, t.id(), f.field(&format!("PlayerSlots.p{slot}"))?);
        f.is_alive(h).then_some(h)
    }
    /// The joined players: (slot, handle).
    pub fn players(&self, f: &Fabric) -> Vec<(usize, Handle)> {
        (0..8).filter_map(|s| self.player(f, s).map(|h| (s, h))).collect()
    }
    pub fn pawn(&self, f: &Fabric, slot: usize) -> Option<Handle> {
        let p = self.player(f, slot)?;
        let h = se_exec::game::read_handle(f, p.id(), f.field("Player.pawn")?);
        f.is_alive(h).then_some(h)
    }

    /// A player joins `slot` from the host (spawned now from the Player scope's template, every
    /// device: `Player.device` all): `Player.slot` and `Player.source` are set and the player
    /// table is updated. Returns the player's handle. With `players` in the input config the
    /// gameplay module's `player_slots` job joins players instead.
    pub fn join(&mut self, rt: &mut Runtime, slot: usize, source: u32) -> Result<Handle, String> {
        let (p, t) = self.player_pattern.ok_or("no Player scope pattern")?;
        if slot >= MAX_PLAYERS {
            return Err(format!("slot {slot}: at most {MAX_PLAYERS} players"));
        }
        if let Some(h) = self.player(rt.fabric(), slot) {
            return Ok(h);
        }
        let table = self.table.ok_or("no player table: add the gameplay module")?;
        let id = self.spawn_one(rt, p, t)?;
        let f = rt.fabric_mut();
        for (path, v) in [("Player.slot", slot as u32), ("Player.source", source), ("Player.device", input::DEVICE_ALL)] {
            if let Some(fr) = f.field(path) {
                f.write(id, fr, v);
            }
        }
        let h = f.handle(id);
        let (pf, mf) = (f.field(&format!("PlayerSlots.p{slot}")).unwrap(), f.field("PlayerSlots.mask").unwrap());
        let mask = f.read::<u32>(table.id(), mf).unwrap_or(0) | 1 << slot;
        rt.write(table.id(), pf, h.0);
        rt.write(table.id(), mf, mask);
        Ok(h)
    }

    /// The player in `slot` leaves (despawned at the next sync point; its pawn is detached by the
    /// pawn relation).
    pub fn leave(&mut self, rt: &mut Runtime, slot: usize) -> Result<(), String> {
        let Some(h) = self.player(rt.fabric(), slot) else { return Ok(()) };
        rt.commands().despawn(h);
        let (Some(t), Some(mf)) = (self.table, rt.fabric().field("PlayerSlots.mask")) else { return Ok(()) };
        let mask = rt.fabric().read::<u32>(t.id(), mf).unwrap_or(0) & !(1 << slot);
        rt.write(t.id(), mf, mask);
        Ok(())
    }

    /// Publishes the scopes as fabric data (spec 14 §7): every global singleton is named for each
    /// of its components (the fabric table jobs read `Global<C>` from), and the team handles go
    /// into the gameplay module's `TeamSlots`.
    pub fn publish_scopes(&self, rt: &mut Runtime) {
        let comps: Vec<(u32, Handle)> = {
            let s = rt.fabric().schema();
            self.globals.iter().flat_map(|&(p, h)| s.pattern_components(p).map(move |c| (c, h))).collect()
        };
        for (c, h) in comps {
            rt.executor_mut().set_global(c, h);
        }
        // clock scales and pauses are the engine singleton's ClockControl (spec 14 P1)
        if let Some(h) = self.global_of(rt.fabric(), "ClockControl") {
            rt.bind_clock_control(h);
        }
        let Some(table) = self.global_of(rt.fabric(), "TeamSlots") else { return };
        for (k, h) in self.teams.iter().enumerate().take(MAX_TEAMS) {
            if let Some(fr) = rt.fabric().field(&format!("TeamSlots.t{k}")) {
                rt.write(table.id(), fr, h.0);
            }
        }
        if let Some(fr) = rt.fabric().field("TeamSlots.n") {
            rt.write(table.id(), fr, self.teams.len() as u32);
        }
    }
}
